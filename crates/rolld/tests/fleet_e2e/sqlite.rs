//! roll sqlite on the fleet: what its own cluster tests can't show, real nodes that die and stop while clients are at it.
//! Every client goes the way of a customer's: over HTTPS through the load balancer, by the database's own host name.
//!
//! - Four databases, at least one on each node, with a writer each. A write is one transaction over two tables. After an answer that
//!   leaves open whether it was done (`uncertain`, or a connection that broke), the same row is sent again: that its key is there
//!   already says that it was done. After one that says it wasn't (`busy`), the key being there is a fault.
//! - A reader: a count never falls below what was confirmed before it asked, and is the same in both tables.
//! - A read transaction and a WebSocket held open on each: they see one state while they last, and end with their database's node.
//! - One database a node that sleeps through the kill: the dead node's is asked for right after it.
//! - A token revoked through one node is refused by the next request through another.

use super::*;
use futures_util::SinkExt;
use tokio_tungstenite::tungstenite::{Message as Frame, client::IntoClientRequest, http::HeaderValue};

const P: Product = Product::Sqlite;
const BUSY: usize = 4;
/// How long after a node was killed each writer may wait for its next confirmation.
const AFTER_KILL: Duration = Duration::from_secs(30);

struct Db {
    id: String,
    host: String,
    token: String,
    sent: Mutex<BTreeMap<i64, String>>,
    acks: Mutex<Vec<(i64, Instant)>>,
}

/// Something held open on a database that ended.
struct End {
    db: usize,
    what: &'static str,
    opened: Instant,
    at: Instant,
    how: String,
}

pub struct Sqlite {
    http: reqwest::Client,
    busy: Vec<Db>,
    /// By the node each belongs to.
    asleep: Vec<Db>,
    ends: Mutex<Vec<End>>,
    /// What is open now, since when.
    open: Mutex<BTreeMap<(usize, &'static str), Instant>>,
    kills: Mutex<Vec<Instant>>,
    recovered: AtomicU64,
}

/// What a node had when it went: its databases, and what was open on them.
pub struct Before {
    node: usize,
    at: Instant,
    open: Vec<(usize, &'static str)>,
}

struct Loopback;

impl reqwest::dns::Resolve for Loopback {
    fn resolve(&self, _: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async { Ok(Box::new(std::iter::once(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))) as reqwest::dns::Addrs) })
    }
}

fn key(d: &Db) -> String {
    format!("sqlite:db:{}", d.id)
}

fn kind(a: &Answer) -> String {
    match (a.status, a.body["code"].as_str().unwrap_or_default()) {
        (503, "busy") => "busy".into(),
        (500, "uncertain") => "uncertain".into(),
        (status, code) => format!("{status} {code} {}", a.text.chars().take(80).collect::<String>()),
    }
}

/// A row's content: its own, and of many lengths.
fn content(db: &str, n: i64) -> String {
    format!("{db}/{n}/{}", "x".repeat((n * 37 % 400) as usize))
}

impl Sqlite {
    async fn query(&self, w: &World, d: &Db, path: &str, body: &Value) -> Result<Answer, String> {
        send(self.http.post(format!("https://{}:{}{path}", d.host, w.ports.https)).bearer_auth(&d.token).json(body)).await
    }

    /// A query that must succeed in the end: its rows.
    async fn rows(&self, w: &World, d: &Db, body: Value) -> Result<Vec<Value>, String> {
        retry(w, P, |_| async {
            match self.query(w, d, "/query", &body).await {
                Ok(a) if a.status == 200 => Step::Done(a.body["results"][0]["rows"].as_array().cloned().unwrap_or_default()),
                Ok(a) => Step::Retry(kind(&a), a.retry_after),
                Err(k) => Step::Retry(k, None),
            }
        })
        .await
    }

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
        let open = self.open.lock().keys().filter(|(db, _)| held.contains(db)).copied().collect();
        Before { node, at: Instant::now(), open }
    }

    /// `b`'s node is gone: what was open on its databases must have ended. A drained node says so to a socket, and why.
    pub async fn after(&self, w: &World, b: Before, drained: bool) {
        let ended = |db, what| self.ends.lock().iter().find(|e| (e.db, e.what) == (db, what) && e.opened <= b.at && e.at >= b.at).map(|e| (e.how.clone(), e.at - b.at));
        let give = Instant::now() + Duration::from_secs(15);
        for (db, what) in b.open {
            while ended(db, what).is_none() && Instant::now() < give {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let id = &self.busy[db].id;
            match ended(db, what) {
                None => w.problem(P, format!("a {what} on {id} went on after its node, {}, was gone", NODES[b.node])),
                Some((how, after)) => {
                    eprintln!("sqlite: a {what} on {id} ended {:.1}s after {} went: {how}", after.as_secs_f64(), NODES[b.node]);
                    // Whichever comes first: the lease goes (1012), or the server stops (1001, which is also said for other reasons).
                    if drained && what == "socket" && !how.starts_with("1012 ") && !(how.starts_with("1001 ") && how.contains("stopping")) {
                        w.problem(P, format!("a socket on {id} ended as {how:?} when {} was drained: its client isn't told why", NODES[b.node]));
                    }
                }
            }
        }
    }

    /// Before the kill: the databases that are to sleep through it do.
    pub async fn sleeping(&self, w: &World, ddb: &aws_sdk_dynamodb::Client, tl: &mut Timeline) {
        let t = Instant::now();
        loop {
            let awake: Vec<String> = leases(ddb).await.into_iter().filter(|(k, _, free)| !free && self.asleep.iter().any(|d| key(d) == *k)).map(|l| l.0).collect();
            if awake.is_empty() {
                tl.add(w, format!("sqlite: the databases left alone sleep ({:.1}s waited for that)", t.elapsed().as_secs_f64()));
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
            match s.rows(&w, d, json!({ "sql": "SELECT id, v FROM a" })).await {
                Ok(rows) if rows == [json!([0, content(&d.id, 0)])] => w.note(P, format!("the one that slept through the kill answered {:.1}s after it", at.elapsed().as_secs_f64())),
                Ok(rows) => w.problem(P, format!("the one that slept through the kill has {rows:?}")),
                Err(e) => w.problem(P, format!("the one that slept through the kill: {e}")),
            }
        })
    }

    /// A token works through each node, is revoked through one, and the next request through another is refused.
    pub fn revoked(&self, w: &World) {
        let d = &self.busy[0];
        let curl = |node: usize, method: &str, url: &str, token: &str, body: &str, more: &[&str]| -> (String, Value) {
            let (name, auth) = (container(node), format!("authorization: Bearer {token}"));
            let mut args = vec!["exec", &name, "curl", "-s", "-m", "20", "-X", method, "-w", "\n%{http_code}", "-H", &auth, "-H", "content-type: application/json", "-d", body, url];
            args.extend(more);
            let out = docker(&args);
            let (text, status) = out.rsplit_once('\n').unwrap_or(("", &out));
            (status.to_string(), serde_json::from_str(text).unwrap_or(Value::Null))
        };
        let tokens = format!("http://127.0.0.1:7070/v1/sqlite/databases/{}/tokens", d.id);
        for (node, name) in NODES[..3].iter().enumerate() {
            let other = (node + 1) % 3;
            let (status, t) = curl(node, "POST", &tokens, TOKEN, r#"{"name":"short"}"#, &[]);
            let (Some(id), Some(token)) = (t["id"].as_str(), t["token"].as_str()) else {
                w.problem(P, format!("a token made through {name}: {status} {t}"));
                continue;
            };
            // At that node's own HTTPS port, by the database's name and with the load balancer's header, as a client's
            // request comes. (Its certificate is checked by every other request of the test.)
            let (url, there) = (format!("https://{}:8443/query", d.host), format!("{}:8443:127.0.0.1", d.host));
            let ask = |at: usize| curl(at, "POST", &url, token, r#"{"sql":"SELECT 1"}"#, &["--haproxy-protocol", "--resolve", &there, "-k"]).0;
            let works = ask(other);
            let (gone, _) = curl(node, "DELETE", &format!("{tokens}/{id}"), TOKEN, "", &[]);
            let refused = ask(other);
            if (works.as_str(), gone.as_str(), refused.as_str()) != ("200", "200", "401") {
                w.problem(P, format!("a token revoked through {name}: before {works}, revoking {gone}, then through {} {refused}", NODES[other]));
            }
        }
        w.note(P, "a token revoked through one node was asked for through another, three times".into());
    }

    pub fn start(self: &Arc<Self>, w: &Arc<World>, tasks: &mut Vec<tokio::task::JoinHandle<()>>) {
        for i in 0..self.busy.len() {
            tasks.push(tokio::spawn(writer(w.clone(), self.clone(), i)));
            tasks.push(tokio::spawn(reader(w.clone(), self.clone(), i)));
            tasks.push(tokio::spawn(held(w.clone(), self.clone(), i, "transaction")));
            tasks.push(tokio::spawn(held(w.clone(), self.clone(), i, "socket")));
        }
    }

    pub async fn verify(&self, w: &World) {
        let mut verified = 0;
        for d in &self.busy {
            let (sent, acks) = (d.sent.lock().clone(), d.acks.lock().clone());
            let (mut a, mut b) = (BTreeMap::new(), BTreeMap::new());
            for (table, into) in [("a", &mut a), ("b", &mut b)] {
                let mut from = i64::MIN;
                loop {
                    let page = json!({ "sql": format!("SELECT id, v FROM {table} WHERE id > ? ORDER BY id LIMIT 1000"), "params": [from.max(-1)], "read_only": true });
                    let rows = match self.rows(w, d, page).await {
                        Ok(r) => r,
                        Err(e) => {
                            w.problem(P, format!("{} couldn't be read back: {e}", d.id));
                            return;
                        }
                    };
                    for r in &rows {
                        let (n, v) = (r[0].as_i64().unwrap_or(i64::MIN), r[1].as_str().unwrap_or_default().to_string());
                        from = n;
                        if into.insert(n, v).is_some() {
                            w.problem(P, format!("{}: row {n} is in {table} twice", d.id));
                        }
                    }
                    if rows.len() < 1000 {
                        break;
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
            w.note(P, format!("{}: {} confirmed; longest wait {}; the next after the kill in {}", d.id, acks.len(), longest.unwrap_or_default(), after.join(", ")));
            let usage = ok(w, "GET", &w.api(&format!("/v1/sqlite/databases/{}/usage?days=1", d.id)), None).await;
            if usage["storage_bytes"].as_u64().unwrap_or(0) == 0 {
                w.problem(P, format!("{}: its usage says it stores nothing: {usage}", d.id));
            }
        }
        w.note(P, format!("{} writes were sent again and found done", self.recovered.load(Ordering::SeqCst)));
        let mut hows: BTreeMap<(&str, String), u64> = BTreeMap::new();
        self.ends.lock().iter().for_each(|e| *hows.entry((e.what, e.how.clone())).or_default() += 1);
        w.note(P, format!("held open, and how they ended: {hows:?}"));
        w.stat(P, |s| s.verified = verified);
    }
}

/// Databases until each node has two of its own and there is one more: `BUSY` to write to, one a node to leave alone.
pub async fn setup(w: &World) -> Arc<Sqlite> {
    let http = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_secs(5))
        .dns_resolver(Arc::new(Loopback))
        .tls_certs_only([reqwest::Certificate::from_pem(w.ca_pem.as_bytes()).unwrap()])
        .build()
        .unwrap();
    let mut own: [Vec<Db>; 3] = Default::default();
    let mut more = None;
    for i in 0.. {
        assert!(i < 60, "sixty databases, and not two for each node");
        let made = ok(w, "POST", &w.api("/v1/sqlite/databases"), Some(json!({ "name": format!("fleet-{i}") }))).await;
        let (id, token) = (made["id"].as_str().unwrap().to_string(), made["auth"]["token"].as_str().unwrap().to_string());
        let host = format!("{id}.sqlite.{REGION}.{DOMAIN}");
        assert!(made["http_url"].as_str().is_some_and(|u| u.contains(&host)), "its address is its own host name: {made}");
        let d = Db { id, host, token, sent: Mutex::default(), acks: Mutex::default() };
        let members = NODES.map(member);
        let node = roll_cluster::placement::rendezvous(&key(&d), members[..3].iter().map(String::as_str)).and_then(|n| members.iter().position(|m| m == n)).unwrap();
        if own[node].len() < 2 {
            own[node].push(d);
        } else if more.is_none() {
            more = Some(d);
        } else {
            ok(w, "DELETE", &w.api(&format!("/v1/sqlite/databases/{}", d.id)), None).await;
        }
        if more.is_some() && own.iter().all(|o| o.len() == 2) {
            break;
        }
    }
    let asleep: Vec<Db> = own.iter_mut().map(|o| o.pop().unwrap()).collect();
    let busy: Vec<Db> = own.into_iter().flatten().chain(more).collect();
    assert_eq!(busy.len(), BUSY);
    let s = Sqlite { http, busy, asleep, ends: Mutex::default(), open: Mutex::default(), kills: Mutex::default(), recovered: AtomicU64::new(0) };
    for d in s.asleep.iter().chain(&s.busy) {
        // (`b` has no key: a row that is written twice would be there twice.)
        for sql in ["CREATE TABLE IF NOT EXISTS a (id INTEGER PRIMARY KEY, v TEXT NOT NULL)", "CREATE TABLE IF NOT EXISTS b (id INTEGER NOT NULL, v TEXT NOT NULL)"] {
            s.rows(w, d, json!({ "sql": sql })).await.expect("its tables");
        }
    }
    for d in &s.asleep {
        s.rows(w, d, json!({ "sql": "INSERT OR IGNORE INTO a VALUES (0, ?)", "params": [content(&d.id, 0)] })).await.expect("its row");
    }
    // Only what happens from here on counts.
    w.stat(P, |s| s.errors.clear());
    Arc::new(s)
}

async fn writer(w: Arc<World>, s: Arc<Sqlite>, i: usize) {
    let d = &s.busy[i];
    let mut n = 0;
    while w.running() {
        n += 1;
        let v = content(&d.id, n);
        d.sent.lock().insert(n, v.clone());
        w.write(P);
        let body = json!({ "statements": [
            { "sql": "INSERT INTO a VALUES (?, ?)", "params": [n, v] },
            { "sql": "INSERT INTO b VALUES (?, ?)", "params": [n, v] },
        ] });
        // Whether one of the attempts may have been done without saying so.
        let unclear = AtomicBool::new(false);
        let done = retry(&w, P, |_| async {
            match s.query(&w, d, "/query", &body).await {
                Ok(a) if a.status == 200 => Step::Done(false),
                Ok(a) if a.status == 400 && a.body["sqlite_code"] == "SQLITE_CONSTRAINT_PRIMARYKEY" => match unclear.load(Ordering::SeqCst) {
                    true => Step::Done(true),
                    false => Step::Fail("it is there, though every answer so far said that nothing was done".into()),
                },
                Ok(a) => {
                    let kind = kind(&a);
                    if kind != "busy" {
                        unclear.store(true, Ordering::SeqCst);
                    }
                    Step::Retry(kind, a.retry_after)
                }
                Err(kind) => {
                    if kind != "connect" {
                        unclear.store(true, Ordering::SeqCst);
                    }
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

async fn reader(w: Arc<World>, s: Arc<Sqlite>, i: usize) {
    let d = &s.busy[i];
    while w.running() {
        let least = d.acks.lock().len() as i64;
        match s.rows(&w, d, json!({ "sql": "SELECT (SELECT count(*) FROM a), (SELECT count(*) FROM b)", "read_only": true })).await {
            Ok(rows) => {
                let (a, b) = (rows[0][0].as_i64().unwrap_or(-1), rows[0][1].as_i64().unwrap_or(-1));
                if a < least || a != b {
                    w.problem(P, format!("{}: {least} rows were confirmed, and then a reader saw {a} and {b}", d.id));
                }
            }
            Err(e) => w.problem(P, format!("{}: counting: {e}", d.id)),
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Holds a read transaction (over HTTP, by its baton) or a WebSocket open, asks on it every second, and opens the next when it ends.
async fn held(w: Arc<World>, s: Arc<Sqlite>, i: usize, what: &'static str) {
    while w.running() {
        let mut opened = None;
        let how = if what == "socket" { socket(&w, &s, i, &mut opened).await } else { transaction(&w, &s, i, &mut opened).await };
        s.open.lock().remove(&(i, what));
        let (Some(opened), Some(how)) = (opened, how) else {
            tokio::time::sleep(Duration::from_millis(250)).await;
            continue;
        };
        s.ends.lock().push(End { db: i, what, opened, at: Instant::now(), how });
    }
}

fn now_open(s: &Sqlite, i: usize, what: &'static str, opened: &mut Option<Instant>) {
    let now = Instant::now();
    s.open.lock().insert((i, what), now);
    *opened = Some(now);
}

/// How it ended, or `None` when the test did.
async fn transaction(w: &World, s: &Sqlite, i: usize, opened: &mut Option<Instant>) -> Option<String> {
    let run = |sql: &str| json!({ "type": "execute", "stmt": { "sql": sql, "want_rows": true } });
    let count = "SELECT count(*) FROM a";
    let (mut baton, mut first) = (Value::Null, Value::Null);
    while w.running() {
        let requests = if baton.is_null() { json!([run("BEGIN"), run(count)]) } else { json!([run(count)]) };
        let a = match s.query(w, &s.busy[i], "/v2/pipeline", &json!({ "baton": baton, "requests": requests })).await {
            Ok(a) => a,
            Err(kind) => return Some(kind),
        };
        let last = a.body["results"].as_array().and_then(|r| r.last()).cloned().unwrap_or_default();
        if a.status != 200 || last["type"] != "ok" {
            return Some(last["error"]["code"].as_str().or(a.body["code"].as_str()).map_or_else(|| format!("{} {}", a.status, a.text.chars().take(80).collect::<String>()), str::to_string));
        }
        let saw = last["response"]["result"]["rows"][0][0]["value"].clone();
        if baton.is_null() {
            first = saw;
            now_open(s, i, "transaction", opened);
        } else if saw != first {
            w.problem(P, format!("{}: a transaction saw {first} rows and later {saw}", s.busy[i].id));
        }
        baton = a.body["baton"].clone();
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    None
}

async fn socket(w: &World, s: &Sqlite, i: usize, opened: &mut Option<Instant>) -> Option<String> {
    let d = &s.busy[i];
    let tls = tls_connect(w, w.ports.https, &d.host).await.ok()?;
    let mut req = format!("wss://{}:{}/", d.host, w.ports.https).into_client_request().unwrap();
    req.headers_mut().insert("sec-websocket-protocol", HeaderValue::from_static("hrana3"));
    let (mut ws, _) = tokio::time::timeout(ATTEMPT_TIMEOUT, tokio_tungstenite::client_async(req, tls)).await.ok()?.ok()?;
    let text = |v: Value| Frame::text(v.to_string());
    ws.send(text(json!({ "type": "hello", "jwt": d.token }))).await.ok()?;
    ws.send(text(json!({ "type": "request", "request_id": 0, "request": { "type": "open_stream", "stream_id": 1 } }))).await.ok()?;
    let (mut asked, mut heard) = (0, -1);
    while w.running() {
        // Each frame that comes, and every second a question.
        match tokio::time::timeout(Duration::from_secs(1), ws.next()).await {
            Err(_) => {
                if heard >= 0 {
                    asked += 1;
                    let ask = json!({ "type": "request", "request_id": asked, "request": { "type": "execute", "stream_id": 1, "stmt": { "sql": "SELECT 1", "want_rows": true } } });
                    if ws.send(text(ask)).await.is_err() {
                        return Some("broken".into());
                    }
                }
            }
            Ok(Some(Ok(Frame::Text(t)))) => {
                let v: Value = serde_json::from_str(&t).unwrap_or_default();
                if v["type"] == "response_ok" {
                    heard = v["request_id"].as_i64().unwrap_or(heard);
                    if opened.is_none() {
                        now_open(s, i, "socket", opened);
                    }
                }
            }
            Ok(Some(Ok(Frame::Close(c)))) => return Some(c.map_or("closed without a code".into(), |c| format!("{} {}", u16::from(c.code), c.reason))),
            Ok(Some(Ok(_))) => {}
            Ok(Some(Err(_)) | None) => return Some("broken".into()),
        }
    }
    None
}
