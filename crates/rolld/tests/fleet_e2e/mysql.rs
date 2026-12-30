//! roll mysql on the fleet: what its own cluster tests can't show, real nodes that die and stop while clients are at it. Every client
//! goes the way of a customer's: over TLS through the load balancer to port 3306, by the database's own host name, with a driver's pool.
//!
//! - Four databases, at least one on each node, with a writer each. A write is one transaction over two tables. An error at COMMIT leaves
//!   open whether it was done: the same row is sent again, and that its key is there already says that it was. After an error before
//!   COMMIT nothing was done, so there the key being there is a fault.
//! - A reader: a count never falls below what was confirmed before it asked, and is the same in both tables.
//! - A transaction held open on each: it sees one state while it lasts, and ends with its database's node.
//! - One database a node that sleeps through the kill under a pool's idle connection: the dead node's is asked for right after it.
//!
//! [`alone`] is a run of its own (`ROLL_E2E_MYSQL=1`): many databases that wake at once, a node that goes silent, and a swap of all nodes to
//! another build, with other languages' drivers beside.

use super::*;
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, DriverError, Error, Opts, OptsBuilder, Pool, PoolConstraints, PoolOpts, SslOpts, TxOpts};

const P: Product = Product::Mysql;
const BUSY: usize = 4;
/// How long after a node was killed each writer may wait for its next confirmation.
const AFTER_KILL: Duration = Duration::from_secs(30);

struct Db {
    id: String,
    opts: Opts,
    pool: Pool,
    /// How long its client waits for an answer before it gives the connection up.
    patience: Duration,
    sent: Mutex<BTreeMap<i64, String>>,
    acks: Mutex<Vec<(i64, Instant)>>,
}

/// A transaction held open on a database that ended.
struct End {
    db: usize,
    opened: Instant,
    at: Instant,
    how: String,
}

pub struct Mysql {
    busy: Vec<Db>,
    /// By the node each belongs to.
    asleep: Vec<Db>,
    ends: Mutex<Vec<End>>,
    /// What is open now, since when.
    open: Mutex<BTreeMap<usize, Instant>>,
    kills: Mutex<Vec<Instant>>,
    recovered: AtomicU64,
}

/// What a node had when it went: the databases of its with a transaction open.
pub struct Before {
    node: usize,
    at: Instant,
    open: Vec<usize>,
}

fn key(d: &Db) -> String {
    format!("mysql:db:{}", d.id)
}

/// What a client sees of an error. `connect`: it had no connection yet, so nothing was sent.
fn kind(e: &Error, connected: bool) -> String {
    match e {
        // (docs/mysql/README.md: a login that finds the catalog or the database out of reach, and a session that can't wake.)
        Error::Server(e) if e.code == 1105 && e.message.ends_with("try again") => "again".into(),
        Error::Server(e) => format!("{} {} {}", e.code, e.state, e.message.chars().take(80).collect::<String>()),
        Error::Io(_) | Error::Driver(DriverError::ConnectionClosed) => if connected { "closed" } else { "connect" }.into(),
        e => format!("driver {}", e.to_string().chars().take(80).collect::<String>()),
    }
}

/// A row's content: its own, and of many lengths.
fn content(db: &str, n: i64) -> String {
    format!("{db}/{n}/{}", "x".repeat((n * 37 % 400) as usize))
}

impl Db {
    /// A connection of the pool's: a driver looks whether the one it kept still answers.
    async fn conn(&self) -> Result<Conn, String> {
        match tokio::time::timeout(self.patience, self.pool.get_conn()).await {
            Ok(c) => c.map_err(|e| kind(&e, false)),
            Err(_) => Err("timeout connecting".into()),
        }
    }

    /// A statement that must succeed in the end: its rows.
    async fn rows<T: mysql_async::prelude::FromRow + Send + 'static>(&self, w: &World, sql: &str) -> Result<Vec<T>, String> {
        retry(w, P, |_| async {
            let mut c = match self.conn().await {
                Ok(c) => c,
                Err(k) => return Step::Retry(k, None),
            };
            match tokio::time::timeout(self.patience, c.query(sql)).await {
                Ok(Ok(rows)) => Step::Done(rows),
                Ok(Err(e)) => Step::Retry(kind(&e, true), None),
                Err(_) => Step::Retry("timeout".into(), None),
            }
        })
        .await
    }
}

/// How one attempt at a write ended.
enum Wrote {
    Done,
    /// Its key was there already.
    There,
    /// Nothing was done.
    Not(String),
    /// It may have been.
    Unclear(String),
}

async fn write(d: &Db, n: i64, v: &str) -> Wrote {
    let mut c = match d.conn().await {
        Ok(c) => c,
        Err(k) => return Wrote::Not(k),
    };
    let mut tx = match c.start_transaction(TxOpts::default()).await {
        Ok(tx) => tx,
        Err(e) => return Wrote::Not(kind(&e, true)),
    };
    for table in ["a", "b"] {
        match tx.exec_drop(format!("INSERT INTO {table} VALUES (?, ?)"), (n, v)).await {
            Ok(()) => {}
            Err(Error::Server(e)) if e.code == 1062 => return Wrote::There,
            Err(e) => return Wrote::Not(kind(&e, true)),
        }
    }
    match tx.commit().await {
        Ok(()) => Wrote::Done,
        Err(e) => Wrote::Unclear(kind(&e, true)),
    }
}

impl Mysql {
    /// The databases among `keys` that a writer is on.
    fn of(&self, keys: &[String]) -> Vec<usize> {
        (0..self.busy.len()).filter(|i| keys.contains(&key(&self.busy[*i]))).collect()
    }

    /// `node` is about to go and holds `keys`. Without a database of ours it would show nothing.
    pub fn before(&self, w: &World, node: usize, keys: &[String], must_hold: bool) -> Before {
        let held = self.of(keys);
        if held.is_empty() && must_hold {
            w.problem(P, format!("{} held none of the databases that are written to: its end showed nothing", NODES[node]));
        }
        let open = self.open.lock().keys().filter(|db| held.contains(db)).copied().collect();
        Before { node, at: Instant::now(), open }
    }

    /// `b`'s node is gone: the transactions that were open on its databases must have ended.
    pub async fn after(&self, w: &World, b: Before) {
        let ended = |db| self.ends.lock().iter().find(|e| e.db == db && e.opened <= b.at && e.at >= b.at).map(|e| (e.how.clone(), e.at - b.at));
        let give = Instant::now() + Duration::from_secs(20);
        for db in b.open {
            while ended(db).is_none() && Instant::now() < give {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let id = &self.busy[db].id;
            match ended(db) {
                None => w.problem(P, format!("a transaction on {id} went on after its node, {}, was gone", NODES[b.node])),
                Some((how, after)) => eprintln!("mysql: a transaction on {id} ended {:.1}s after {} went: {how}", after.as_secs_f64(), NODES[b.node]),
            }
        }
    }

    /// Before the kill: the databases that are to sleep through it do, with a pool's connection open on each.
    pub async fn sleeping(&self, w: &World, ddb: &aws_sdk_dynamodb::Client, tl: &mut Timeline) {
        let t = Instant::now();
        loop {
            let awake: Vec<String> = leases(ddb).await.into_iter().filter(|(k, _, free)| !free && self.asleep.iter().any(|d| key(d) == *k)).map(|l| l.0).collect();
            if awake.is_empty() {
                tl.add(w, format!("mysql: the databases left alone sleep ({:.1}s waited for that)", t.elapsed().as_secs_f64()));
                return;
            }
            if t.elapsed() > Duration::from_secs(60) {
                w.problem(P, format!("left alone, still held by a node after 60 s: {awake:?}"));
                return;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// `node` was just killed: the database of its that slept is asked for now, and a node answers that never had it.
    pub fn killed(self: &Arc<Self>, w: &Arc<World>, node: usize) -> tokio::task::JoinHandle<()> {
        let (s, w, at) = (self.clone(), w.clone(), Instant::now());
        s.kills.lock().push(at);
        tokio::spawn(async move {
            let d = &s.asleep[node];
            match d.rows::<(i64, String)>(&w, "SELECT id, v FROM a").await {
                Ok(rows) if rows == [(0, content(&d.id, 0))] => w.note(P, format!("the one that slept through the kill answered {:.1}s after it", at.elapsed().as_secs_f64())),
                Ok(rows) => w.problem(P, format!("the one that slept through the kill has {rows:?}")),
                Err(e) => w.problem(P, format!("the one that slept through the kill: {e}")),
            }
        })
    }

    pub fn start(self: &Arc<Self>, w: &Arc<World>, tasks: &mut Vec<tokio::task::JoinHandle<()>>) {
        for i in 0..self.busy.len() {
            tasks.push(tokio::spawn(writer(w.clone(), self.clone(), i)));
            tasks.push(tokio::spawn(reader(w.clone(), self.clone(), i)));
            tasks.push(tokio::spawn(held(w.clone(), self.clone(), i)));
        }
    }

    pub async fn verify(&self, w: &World) {
        let mut verified = 0;
        for d in &self.busy {
            let (sent, acks) = (d.sent.lock().clone(), d.acks.lock().clone());
            let (mut a, mut b) = (BTreeMap::new(), BTreeMap::new());
            for (table, into) in [("a", &mut a), ("b", &mut b)] {
                let rows = match d.rows::<(i64, String)>(w, &format!("SELECT id, v FROM {table}")).await {
                    Ok(r) => r,
                    Err(e) => {
                        w.problem(P, format!("{} couldn't be read back: {e}", d.id));
                        return;
                    }
                };
                for (n, v) in rows {
                    if into.insert(n, v).is_some() {
                        w.problem(P, format!("{}: row {n} is in {table} twice", d.id));
                    }
                }
            }
            let right = |t: &BTreeMap<i64, String>, n: &i64| t.contains_key(n) && t.get(n) == sent.get(n);
            let lost: Vec<i64> = acks.iter().map(|k| k.0).filter(|n| !right(&a, n) || !right(&b, n)).collect();
            let halves: Vec<&i64> = a.keys().filter(|n| !b.contains_key(n)).chain(b.keys().filter(|n| !a.contains_key(n))).collect();
            let wrong: Vec<&i64> = a.keys().filter(|n| !right(&a, n)).chain(b.keys().filter(|n| !right(&b, n))).collect();
            for (what, some) in [("confirmed and not there as they were sent", lost.iter().collect::<Vec<_>>()), ("in one table only", halves), ("not what was sent", wrong)] {
                if !some.is_empty() {
                    w.problem(P, format!("{}: {} rows {what}, e.g. {:?}", d.id, some.len(), &some[..some.len().min(5)]));
                }
            }
            verified += (acks.len() - lost.len()) as u64;

            // Each writer's longest wait, and how long the kill kept it waiting.
            let times: Vec<Instant> = acks.iter().map(|k| k.1).collect();
            let longest = times.windows(2).max_by_key(|t| t[1] - t[0]).map(|t| format!("{:.1}s, from +{:.0}s", (t[1] - t[0]).as_secs_f64(), w.at(t[0])));
            let after: Vec<String> = self
                .kills
                .lock()
                .iter()
                .map(|kill| match times.iter().find(|t| *t > kill).map(|t| *t - *kill) {
                    Some(t) if t <= AFTER_KILL => format!("{:.1}s", t.as_secs_f64()),
                    late => {
                        w.problem(P, format!("{}: the next confirmation after the kill came after {late:?}, more than {AFTER_KILL:?}", d.id));
                        format!("{late:?}")
                    }
                })
                .collect();
            w.note(P, format!("{}: {} confirmed; longest wait {} (its client gives up after {:?}); the next after a node went in {}", d.id, acks.len(), longest.unwrap_or_default(), d.patience, after.join(", ")));
            let usage = ok(w, "GET", &w.api(&format!("/v1/mysql/databases/{}/usage?days=1", d.id)), None).await;
            if usage["storage_bytes"].as_u64().unwrap_or(0) == 0 {
                w.problem(P, format!("{}: its usage says it stores nothing: {usage}", d.id));
            }
        }
        w.note(P, format!("{} writes were sent again and found done", self.recovered.load(Ordering::SeqCst)));
        let mut hows: BTreeMap<String, u64> = BTreeMap::new();
        self.ends.lock().iter().for_each(|e| *hows.entry(e.how.clone()).or_default() += 1);
        w.note(P, format!("transactions held open, and how they ended: {hows:?}"));
        w.stat(P, |s| s.verified = verified);
    }
}

/// A new database: its address is a host name of its own, which its certificate is checked for, and that leads to the load balancer.
async fn create(w: &World, name: &str, patience: Duration) -> Db {
    let made = ok(w, "POST", &w.api("/v1/mysql/databases"), Some(json!({ "name": name }))).await;
    let id = made["id"].as_str().unwrap().to_string();
    let host = format!("{id}.mysql.{REGION}.{DOMAIN}");
    let url = made["user"]["url"].as_str().unwrap();
    assert!(url.contains(&format!("@{host}:")), "its address is its own host name: {made}");
    let tls = SslOpts::default().with_root_certs(vec![w.ca_pem.clone().into_bytes().into()]).with_disable_built_in_roots(true).with_danger_tls_hostname_override(Some(host));
    let few = PoolOpts::default().with_constraints(PoolConstraints::new(1, 5).unwrap());
    let opts: Opts = OptsBuilder::from_opts(Opts::from_url(url).unwrap()).ip_or_hostname("127.0.0.1").tcp_port(w.ports.mysql).prefer_socket(false).ssl_opts(tls).pool_opts(few).into();
    Db { id, pool: Pool::new(opts.clone()), opts, patience, sent: Mutex::default(), acks: Mutex::default() }
}

/// Databases until each node has two of its own and there is one more: `BUSY` to write to, one a node to leave alone.
pub async fn setup(w: &World, patience: Duration) -> Arc<Mysql> {
    let mut own: [Vec<Db>; 3] = Default::default();
    let mut more = None;
    for i in 0.. {
        assert!(i < 60, "sixty databases, and not two for each node");
        let d = create(w, &format!("fleet-{i}"), patience).await;
        let members = NODES.map(member);
        let node = roll_cluster::placement::rendezvous(&key(&d), members[..3].iter().map(String::as_str)).and_then(|n| members.iter().position(|m| m == n)).unwrap();
        if own[node].len() < 2 {
            own[node].push(d);
        } else if more.is_none() {
            more = Some(d);
        } else {
            ok(w, "DELETE", &w.api(&format!("/v1/mysql/databases/{}", d.id)), None).await;
        }
        if more.is_some() && own.iter().all(|o| o.len() == 2) {
            break;
        }
    }
    let asleep: Vec<Db> = own.iter_mut().map(|o| o.pop().unwrap()).collect();
    let busy: Vec<Db> = own.into_iter().flatten().chain(more).collect();
    assert_eq!(busy.len(), BUSY);
    let s = Mysql { busy, asleep, ends: Mutex::default(), open: Mutex::default(), kills: Mutex::default(), recovered: AtomicU64::new(0) };
    for d in s.asleep.iter().chain(&s.busy) {
        // (`b` has no key: a row that is written twice would be there twice.)
        for sql in ["CREATE TABLE IF NOT EXISTS a (id BIGINT PRIMARY KEY, v TEXT NOT NULL)", "CREATE TABLE IF NOT EXISTS b (id BIGINT NOT NULL, v TEXT NOT NULL)"] {
            d.rows::<i64>(w, sql).await.expect("its tables");
        }
    }
    for d in &s.asleep {
        d.rows::<i64>(w, &format!("INSERT IGNORE INTO a VALUES (0, '{}')", content(&d.id, 0))).await.expect("its row");
    }
    // Only what happens from here on counts.
    w.stat(P, |s| s.errors.clear());
    Arc::new(s)
}

async fn writer(w: Arc<World>, s: Arc<Mysql>, i: usize) {
    let d = &s.busy[i];
    let mut n = 0;
    while w.running() {
        n += 1;
        let v = content(&d.id, n);
        d.sent.lock().insert(n, v.clone());
        w.write(P);
        // Whether one of the attempts may have been done without saying so.
        let unclear = AtomicBool::new(false);
        let done = retry(&w, P, |_| async {
            // (An attempt that is given up may be at its COMMIT.)
            match tokio::time::timeout(d.patience, write(d, n, &v)).await.unwrap_or_else(|_| Wrote::Unclear("timeout".into())) {
                Wrote::Done => Step::Done(false),
                Wrote::There if unclear.load(Ordering::SeqCst) => Step::Done(true),
                Wrote::There => Step::Fail("it is there, though every error so far came before its COMMIT".into()),
                Wrote::Not(kind) => Step::Retry(kind, None),
                Wrote::Unclear(kind) => {
                    unclear.store(true, Ordering::SeqCst);
                    Step::Retry(kind, None)
                }
            }
        })
        .await;
        match done {
            Ok(again) => {
                w.ack(P);
                d.acks.lock().push((n, Instant::now()));
                s.recovered.fetch_add(again as u64, Ordering::SeqCst);
            }
            Err(e) => w.problem(P, format!("{}: row {n}: {e}", d.id)),
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn reader(w: Arc<World>, s: Arc<Mysql>, i: usize) {
    let d = &s.busy[i];
    while w.running() {
        let least = d.acks.lock().len() as i64;
        match d.rows::<(i64, i64)>(&w, "SELECT (SELECT COUNT(*) FROM a), (SELECT COUNT(*) FROM b)").await {
            Ok(rows) => {
                let (a, b) = rows[0];
                if a < least || a != b {
                    w.problem(P, format!("{}: {least} rows were confirmed, and then a reader saw {a} and {b}", d.id));
                }
            }
            Err(e) => w.problem(P, format!("{}: counting: {e}", d.id)),
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Holds a transaction open, asks in it every second, and opens the next when it ends.
async fn held(w: Arc<World>, s: Arc<Mysql>, i: usize) {
    while w.running() {
        let mut opened = None;
        let how = transaction(&w, &s, i, &mut opened).await;
        s.open.lock().remove(&i);
        let (Some(opened), Some(how)) = (opened, how) else {
            tokio::time::sleep(Duration::from_millis(250)).await;
            continue;
        };
        s.ends.lock().push(End { db: i, opened, at: Instant::now(), how });
    }
}

/// How it ended, or `None` when the test did, or it never began.
async fn transaction(w: &World, s: &Mysql, i: usize, opened: &mut Option<Instant>) -> Option<String> {
    let d = &s.busy[i];
    let mut c = tokio::time::timeout(d.patience, Conn::new(d.opts.clone())).await.ok()?.ok()?;
    c.query_drop("BEGIN").await.ok()?;
    let mut first = None;
    while w.running() {
        let saw: i64 = match tokio::time::timeout(d.patience, c.query_first("SELECT COUNT(*) FROM a")).await {
            Ok(Ok(n)) => n.unwrap_or(-1),
            Ok(Err(e)) => return Some(kind(&e, true)),
            Err(_) => return Some("timeout".into()),
        };
        match first {
            None => {
                let now = Instant::now();
                s.open.lock().insert(i, now);
                (first, *opened) = (Some(saw), Some(now));
            }
            Some(first) if first != saw => w.problem(P, format!("{}: a transaction saw {first} rows and later {saw}", d.id)),
            _ => {}
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    None
}

// ── a run of its own ──

/// The databases that sleep and are all asked for at once.
const SLEEPERS: usize = 200;
/// A client that hears nothing gives up after this. (A node that is gone without a word tells it nothing.)
const PATIENCE: Duration = Duration::from_secs(10);
/// The swap's contract (`supervise::PROTOCOL`): a release that names another one isn't started.
const SWAP_PROTOCOL: &str = "roll-swap-protocol-2";

/// What the public run doesn't have, for roll mysql alone: many databases that wake at once, a node that goes silent without a FIN or an
/// RST, and a swap of every node to another build. Beside the pools here, those of other languages' drivers write ([`Driver`]).
pub async fn alone(w: &Arc<World>, ddb: &aws_sdk_dynamodb::Client) {
    let mut tl = Timeline { lines: Vec::new() };
    // (Not while a node is to go silent.)
    if docker_try(&["image", "inspect", &net_image()]).is_none() {
        docker(&["pull", "-q", &net_image()]);
    }
    storm(w, ddb, &mut tl).await;

    let s = setup(w, PATIENCE).await;
    let drivers = Driver::all(w).await;
    let mut tasks = Vec::new();
    let traffic = Instant::now();
    s.start(w, &mut tasks);
    tl.add(w, "mysql: traffic starts".into());
    tokio::time::sleep(Duration::from_secs(20)).await;
    s.sleeping(w, ddb, &mut tl).await;

    // The node with the most of the databases that are written to goes silent.
    let counts = lease_counts(ddb).await;
    let victim = (0..3).max_by_key(|i| s.of(counts.get(NODES[*i]).map_or(&[], Vec::as_slice)).len()).unwrap();
    let had = s.before(w, victim, counts.get(NODES[victim]).map_or(&[], Vec::as_slice), true);
    let at = Instant::now();
    silent(victim, true);
    let woken = s.killed(w, victim);
    tl.add(w, format!("mysql: {} hears nothing and nobody hears it; it held {:?}", NODES[victim], had_keys(&s, &counts, victim)));
    while lease_counts(ddb).await.get(NODES[victim]).is_some_and(|k| k.iter().any(|k| k.starts_with("mysql:"))) {
        if at.elapsed() > Duration::from_secs(60) {
            w.problem(P, format!("databases of the silent {} weren't taken over within 60 s", NODES[victim]));
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    tl.add(w, format!("mysql: its databases are taken over after {:.1}s", at.elapsed().as_secs_f64()));
    s.after(w, had).await;
    woken.await.unwrap();
    tokio::time::sleep(Duration::from_secs(20)).await;
    silent(victim, false);
    wait_healthy(w, victim, Duration::from_secs(120)).await;
    wait_placed(w, ddb, &mut tl, &NODES[..3], Duration::from_secs(60), "the silent node was back").await;
    tokio::time::sleep(Duration::from_secs(10)).await;

    let swaps = Instant::now();
    swap(w, &mut tl).await;
    tokio::time::sleep(Duration::from_secs(10)).await;

    w.stop.store(true, Ordering::SeqCst);
    for t in tasks {
        t.await.unwrap();
    }
    for d in drivers {
        d.verify(w).await;
    }
    s.verify(w).await;
    for (at, line) in &tl.lines {
        eprintln!("  {at:7.2}  {line}");
    }
    // Nobody tells a client that a node is silent, so there it may give up. In a swap it needn't: how many did is said, for whoever sets how
    // long a move waits for open transactions (docs/mysql/README.md).
    let (mut bad, mut gave_up) = (BTreeMap::<String, u64>::new(), 0);
    for (when, _, k) in w.failures.lock().iter().filter(|(when, p, _)| *p == P && *when >= traffic) {
        match k.split(' ').next() {
            Some("timeout") if *when >= swaps => gave_up += 1,
            Some("timeout") if *when >= at => {}
            _ if P.allows(k) => {}
            _ => *bad.entry(k.clone()).or_default() += 1,
        }
    }
    w.note(P, format!("{gave_up} times a client gave up after {PATIENCE:?} while the nodes were swapped"));
    if !bad.is_empty() {
        w.problem(P, format!("errors that roll mysql's docs don't allow: {bad:?}"));
    }
}

fn had_keys(s: &Mysql, counts: &BTreeMap<String, Vec<String>>, node: usize) -> Vec<String> {
    s.of(counts.get(NODES[node]).map_or(&[], Vec::as_slice)).into_iter().map(|i| s.busy[i].id.clone()).collect()
}

/// `SLEEPERS` databases, all unloaded, half of them under a pool's idle connection: a client each asks at the same moment.
async fn storm(w: &Arc<World>, ddb: &aws_sdk_dynamodb::Client, tl: &mut Timeline) {
    let all: Vec<Db> = futures_util::stream::iter(0..SLEEPERS)
        .map(|i| async move {
            let d = create(w, &format!("sleeper-{i}"), ATTEMPT_TIMEOUT).await;
            d.rows::<i64>(w, "CREATE TABLE a (id BIGINT PRIMARY KEY, v TEXT NOT NULL)").await.expect("its table");
            d.rows::<i64>(w, &format!("INSERT INTO a VALUES (0, '{}')", content(&d.id, 0))).await.expect("its row");
            // (Every other one's client comes anew.)
            if i % 2 == 0 { Db { pool: Pool::new(d.opts.clone()), ..d } } else { d }
        })
        .buffer_unordered(8)
        .collect()
        .await;
    let keys: HashSet<String> = all.iter().map(key).collect();
    let t = Instant::now();
    loop {
        let awake = leases(ddb).await.into_iter().filter(|(k, _, free)| !free && keys.contains(k)).count();
        if awake == 0 {
            break;
        }
        if t.elapsed() > Duration::from_secs(120) {
            w.problem(P, format!("{awake} of {SLEEPERS} databases are still held by a node 120 s after anybody used them"));
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    w.stat(P, |s| s.errors.clear());
    tl.add(w, format!("mysql: {SLEEPERS} databases sleep, and are asked for at once"));
    let mut took: Vec<Duration> = futures_util::future::join_all(all.iter().map(|d| async move {
        let t = Instant::now();
        match d.rows::<(i64, String)>(w, "SELECT id, v FROM a").await {
            Ok(rows) if rows == [(0, content(&d.id, 0))] => {}
            Ok(rows) => w.problem(P, format!("{} woke with {rows:?}", d.id)),
            Err(e) => w.problem(P, format!("{} didn't wake: {e}", d.id)),
        }
        t.elapsed()
    }))
    .await;
    took.sort();
    let at = |p: usize| took[(took.len() - 1) * p / 100].as_secs_f64();
    let errors = w.stat(P, |s| std::mem::take(&mut s.errors));
    tl.add(w, format!("mysql: all answered: half within {:.2}s, 99% within {:.2}s, the last after {:.2}s (a client gives up after {ATTEMPT_TIMEOUT:?}); errors on the way: {errors:?}", at(50), at(99), at(100)));
    if let Some(k) = errors.keys().find(|k| !P.allows(k)) {
        w.problem(P, format!("waking many at once: {k}"));
    }
}

/// Something with iptables.
fn net_image() -> String {
    std::env::var("ROLL_E2E_NET_IMAGE").unwrap_or_else(|_| "nicolaka/netshoot:latest".into())
}

/// Node `i` hears nothing and nobody hears it, and its processes go on: a machine that is gone, as the others see it. From a container that
/// shares this node's network and nothing else.
fn silent(i: usize, is: bool) {
    let image = net_image();
    let rules = if is { "iptables -A OUTPUT -j DROP && iptables -A INPUT -j DROP" } else { "iptables -F OUTPUT && iptables -F INPUT" };
    docker(&["run", "--rm", "--network", &format!("container:{}", container(i)), "--cap-add", "NET_ADMIN", "--entrypoint", "sh", &image, "-c", rules]);
}

/// Every node goes over to another build, one after the other, as in a deploy (deploy/cloud/README.md, "Swaps"). It is the same one under
/// another name.
async fn swap(w: &World, tl: &mut Timeline) {
    let sh = |cmd: &str| docker(&["exec", &container(0), "sh", "-c", cmd]);
    let sum = sh("mkdir -p /swap/releases/again && cp /usr/local/bin/rolld /swap/releases/again/rolld && sha256sum /swap/releases/again/rolld");
    let manifest = json!({ "tag": "again", "protocol": SWAP_PROTOCOL, "files": { "rolld": sum.split_whitespace().next().unwrap() } });
    sh(&format!("echo '{manifest}' > /swap/releases/again/manifest.json"));
    let record = |n: usize, v: Value| sh(&format!("echo '{}' > /swap/fleet/new.json && mv /swap/fleet/new.json /swap/fleet/release.json", {
        let mut r = json!({ "image": "e2e", "serve": "e2e", "id": format!("again-{n}") });
        r.as_object_mut().unwrap().extend(v.as_object().unwrap().clone());
        r
    }));
    // What a node says of itself, until it is so.
    let until = async |node: usize, what: &str, is: &dyn Fn(&Value) -> bool| {
        let t = Instant::now();
        loop {
            let r: Value = docker_try(&["exec", &container(node), "cat", &format!("/swap/fleet/nodes/{}/rolld.json", NODES[node])]).and_then(|r| serde_json::from_str(&r).ok()).unwrap_or_default();
            if is(&r) {
                return t.elapsed();
            }
            if t.elapsed() > Duration::from_secs(120) {
                w.problem(P, format!("{} hasn't {what} after 120 s: {r}", NODES[node]));
                return t.elapsed();
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    };
    record(0, json!({ "next": "again" }));
    for node in 0..3 {
        until(node, "started the next build beside its own", &|r| r["staged"] == "again" && r["staged_ready"] == true).await;
    }
    let mut over = serde_json::Map::new();
    for (node, name) in NODES[..3].iter().enumerate() {
        over.insert(name.to_string(), json!("again"));
        record(node + 1, json!({ "next": "again", "nodes": over }));
        let took = until(node, "gone over to the next build", &|r| r["serving"] == "again" && r["serving_ready"] == true && r["retiring"] == 0).await;
        tl.add(w, format!("mysql: {} serves the next build, and the one before has handed over: {:.1}s", name, took.as_secs_f64()));
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    record(4, json!({ "serve": "again" }));
}

/// A pool of another language's driver, in a container on the fleet's network: its program writes rows as [`writer`] does, and says which
/// were confirmed.
struct Driver {
    name: &'static str,
    db: Db,
    container: String,
}

impl Driver {
    async fn all(w: &World) -> Vec<Driver> {
        let balancer = docker(&["inspect", "-f", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", "roll-cloud-e2e-lb"]);
        let network = docker(&["inspect", "-f", "{{range $n, $_ := .NetworkSettings.Networks}}{{$n}}{{end}}", "roll-cloud-e2e-lb"]);
        let here = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fleet_e2e/mysql");
        let mut all = vec![];
        for (name, image, run) in [
            ("mysql2", "node:22-alpine", "cp /here/pool.mjs . && npm install --silent --no-audit --no-fund mysql2@3 >&2 && exec node pool.mjs"),
            ("hikaricp", "eclipse-temurin:21-jdk", "sh /here/pool.sh"),
        ] {
            let db = create(w, name, PATIENCE).await;
            for sql in ["CREATE TABLE a (id BIGINT PRIMARY KEY, v TEXT NOT NULL)", "CREATE TABLE b (id BIGINT NOT NULL, v TEXT NOT NULL)"] {
                db.rows::<i64>(w, sql).await.expect("its tables");
            }
            let container = format!("roll-cloud-e2e-{name}");
            docker_try(&["rm", "-fv", &container]);
            let host = format!("{}.mysql.{REGION}.{DOMAIN}", db.id);
            let env = [("HOST", host.clone()), ("USER_NAME", db.opts.user().unwrap().into()), ("PASSWORD", db.opts.pass().unwrap().into()), ("PATIENCE_MS", PATIENCE.as_millis().to_string())];
            let mut args: Vec<String> = ["run", "-d", "--name", &container, "--network", &network, "--add-host", &format!("{host}:{balancer}"), "-w", "/work"].map(String::from).to_vec();
            args.extend(["-v".into(), format!("{}:/here:ro", here.display()), "-v".into(), format!("{}:/ca.crt:ro", w.certs.join("ca.crt").display())]);
            args.extend(env.iter().flat_map(|(k, v)| ["-e".into(), format!("{k}={v}")]));
            args.extend([image.into(), "sh".into(), "-c".into(), run.into()]);
            docker(&args.iter().map(String::as_str).collect::<Vec<_>>());
            all.push(Driver { name, db, container });
        }
        // (They fetch their drivers first.)
        for d in &all {
            let t = Instant::now();
            while !docker(&["logs", &d.container]).contains("ack ") {
                assert!(t.elapsed() < Duration::from_secs(180), "{} wrote nothing: {}", d.name, docker(&["logs", "--tail", "30", &d.container]));
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
        all
    }

    /// Lines of its program: `ack <n> <ms waited>`, `error <kind>`, `problem <what>`.
    async fn verify(self, w: &World) {
        docker(&["stop", "-t", "30", &self.container]);
        let said = docker(&["logs", &self.container]);
        docker_try(&["rm", "-v", &self.container]);
        let (mut acks, mut longest, mut errors) = (vec![], 0, BTreeMap::<String, u64>::new());
        for line in said.lines() {
            let (what, rest) = line.split_once(' ').unwrap_or((line, ""));
            match what {
                "ack" => {
                    let (n, ms) = rest.split_once(' ').unwrap_or((rest, "0"));
                    acks.push(n.parse::<i64>().unwrap());
                    longest = longest.max(ms.trim().parse::<u64>().unwrap_or(0));
                }
                "error" => *errors.entry(rest.to_string()).or_default() += 1,
                "problem" => w.problem(P, format!("{}: {rest}", self.name)),
                _ => {}
            }
        }
        for table in ["a", "b"] {
            let rows = match self.db.rows::<(i64,)>(w, &format!("SELECT id FROM {table}")).await {
                Ok(r) => r.into_iter().map(|r| r.0).collect::<Vec<_>>(),
                Err(e) => return w.problem(P, format!("{}: its rows can't be read: {e}", self.name)),
            };
            let there: HashSet<i64> = rows.iter().copied().collect();
            let lost: Vec<&i64> = acks.iter().filter(|n| !there.contains(n)).collect();
            if !lost.is_empty() || there.len() != rows.len() {
                w.problem(P, format!("{}: {} confirmed rows aren't in {table}, e.g. {:?}, and {} are there twice", self.name, lost.len(), &lost[..lost.len().min(5)], rows.len() - there.len()));
            }
        }
        w.note(P, format!("{}: {} confirmed, all there; longest wait {:.1}s (its client gives up after {PATIENCE:?}); errors: {errors:?}", self.name, acks.len(), longest as f64 / 1000.0));
    }
}
