//! roll mysql on three nodes that die, freeze, lose touch, hand over and leave, with clients on real
//! sockets and slow object storage. Every node has a runtime of its own: when it dies, all it was
//! doing stops where it is.
//!
//! What clients are told is checked against what is stored in the end:
//!
//! - a commit that was acknowledged is there; one that was told to have failed isn't;
//! - each committed change was made to what the one before it left;
//! - an answer has every commit acknowledged before it was asked for (whichever node was asked),
//!   nothing older than an answer given before, nothing that was never committed, and of each
//!   transaction all or nothing.

#[path = "../../tenant-log/tests/common/mod.rs"]
mod bucket;
mod common;

use bucket::{Bucket, Faults};
use common::{Node, Shared};
use kv_store::StoreOptions;
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Error};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use roll_cluster::{Cluster, ClusterConfig, Memory, MemoryStore};
use roll_edge::splice::{Handlers, Signer, router};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tenant_control::Engine as _;
use tokio::runtime::Runtime;
use tokio::time::{sleep, timeout};

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

const SECRET: &str = "mysql nodes test secret";
const MS: Duration = Duration::from_millis(1);
/// What statements and transactions get when their database moves: as on a real node, more than is
/// between a lease that ran out and its next holder.
const GRACE: Duration = Duration::from_millis(3000);

/// What all nodes share.
struct World {
    shared: Shared,
    leases: MemoryStore,
    bucket: Arc<Bucket>,
    /// How long a lease that is handed over waits for its database.
    waits: Duration,
}

struct Machine {
    /// Taken when it ends.
    runtime: Option<Runtime>,
    node: Arc<Node>,
    cluster: Arc<Cluster>,
    bucket: Arc<Bucket>,
}

impl World {
    fn new(name: &str, seed: u64, faults: Faults) -> Arc<World> {
        Arc::new(World { shared: Shared::new(name), leases: MemoryStore::new(), bucket: Bucket::new(seed, faults), waits: MS * 1500 })
    }

    /// As with real nodes, where a lease waits for longer than statements and transactions may go on.
    fn patient(name: &str, seed: u64, faults: Faults) -> Arc<World> {
        Arc::new(World { waits: MS * 10_000, ..Arc::into_inner(World::new(name, seed, faults)).unwrap() })
    }

    async fn start(self: &Arc<Self>, name: &str) -> Machine {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let (w, bucket) = (self.clone(), self.bucket.another());
        let (objects, node_name) = (bucket.objects(), name.to_string());
        let started = runtime.spawn(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let (backend, mut cfg) = (Box::new(Memory::new(w.leases.clone())), ClusterConfig::for_tests(node_name.clone(), url, SECRET.as_bytes().to_vec()));
            cfg.handoff_timeout = w.waits;
            let cluster = tokio::task::spawn_blocking(move || Cluster::join(backend, cfg)).await.unwrap().unwrap();
            // Written out often, so that takeovers meet flushes and merges.
            let options = StoreOptions { memtable_bytes: 32 << 10, ..Default::default() };
            let node = w.shared.node_on(&node_name, Some(cluster.clone()), objects, options, GRACE).await;
            let handlers = Handlers::default();
            handlers.register_staying(mysql_control::cluster::PRODUCT, node.front.handler());
            let internal = mysql_control::api::router(node.mysql.clone())
                .layer(axum::middleware::from_fn_with_state(cluster.clone(), roll_cluster::accept_forwarded))
                .merge(router(Signer::new(SECRET).unwrap(), handlers));
            tokio::spawn(async move { axum::serve(listener, internal).await });
            (Arc::new(node), cluster)
        });
        let (node, cluster) = started.await.unwrap();
        Machine { runtime: Some(runtime), node, cluster, bucket }
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        if let Some(r) = self.runtime.take() {
            r.shutdown_background();
        }
    }
}

impl Machine {
    /// Run `f` as this machine would.
    async fn run<T: Send + 'static>(&self, f: impl Future<Output = T> + Send + 'static) -> T {
        self.runtime.as_ref().expect("it runs").spawn(f).await.unwrap()
    }

    /// A new database, made on this machine: its id and URL. (Object storage may refuse something.)
    async fn create(&self, name: &str) -> (String, String) {
        let (node, name) = (self.node.clone(), name.to_string());
        let made = async move {
            for _ in 0..5 {
                let (status, d) = node.call("POST", "/v1/mysql/databases", serde_json::json!({ "name": name })).await;
                if status.is_success() {
                    return (d["id"].as_str().unwrap().into(), d["user"]["url"].as_str().unwrap().into());
                }
            }
            panic!("a database can't be made");
        };
        self.run(made).await
    }

    fn has(&self, id: &str) -> bool {
        self.cluster.owns(&lease(id))
    }

    /// The process is gone, in the middle of whatever it did.
    fn die(self) {
        self.bucket.die();
        self.cluster.fault_kill();
    }

    /// The process is asked to stop.
    async fn leave(self) {
        let (node, cluster) = (self.node.clone(), self.cluster.clone());
        let left = self.run(async move {
            cluster.drain(MS * 5000).await;
            node.front.shutdown().await;
            node.mysql.control.log.flush().await.unwrap();
        });
        timeout(MS * 30_000, left).await.expect("a node that is asked to stop does");
    }
}

fn lease(id: &str) -> String {
    format!("mysql:db:{id}")
}

/// All of a node's cluster layer stands still, as when its machine is suspended, or goes on. (A release build can't, and
/// there only what renews leases does: what ends them goes on.)
fn suspend(c: &Cluster, on: bool) {
    #[cfg(debug_assertions)]
    c.fault_suspend(on);
    #[cfg(not(debug_assertions))]
    c.fault_freeze(on);
}

/// Which of `all` has database `id`, once it's where it stays: made on one node, it may belong on
/// another.
async fn owner(all: &[Machine], id: &str) -> usize {
    let found = async {
        loop {
            let home = |m: &Machine| m.cluster.preferred(&lease(id)).is_some_and(|n| n.id == m.cluster.node_id());
            if let Some(n) = all.iter().position(|m| m.has(id) && home(m)) {
                return n;
            }
            sleep(MS * 10).await;
        }
    };
    timeout(MS * 10_000, found).await.expect("some node has it")
}

fn code(e: &Error) -> Option<u16> {
    match e {
        Error::Server(e) => Some(e.code),
        _ => None,
    }
}

// -- one thing at a time

/// Run what a test begins with, until all of it is done: the machine may stand still, and object storage refuse
/// something. (So it must be fit to run twice.)
async fn set_up(m: &Machine, url: &str, all: &[&str]) {
    let began = Instant::now();
    loop {
        let r = async {
            let mut c = m.node.connect(url).await?;
            for sql in all {
                c.query_drop(*sql).await?;
            }
            Ok::<_, Error>(())
        };
        let Err(e) = r.await else { return };
        assert!(began.elapsed() < MS * 40_000, "{e}");
        sleep(MS * 50).await;
    }
}

async fn pair(name: &str) -> (Arc<World>, Vec<Machine>, String, String) {
    pair_in(World::new(name, 1, Faults { latency: MS * 5, ..Default::default() })).await
}

async fn patient_pair(name: &str) -> (Arc<World>, Vec<Machine>, String, String) {
    pair_in(World::patient(name, 1, Faults { latency: MS * 5, ..Default::default() })).await
}

async fn pair_in(w: Arc<World>) -> (Arc<World>, Vec<Machine>, String, String) {
    let all = vec![w.start("node-a").await, w.start("node-b").await];
    // (One that knows of no other takes every database for its own, and hands half of them over when it does.)
    let meet = async {
        while all.iter().any(|m| m.cluster.nodes().len() < all.len()) {
            sleep(MS * 10).await;
        }
    };
    timeout(MS * 15_000, meet).await.expect("they find each other");
    let (id, url) = all[0].create("d").await;
    set_up(&all[0], &url, &["CREATE TABLE IF NOT EXISTS t (a INT PRIMARY KEY)"]).await;
    (w, all, id, url)
}

async fn rows(c: &mut Conn) -> Vec<i64> {
    c.query("SELECT a FROM t ORDER BY a").await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_transaction_that_is_open_when_its_database_moves() {
    let (_w, all, id, url) = patient_pair("mysql_open_tx").await;
    // One that ends in time is stored, and found at the next owner.
    let at = owner(&all, &id).await;
    let mut c = all[at].node.connect(&url).await.unwrap();
    c.query_drop("BEGIN").await.unwrap();
    c.query_drop("INSERT INTO t VALUES (1)").await.unwrap();
    assert!(all[at].cluster.handoff(&lease(&id)));
    c.query_drop("COMMIT").await.unwrap();
    for m in &all {
        assert_eq!(rows(&mut m.node.connect(&url).await.unwrap()).await, [1]);
    }
    // One that doesn't is undone, its client told, and who waits for its locks gets them.
    let at = owner(&all, &id).await;
    let mut c = all[at].node.connect(&url).await.unwrap();
    c.query_drop("BEGIN").await.unwrap();
    c.query_drop("INSERT INTO t VALUES (2)").await.unwrap();
    assert!(all[at].cluster.handoff(&lease(&id)));
    let mut other = all[1 - at].node.connect(&url).await.unwrap();
    timeout(MS * 8000, other.query_drop("INSERT INTO t VALUES (2)")).await.expect("its lock is gone").unwrap();
    assert!(c.query_drop("COMMIT").await.is_err());
    assert_eq!(rows(&mut other).await, [1, 2]);
}

/// A node is asked to stop while a transaction is open. Whoever asks its databases for something meanwhile waits for them to move,
/// and then the next owner answers: nobody is sent away because the node they came by is going.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_waits_for_a_database_of_a_node_that_leaves_is_answered() {
    let (_w, mut all, id, url) = patient_pair("mysql_leaves_waiting").await;
    let at = owner(&all, &id).await;
    let mut held = all[at].node.connect(&url).await.unwrap();
    held.query_drop("BEGIN").await.unwrap();
    held.query_drop("INSERT INTO t VALUES (-1)").await.unwrap();
    let mut clients = Vec::new();
    for n in 0..20 {
        // Half of them by the other node.
        let c = all[if n % 2 == 0 { at } else { 1 - at }].node.connect(&url).await.unwrap();
        clients.push((n, c));
    }
    let leaves = all.remove(at);
    let began = Instant::now();
    let asks = clients.into_iter().map(|(n, mut c)| async move {
        // Until one has waited for the end of the move, which is when the transaction's time is over.
        for i in 0.. {
            let asked = Instant::now();
            c.query_drop(format!("INSERT INTO t VALUES ({})", n * 10_000 + i)).await.map_err(|e| format!("client {n}, after {:.1?}: {e}", began.elapsed()))?;
            if began.elapsed() > GRACE && asked.elapsed() > MS * 100 {
                return Ok(());
            }
            assert!(began.elapsed() < MS * 20_000, "nobody waits for a move");
            sleep(MS * 30).await;
        }
        Ok::<_, String>(())
    });
    let (told, ()) = tokio::join!(futures::future::join_all(asks), leaves.leave());
    let wrong: Vec<_> = told.into_iter().filter_map(Result::err).collect();
    assert!(wrong.is_empty(), "{} of 20 were sent away: {wrong:#?}", wrong.len());
    drop(held);
}

/// Clients ask something ten times a second, directly at a node that goes. Each of its connections ends, but while nobody waits for
/// anything on it: a command that was sent before that has its answer. (rv-wire's)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_asks_while_a_node_goes_is_answered() {
    let (_w, mut all, id, url) = patient_pair("mysql_asks_going").await;
    let at = owner(&all, &id).await;
    let mut clients = Vec::new();
    for n in 0..40 {
        clients.push((n, all[at].node.connect(&url).await.unwrap()));
    }
    let leaves = all.remove(at);
    let asks = clients.into_iter().map(|(n, mut c)| async move {
        let (mut rng, mut stored) = (StdRng::seed_from_u64(n as u64), Vec::new());
        for row in n * 10_000.. {
            let asked = Instant::now();
            if let Err(e) = c.query_drop(format!("INSERT INTO t VALUES ({row})")).await {
                // (A connection that had ended before says so at once.)
                let lost = asked.elapsed() > MS * 10 && !e.to_string().contains("1053");
                return (stored, lost.then_some((Instant::now(), row, e.to_string())));
            }
            stored.push(row);
            sleep(MS * rng.gen_range(50..150)).await;
        }
        (stored, None)
    });
    let began = Instant::now();
    let (of, ()) = tokio::join!(futures::future::join_all(asks), leaves.leave());
    let there: BTreeSet<i64> = rows(&mut all[0].node.connect(&url).await.unwrap()).await.into_iter().collect();
    assert!(of.iter().flat_map(|o| &o.0).all(|row| there.contains(row)), "an acknowledged row is lost");
    let lost: Vec<_> = of.iter().filter_map(|o| o.1.as_ref()).map(|(at, row, e)| format!("after {:.1?}, stored: {}: {e}", at.duration_since(began), there.contains(row))).collect();
    println!("ASKS {} of 40 had no answer: {lost:#?}", lost.len());
    // (At the end of its time a node can't wait for the last.)
    assert!(lost.len() <= 4, "{} of 40 had no answer: {lost:#?}", lost.len());
}

/// A database is to move, and a transaction holds that up: until it does, whoever logs in by another node is served
/// where it still is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn who_comes_by_another_node_while_a_move_waits_is_served() {
    let (_w, all, id, url) = patient_pair("mysql_move_waits").await;
    let at = owner(&all, &id).await;
    let mut c = all[at].node.connect(&url).await.unwrap();
    c.query_drop("BEGIN").await.unwrap();
    c.query_drop("INSERT INTO t VALUES (1)").await.unwrap();
    assert!(all[at].cluster.handoff(&lease(&id)));
    let mut other = all[1 - at].node.connect(&url).await.unwrap();
    other.query_drop("INSERT INTO t VALUES (2)").await.unwrap();
    // The database hasn't moved: this is still open.
    c.query_drop("COMMIT").await.unwrap();
    assert_eq!(rows(&mut other).await, [1, 2]);
}

/// A transaction is open on a node that loses its lease and doesn't notice; another node takes the
/// database, and a commit is acknowledged there. The first read of that transaction can't miss it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_node_without_the_lease_answers_nothing() {
    let (_w, all, id, url) = pair("mysql_lost_lease").await;
    let at = owner(&all, &id).await;
    let mut old = all[at].node.connect(&url).await.unwrap();
    old.query_drop("BEGIN").await.unwrap();
    old.query_drop("SELECT @@version").await.unwrap();
    // It neither renews its leases nor hears that they are gone: nothing on it does before it is asked.
    suspend(&all[at].cluster, true);
    let insert = async {
        while !all[1 - at].has(&id) {
            if let Ok(mut c) = all[1 - at].node.connect(&url).await {
                let _ = c.query_drop("DO 1").await;
            }
            sleep(MS * 20).await;
        }
        all[1 - at].node.connect(&url).await.unwrap().query_drop("INSERT INTO t VALUES (1)").await.unwrap();
    };
    timeout(MS * 15_000, insert).await.expect("the other node takes over");
    assert!(!cfg!(debug_assertions) || all[at].node.engine.in_use(&id), "something told the node, and this shows nothing");
    let told = timeout(MS * 5000, old.query::<i64, _>("SELECT COUNT(*) FROM t")).await.unwrap();
    assert!(told.as_ref().is_err() || told.as_ref().is_ok_and(|r| r == &[1]), "{told:?}");
}

/// Begin a transaction on `c` that has a lock, and sees `n` rows in table `t`: a commit that storage doesn't have yet has
/// some of them.
async fn begin_with_a_lock(c: &mut Conn, t: &str, n: usize) {
    let sees = async {
        loop {
            c.query_drop("BEGIN").await.unwrap();
            c.query_drop(format!("SELECT a FROM {t} WHERE a = 99 FOR UPDATE")).await.unwrap();
            if c.query::<i64, _>(format!("SELECT a FROM {t}")).await.unwrap().len() == n {
                return;
            }
            c.query_drop("ROLLBACK").await.unwrap();
            sleep(MS * 20).await;
        }
    };
    timeout(MS * 15_000, sees).await.expect("the commit is made");
}

/// A lock may come from a commit that is still on its way to storage. Its transaction reads what that wrote, and hears
/// how it ends only when it is stored. Until then nobody else is told of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_commit_on_its_way_is_read_by_who_may_wait_for_it() {
    let (_w, all, id, url) = pair("mysql_on_its_way").await;
    let node = &all[owner(&all, &id).await];
    let (mut writes, mut locks, mut reads) = (node.node.connect(&url).await.unwrap(), node.node.connect(&url).await.unwrap(), node.node.connect(&url).await.unwrap());
    writes.query_drop("INSERT INTO t VALUES (1)").await.unwrap();
    node.bucket.hold(Some("dblog/"));
    let writes = tokio::spawn(async move { writes.query_drop("INSERT INTO t VALUES (2)").await });
    begin_with_a_lock(&mut locks, "t", 2).await;
    assert_eq!(rows(&mut reads).await, [1]);
    let ends = tokio::spawn(async move { locks.query_drop("COMMIT").await });
    sleep(MS * 200).await;
    assert!(!ends.is_finished() && !writes.is_finished());
    node.bucket.hold(None);
    ends.await.unwrap().unwrap();
    assert_eq!(rows(&mut reads).await, [1, 2]);
    writes.await.unwrap().unwrap();
}

/// A client is told of its commit when object storage has it, not before; and if the node dies until then,
/// the row isn't there and nobody was told that it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_commit_is_told_only_once_it_is_stored() {
    let (_w, mut all, id, url) = pair("mysql_told_stored").await;
    let at = owner(&all, &id).await;
    let mut c = all[at].node.connect(&url).await.unwrap();
    c.query_drop("INSERT INTO t VALUES (1)").await.unwrap();
    all[at].bucket.hold(Some("dblog/"));
    let told = timeout(MS * 700, c.query_drop("INSERT INTO t VALUES (2)")).await;
    assert!(told.is_err(), "it isn't stored, and the client was told {told:?}");
    all.remove(at).die();
    let mut c = timeout(MS * 15_000, async {
        loop {
            match all[0].node.connect(&url).await {
                Ok(c) => return c,
                Err(_) => sleep(MS * 50).await,
            }
        }
    })
    .await
    .expect("the other node takes over");
    assert_eq!(rows(&mut c).await, [1]);
}

/// What a transaction with a lock read of a commit that is never stored: its node dies, or loses the database, in the
/// milliseconds until then. However the client ends the transaction, it isn't told that all is well. And nobody hears of
/// such a row from a statement by itself: that is answered when the commit is stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_is_well_with_what_was_read_of_a_commit_that_is_lost() {
    for dies in [true, false] {
        let (_w, mut all, id, url) = pair(&format!("mysql_never_stored_{dies}")).await;
        let at = owner(&all, &id).await;
        let node = all[at].node.clone();
        let mut writes = node.connect(&url).await.unwrap();
        writes.query_drop("INSERT INTO t VALUES (1)").await.unwrap();
        // (By its node and through the other one.)
        let mut open = Vec::new();
        for _ in 0..2 {
            for m in [&all[at], &all[1 - at]] {
                open.push(m.node.connect(&url).await.unwrap());
            }
        }
        let (mut commits, mut rolls_back) = (node.connect(&url).await.unwrap(), node.connect(&url).await.unwrap());
        let mut alone = node.connect(&url).await.unwrap();
        all[at].bucket.hold(Some("dblog/"));
        let writes = tokio::spawn(async move { writes.query_drop("INSERT INTO t VALUES (2)").await });
        for c in open.iter_mut().chain([&mut commits, &mut rolls_back]) {
            begin_with_a_lock(c, "t", 2).await;
        }
        let waits = [
            tokio::spawn(async move { commits.query_drop("COMMIT").await }),
            tokio::spawn(async move { rolls_back.query_drop("ROLLBACK").await }),
            tokio::spawn(async move { alone.query_drop("SELECT a FROM t WHERE a = 2 FOR UPDATE").await }),
        ];
        sleep(MS * 200).await;
        assert!(waits.iter().all(|w| !w.is_finished()), "it was answered before the commit was stored");
        let other = if dies {
            all.remove(at).die();
            0
        } else {
            // Another has it by then, without that commit; and only then storage answers the old one.
            all[at].cluster.fault_freeze(true);
            let other = async {
                loop {
                    // (Before it has the database itself, it asks the old one.)
                    if let Ok(mut c) = all[1 - at].node.connect(&url).await
                        && all[1 - at].has(&id)
                    {
                        return rows(&mut c).await;
                    }
                    sleep(MS * 50).await;
                }
            };
            assert_eq!(timeout(MS * 15_000, other).await.expect("the other node takes over"), [1]);
            all[at].bucket.hold(None);
            1 - at
        };
        for (w, what) in waits.into_iter().zip(["COMMIT", "ROLLBACK", "FOR UPDATE by itself"]) {
            let r = timeout(MS * 10_000, w).await.expect("an answer").unwrap();
            println!("dies: {dies}, {what} sent before: {:?}", r.as_ref().err().map(|e| e.to_string()));
            assert!(r.as_ref().is_err_and(|e| code(e).is_none_or(|c| c == 1053)), "{what}: {r:?}");
        }
        for (n, mut c) in open.into_iter().enumerate() {
            let what = ["ROLLBACK", "COMMIT"][n / 2];
            let r = timeout(MS * 10_000, c.query_drop(what)).await.expect("an answer");
            println!("dies: {dies}, {what} sent after, by {}: {:?}", ["its node", "the other"][n % 2], r.as_ref().err().map(|e| e.to_string()));
            assert!(r.as_ref().is_err_and(|e| code(e).is_none_or(|c| c == 1053)), "{what}: {r:?}");
        }
        assert!(writes.await.unwrap().is_err());
        let again = async {
            loop {
                match all[other].node.connect(&url).await {
                    Ok(c) => return c,
                    Err(_) => sleep(MS * 50).await,
                }
            }
        };
        let mut c = timeout(MS * 15_000, again).await.expect("the other node takes over");
        assert_eq!(rows(&mut c).await, [1]);
    }
}

/// A locking read by itself whose rows are too many to be kept until its end: none of them goes out before the commit they
/// come from is stored. A plain read as long doesn't wait: it has the rows from before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_locking_read_waits_for_what_it_read() {
    let (_w, all, id, url) = pair("mysql_long_lock").await;
    let node = &all[owner(&all, &id).await];
    let values: Vec<String> = (0..150).map(|n| format!("({}, REPEAT('x', 10000))", n + 100)).collect();
    let fill = format!("REPLACE INTO l VALUES {}", values.join(", "));
    let procedure = "CREATE PROCEDURE all_of_l() SELECT a, b FROM l FOR SHARE";
    set_up(node, &url, &["CREATE TABLE IF NOT EXISTS l (a INT PRIMARY KEY, b TEXT)", &fill, "DROP PROCEDURE IF EXISTS all_of_l", procedure]).await;
    let connect = async || node.node.connect(&url).await.unwrap();
    let (mut writes, mut locks, mut plain) = (connect().await, connect().await, connect().await);
    let reads = [connect().await, connect().await, connect().await, connect().await];
    node.bucket.hold(Some("dblog/"));
    let writes = tokio::spawn(async move { writes.query_drop("INSERT INTO l VALUES (1, REPEAT('y', 10000))").await });
    begin_with_a_lock(&mut locks, "l", 151).await;
    drop(locks);
    let (told, mut hears) = tokio::sync::mpsc::unbounded_channel();
    for (n, mut c) in reads.into_iter().enumerate() {
        let told = told.clone();
        tokio::spawn(async move {
            let answer = match n {
                0 => c.query_iter("SELECT a, b FROM l FOR SHARE").await.unwrap().map(|r| told.send((n, r.len())).unwrap()).await.unwrap().len(),
                1 => c.exec_iter("SELECT a, b FROM l WHERE a >= ? FOR SHARE", (0,)).await.unwrap().map(|r| told.send((n, r.len())).unwrap()).await.unwrap().len(),
                2 => c.query_iter("CALL all_of_l()").await.unwrap().map(|r| told.send((n, r.len())).unwrap()).await.unwrap().len(),
                // The same rows by way of a transaction may go: it hears how it ends.
                _ => {
                    c.query_drop("BEGIN").await.unwrap();
                    c.query_iter("SELECT a, b FROM l FOR SHARE").await.unwrap().map(|r| told.send((n, r.len())).unwrap()).await.unwrap().len()
                }
            };
            assert_eq!(answer, 151);
        });
    }
    drop(told);
    assert_eq!(timeout(MS * 5000, plain.query::<(i64, String), _>("SELECT a, b FROM l")).await.expect("a plain read waits for nothing").unwrap().len(), 150);
    let mut before = [0; 4];
    while let Ok(Some((n, _))) = timeout(MS * 700, hears.recv()).await {
        before[n] += 1;
    }
    assert_eq!(before, [0, 0, 0, 151], "rows that came before their commit was stored: as text, prepared, by a procedure, in a transaction");
    node.bucket.hold(None);
    let mut after = before;
    while let Some((n, _)) = timeout(MS * 15_000, hears.recv()).await.expect("they end") {
        after[n] += 1;
    }
    assert_eq!(after, [151; 4]);
    writes.await.unwrap().unwrap();
}

/// The same when the commit is never stored, and the node is there and may still answer: it hears so from storage, and its lease
/// goes on. The client has the error, and none of the rows that never were before it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_locking_read_that_fails_has_told_no_rows() {
    let mut wrong = Vec::new();
    let rounds: usize = std::env::var("ROLL_NODES_ROUNDS").map_or(1, |s| s.parse().unwrap());
    // (Of the longest, more than is kept until the end: it waits as it goes. By many rows, as a large value is stored
    // before its commit.)
    for (what, rows, size) in [("short", 20, 10), ("long", 20, 10_000), ("longest", 160, 10_000)].repeat(rounds) {
        let (_w, all, id, url) = pair(&format!("mysql_untold_{what}")).await;
        let at = owner(&all, &id).await;
        let node = &all[at];
        set_up(node, &url, &["CREATE TABLE IF NOT EXISTS l (a INT PRIMARY KEY, b TEXT)"]).await;
        let connect = async || node.node.connect(&url).await.unwrap();
        let (mut writes, mut locks) = (connect().await, connect().await);
        let mut readers = Vec::new();
        for _ in 0..16 {
            readers.push(connect().await);
        }
        node.bucket.hold(Some("dblog/"));
        let values: Vec<String> = (0..rows).map(|n| format!("({n}, REPEAT('x', {size}))")).collect();
        let writes = tokio::spawn(async move { writes.query_drop(format!("INSERT INTO l VALUES {}", values.join(", "))).await });
        begin_with_a_lock(&mut locks, "l", rows).await;
        drop(locks);
        // How many rows each was given, and what it heard then.
        let reads: Vec<_> = readers
            .into_iter()
            .map(|mut c| {
                tokio::spawn(async move {
                    let mut r = c.query_iter("SELECT a, b FROM l FOR SHARE").await.map_err(|e| (0, e.to_string()))?;
                    let mut n = 0;
                    loop {
                        match r.next().await {
                            Ok(Some(_)) => n += 1,
                            Ok(None) => return Ok(n),
                            Err(e) => return Err((n, e.to_string())),
                        }
                    }
                })
            })
            .collect();
        sleep(MS * 300).await;
        assert!(reads.iter().all(|r| !r.is_finished()));
        // Another's claim: what this one is about to store is refused.
        let log = all[1 - at].node.mysql.control.log.clone();
        let tenant = all[1 - at].node.mysql.control.catalog.live(&id).unwrap().tenant;
        all[1 - at].run(async move { log.fence(&tenant).await.unwrap() }).await;
        node.bucket.hold(None);
        let mut told = BTreeMap::<String, u32>::new();
        for r in reads {
            let r: Result<i32, (i32, String)> = timeout(MS * 15_000, r).await.expect("an answer").unwrap();
            if !matches!(r, Err((0, _))) {
                wrong.push(format!("{what}: {r:?}"));
            }
            *told.entry(format!("{r:?}")).or_default() += 1;
        }
        println!("{what}: {told:?}; the node has its lease: {}", node.has(&id));
        assert!(writes.await.unwrap().is_err());
    }
    assert!(wrong.is_empty(), "rows that never were, and how many: {} times, {wrong:?}", wrong.len());
}

/// The same through the query route, whose answer ends before the rows do: what it has by then is no answer either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cut_off_answer_has_no_rows_that_never_were() {
    let (_w, all, id, url) = pair("mysql_untold_query").await;
    let at = owner(&all, &id).await;
    let node = &all[at];
    set_up(node, &url, &["CREATE TABLE IF NOT EXISTS l (a INT PRIMARY KEY, c INT, b TEXT)"]).await;
    let (mut writes, mut locks) = (node.node.connect(&url).await.unwrap(), node.node.connect(&url).await.unwrap());
    // (More than 8 MB.)
    for from in (0..1000).step_by(100) {
        let values: Vec<String> = (from..from + 100).map(|n| format!("({n}, 0, REPEAT('x', 10000))")).collect();
        writes.query_drop(format!("INSERT INTO l VALUES {}", values.join(", "))).await.unwrap();
    }
    let ask = |sql: &'static str| {
        let (node, path) = (node.node.clone(), format!("/v1/mysql/databases/{id}/query"));
        all[at].runtime.as_ref().unwrap().spawn(async move { node.call("POST", &path, serde_json::json!({ "sql": sql })).await })
    };
    const READ: &str = "SELECT a, c, b FROM l FOR SHARE";
    let first = |said: &serde_json::Value| (said["results"][0]["truncated"].clone(), said["results"][0]["rows"][0][1].clone());
    let (status, said) = ask(READ).await.unwrap();
    assert!(status.is_success() && first(&said) == (true.into(), 0.into()), "{status} {:?}", first(&said));
    // (What was written is in tables by then: a transaction waits for storage before its first lock if much of it isn't.)
    sleep(MS * 3000).await;
    node.bucket.hold(Some("dblog/"));
    let writes = tokio::spawn(async move { writes.query_drop("UPDATE l SET c = 1 WHERE a = 0").await });
    let changed = async {
        loop {
            locks.query_drop("BEGIN").await.unwrap();
            locks.query_drop("SELECT a FROM l WHERE a = 5000 FOR UPDATE").await.unwrap();
            let c: Option<i64> = locks.query_first("SELECT c FROM l WHERE a = 0").await.unwrap();
            locks.query_drop("ROLLBACK").await.unwrap_or(());
            if c == Some(1) {
                return;
            }
            sleep(MS * 20).await;
        }
    };
    // (Its ROLLBACK waits for storage, so this one may not end.)
    let _ = timeout(MS * 1000, changed).await;
    // (It reads its 8 MB, which takes about a second here, and has to be done with that.)
    let read = ask(READ);
    sleep(MS * 3000).await;
    assert!(!read.is_finished(), "it has the row that isn't stored, and waits for it");
    let log = all[1 - at].node.mysql.control.log.clone();
    let tenant = all[1 - at].node.mysql.control.catalog.live(&id).unwrap().tenant;
    all[1 - at].run(async move { log.fence(&tenant).await.unwrap() }).await;
    node.bucket.hold(None);
    let (status, said) = timeout(MS * 15_000, read).await.expect("an answer").unwrap();
    assert!(!status.is_success(), "{status}, and the first row has {:?}", first(&said));
    assert!(writes.await.unwrap().is_err());
}

/// What a long locking read costs while others write: how long it takes, and how long its locks are held. (Not a test: it
/// says what it measured. `--ignored`.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn how_long_a_long_locking_read_takes() {
    let w = World::new("mysql_long_cost", 1, Faults { latency: MS * 30, jitter: MS * 10, ..Default::default() });
    let all = [w.start("node-a").await];
    let (_, url) = all[0].create("d").await;
    set_up(&all[0], &url, &["CREATE TABLE IF NOT EXISTS o (a INT PRIMARY KEY, b INT)", "REPLACE INTO o VALUES (0, 0), (1, 0), (2, 0), (3, 0)", "CREATE TABLE IF NOT EXISTS l (a INT PRIMARY KEY, b VARCHAR(100))"]).await;
    let mut c = all[0].node.connect(&url).await.unwrap();
    for from in (0..40_000).step_by(2000) {
        let values: Vec<String> = (from..from + 2000).map(|n| format!("({n}, REPEAT('x', 100))")).collect();
        c.query_drop(format!("INSERT INTO l VALUES {}", values.join(", "))).await.unwrap();
    }
    let over = Arc::new(AtomicBool::new(false));
    for writers in [0, 4] {
        for n in 0..writers {
            let (mut c, over) = (all[0].node.connect(&url).await.unwrap(), over.clone());
            tokio::spawn(async move {
                while !over.load(SeqCst) {
                    if c.query_drop(format!("UPDATE o SET b = b + 1 WHERE a = {n}")).await.is_err() {
                        return;
                    }
                }
            });
        }
        for sql in ["SELECT a, b FROM l", "SELECT a, b FROM l FOR SHARE", "SELECT a, b FROM l FOR UPDATE"] {
            let mut took = Vec::new();
            for _ in 0..3 {
                let began = Instant::now();
                assert_eq!(c.query::<(i64, String), _>(sql).await.unwrap().len(), 40_000);
                took.push(began.elapsed().as_millis());
            }
            println!("COST {writers} writers to another table, {sql}: {took:?} ms");
        }
    }
    over.store(true, SeqCst);
}

/// What such a node still has of the database is another's to write. (Storage would refuse most of it. But
/// who has the database now may have opened it without a write, and the old owner's would throw it out.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_node_without_the_lease_writes_nothing_more() {
    let (_w, all, id, url) = pair("mysql_lost_writes").await;
    let at = owner(&all, &id).await;
    let mut c = all[at].node.connect(&url).await.unwrap();
    // More than go into the manifest: a close in good order has to write that.
    for n in 1..6 {
        c.query_drop(format!("INSERT INTO t VALUES ({n})")).await.unwrap();
    }
    c.query_drop("BEGIN").await.unwrap();
    c.query_drop("INSERT INTO t VALUES (9)").await.unwrap();
    let puts = || all[at].node.mysql.control.log.stats().puts;
    all[at].cluster.fault_freeze(true);
    let before = puts();
    timeout(MS * 15_000, async { while all[at].node.engine.in_use(&id) { sleep(MS * 10).await } }).await.expect("it lets the database go");
    sleep(MS * 300).await;
    assert_eq!(puts(), before, "it wrote after its lease was over");
    timeout(MS * 15_000, async { while all[1 - at].node.connect(&url).await.is_err() { sleep(MS * 50).await } }).await.unwrap();
    assert_eq!(rows(&mut all[1 - at].node.connect(&url).await.unwrap()).await, [1, 2, 3, 4, 5]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_node_that_dies_without_a_word() {
    let (_w, mut all, id, url) = pair("mysql_dead_node").await;
    let at = owner(&all, &id).await;
    let mut through = all[1 - at].node.connect(&url).await.unwrap();
    through.query_drop("INSERT INTO t VALUES (1)").await.unwrap();
    let mut open = all[1 - at].node.connect(&url).await.unwrap();
    open.query_drop("BEGIN").await.unwrap();
    open.query_drop("INSERT INTO t VALUES (2)").await.unwrap();
    // (The one it's open on, should it have moved since.)
    let at = all.iter().position(|m| m.has(&id)).unwrap();
    all.remove(at).die();
    // Its clients hear of it at once, wherever they came in. One that goes on may not believe that
    // it's still in its transaction.
    assert!(timeout(MS * 2000, open.query_drop("INSERT INTO t VALUES (3)")).await.expect("the connection ends").is_err());
    assert!(timeout(MS * 2000, through.query_drop("DO 1")).await.expect("the connection ends").is_err());
    let again = async {
        loop {
            match all[0].node.connect(&url).await {
                Ok(c) => return c,
                Err(_) => sleep(MS * 50).await,
            }
        }
    };
    let mut c = timeout(MS * 15_000, again).await.expect("the other node takes over");
    assert_eq!(rows(&mut c).await, [1]);
}

/// Connections alone keep no lease: a session that sleeps wakes wherever its database is by then, if
/// its user is still who it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sleeping_database_needs_no_lease() {
    let (_w, all, id, url) = pair("mysql_sleeping").await;
    let (mut a, mut b) = (all[0].node.connect(&url).await.unwrap(), all[1].node.connect(&url).await.unwrap());
    a.query_drop("SET @x = 7").await.unwrap();
    let asleep = async {
        while all.iter().any(|m| m.node.engine.in_use(&id)) {
            sleep(MS * 20).await;
        }
    };
    timeout(MS * 10_000, asleep).await.expect("two sleeping connections keep it in use");
    // As the control plane does after a while.
    let give_back = async || {
        for m in &all {
            m.cluster.retire(&lease(&id));
        }
        while all.iter().any(|m| m.has(&id)) {
            sleep(MS * 10).await;
        }
    };
    timeout(MS * 5000, give_back()).await.unwrap();
    b.query_drop("INSERT INTO t VALUES (1)").await.unwrap();
    assert_eq!(a.query_first::<i64, _>("SELECT @x + (SELECT COUNT(*) FROM t)").await.unwrap(), Some(8));
    // A new password, while they sleep and no node has the database.
    timeout(MS * 10_000, async { while all.iter().any(|m| m.node.engine.in_use(&id)) { sleep(MS * 20).await } }).await.unwrap();
    timeout(MS * 5000, give_back()).await.unwrap();
    let (node, path) = (all[0].node.clone(), format!("/v1/mysql/databases/{id}/users/app/password"));
    all[0].run(async move { node.ok("POST", &path, serde_json::Value::Null).await }).await;
    for c in [&mut a, &mut b] {
        assert!(c.query_drop("DO 1").await.is_err(), "the old password's session goes on");
    }
}

// -- everything at once

const KEYS: u32 = 6;
const EACH: i64 = 100;
/// Commits of each database that a storm waits for.
const ENOUGH: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    /// Told that it's stored, at that moment.
    Stored(Instant),
    /// Nobody knows.
    Unknown,
    /// Told that it isn't, or it never got to its commit.
    Failed,
}

struct Txn {
    id: u64,
    /// The rows it changed, and whose change it found there.
    changed: Vec<(u32, u64)>,
    asked: Option<Instant>,
    end: End,
    /// What it read with locks. A lock can lead to a commit that isn't stored yet: that counts as told
    /// only when the transaction's end is answered. (So does a plain read after a lock.)
    reads: Vec<Read>,
}

struct Read {
    began: Instant,
    ended: Instant,
    /// From when on others have to know as much. `None`: its transaction didn't end well, and it may be of a commit that
    /// was never stored. It isn't older than what others were told before it, all the same.
    told: Option<Instant>,
    /// Row, whose change it is, its money.
    rows: Vec<(u32, u64, i64)>,
    what: &'static str,
}

struct Database {
    id: String,
    url: String,
    ids: AtomicU64,
    txns: Mutex<Vec<Txn>>,
    reads: Mutex<Vec<Read>>,
    /// What took a client longer than two seconds: when it began, how long, what.
    slow: Mutex<Vec<(Instant, Duration, String)>>,
}

struct Client {
    /// It connects anew for everything it does, as functions do: so it finds a new owner at once, when
    /// those that stay connected still wait for the old one.
    brief: bool,
    /// It changes nothing: a change is the first to find out that another node has the database, and ends all reads here.
    only_reads: bool,
    db: Arc<Database>,
    ports: Arc<Mutex<Vec<u16>>>,
    rng: StdRng,
}

impl Client {
    /// No statement takes longer than a lease, its takeover and what it waits for.
    async fn soon<T>(&self, what: &str, f: impl Future<Output = T>) -> T {
        let began = Instant::now();
        let r = timeout(MS * 40_000, f).await.unwrap_or_else(|_| panic!("{what} hangs"));
        if began.elapsed() > MS * 2000 {
            self.db.slow.lock().unwrap().push((began, began.elapsed(), what.into()));
        }
        r
    }

    async fn connect(&mut self) -> Conn {
        let (began, db) = (Instant::now(), self.db.clone());
        loop {
            let port = {
                let ports = self.ports.lock().unwrap();
                ports[self.rng.gen_range(0..ports.len())]
            };
            let opts = mysql_async::OptsBuilder::from_opts(mysql_async::Opts::from_url(&self.db.url).unwrap()).tcp_port(port).prefer_socket(false);
            match self.soon("a login", Conn::new(opts)).await {
                Ok(c) => {
                    if began.elapsed() > MS * 2000 {
                        db.slow.lock().unwrap().push((began, began.elapsed(), "being let in".into()));
                    }
                    return c;
                }
                Err(e) => assert!(began.elapsed() < MS * 40_000, "nobody lets a client in: {e}"),
            }
            sleep(MS * 50).await;
        }
    }

    async fn read(&mut self, c: &mut Conn, sql: String) -> Result<Read, Error> {
        let began = Instant::now();
        let prepared = self.rng.gen_bool(0.3);
        let rows: Vec<(u32, u64, i64)> = if prepared { self.soon("a read", c.exec(sql, ())).await? } else { self.soon("a read", c.query(sql)).await? };
        let ended = Instant::now();
        Ok(Read { began, ended, told: Some(ended), rows, what: "a read" })
    }

    /// Move money from one row to another.
    async fn transfer(&mut self, c: &mut Conn, t: &mut Txn) -> Result<(), Error> {
        self.soon("BEGIN", c.query_drop("BEGIN")).await?;
        let from = self.rng.gen_range(0..KEYS);
        let to = (from + self.rng.gen_range(1..KEYS)) % KEYS;
        for k in [from, to] {
            let r = self.read(c, format!("SELECT k, v, m FROM acc WHERE k = {k} FOR UPDATE")).await?;
            t.changed.push((k, r.rows[0].1));
            t.reads.push(Read { what: "a read with a lock", ..r });
        }
        let much = self.rng.gen_range(1..20);
        for (k, by) in [(from, -much), (to, much)] {
            self.soon("UPDATE", c.query_drop(format!("UPDATE acc SET v = {}, m = m + {by} WHERE k = {k}", t.id))).await?;
        }
        self.soon("INSERT", c.query_drop(format!("INSERT INTO done VALUES ({})", t.id))).await?;
        if self.rng.gen_bool(0.2) {
            sleep(MS * self.rng.gen_range(0..500)).await;
        }
        if self.rng.gen_bool(0.1) {
            return self.soon("ROLLBACK", c.query_drop("ROLLBACK")).await;
        }
        t.asked = Some(Instant::now());
        self.soon("COMMIT", c.query_drop("COMMIT")).await
    }

    async fn step(&mut self, c: &mut Conn) -> Result<(), Error> {
        match self.rng.gen_range(if self.only_reads { 55 } else { 0 }..100) {
            0..45 => {
                let mut t = Txn { id: self.db.ids.fetch_add(1, SeqCst), changed: Vec::new(), asked: None, end: End::Failed, reads: Vec::new() };
                let r = self.transfer(c, &mut t).await;
                self.over(t, r)
            }
            45..55 => {
                // One statement, a transaction by itself.
                let t = Txn { id: self.db.ids.fetch_add(1, SeqCst), changed: Vec::new(), asked: Some(Instant::now()), end: End::Failed, reads: Vec::new() };
                let r = self.soon("INSERT", c.query_drop(format!("INSERT INTO done VALUES ({})", t.id))).await;
                self.over(t, r)
            }
            55..76 => {
                let r = self.read(c, "SELECT k, v, m FROM acc".into()).await?;
                self.db.reads.lock().unwrap().push(r);
                Ok(())
            }
            76..92 => {
                self.soon("BEGIN", c.query_drop("BEGIN")).await?;
                // With a lock (of a row there isn't) it stays where it is, while others go where the
                // database goes. Its snapshot is of its first plain read, whatever happened since.
                let locks = self.rng.gen_bool(0.7);
                if locks {
                    self.soon("a lock", c.query_drop("SELECT k FROM acc WHERE k = 99 FOR UPDATE")).await?;
                    sleep(MS * self.rng.gen_range(0..2500)).await;
                }
                let mut first = self.read(c, "SELECT k, v, m FROM acc".into()).await?;
                first.what = if locks { "a plain read of a transaction with a lock" } else { "a plain read of a transaction" };
                sleep(MS * self.rng.gen_range(0..200)).await;
                let again: Vec<(u32, u64, i64)> = self.soon("a read", c.query("SELECT k, v, m FROM acc")).await?;
                assert_eq!(first.rows, again, "a transaction's snapshot changed");
                if !locks {
                    self.db.reads.lock().unwrap().push(first);
                    return self.soon("COMMIT", c.query_drop("COMMIT")).await;
                }
                // The lock may come from a commit that isn't stored yet, and the read has that too: told once this is answered.
                let r = self.soon("COMMIT", c.query_drop("COMMIT")).await;
                first.told = r.is_ok().then(Instant::now);
                self.db.reads.lock().unwrap().push(first);
                r
            }
            // Long enough to fall asleep.
            _ => {
                sleep(MS * self.rng.gen_range(200..1200)).await;
                Ok(())
            }
        }
    }

    fn over(&self, mut t: Txn, r: Result<(), Error>) -> Result<(), Error> {
        t.end = match (&r, t.asked) {
            (_, None) => End::Failed,
            (Ok(()), Some(_)) => End::Stored(Instant::now()),
            // It says itself that it may or may not be stored.
            (Err(e), Some(_)) if code(e).is_none_or(|c| c == 1053) => End::Unknown,
            (Err(_), Some(_)) => End::Failed,
        };
        let told = r.as_ref().err().is_none_or(|e| code(e).is_some_and(|c| c != 1053)).then(Instant::now);
        t.reads.iter_mut().for_each(|r| r.told = told);
        self.db.reads.lock().unwrap().append(&mut t.reads);
        self.db.txns.lock().unwrap().push(t);
        r
    }

    async fn run(mut self, over: Arc<AtomicBool>) {
        let mut c = self.connect().await;
        while !over.load(SeqCst) {
            let done = self.step(&mut c).await;
            if self.brief && !over.load(SeqCst) {
                c = self.connect().await;
                continue;
            }
            let Err(e) = done else { continue };
            // An error of the statement leaves the connection; the transaction is given up.
            let stays = code(&e).is_some_and(|c| c != 1053) && self.soon("ROLLBACK", c.query_drop("ROLLBACK")).await.is_ok();
            if !stays {
                c = self.connect().await;
            }
        }
    }
}

/// What is wrong, given what is stored in the end.
fn check(txns: &[Txn], reads: &[Read], done: &BTreeSet<u64>, last: &[(u32, u64, i64)]) -> Vec<String> {
    let mut wrong = Vec::new();
    for t in txns {
        match (t.end, done.contains(&t.id)) {
            (End::Stored(_), false) => wrong.push(format!("commit {} was acknowledged, and is lost", t.id)),
            (End::Failed, true) => wrong.push(format!("transaction {} was told to have failed, and is stored", t.id)),
            _ => {}
        }
    }
    let stored: Vec<&Txn> = txns.iter().filter(|t| done.contains(&t.id)).collect();
    // The changes of each row, in order: (row, change) → its place.
    let mut place: HashMap<(u32, u64), usize> = HashMap::new();
    for k in 0..KEYS {
        let mut next: BTreeMap<u64, u64> = BTreeMap::new();
        for t in &stored {
            for (_, before) in t.changed.iter().filter(|c| c.0 == k) {
                if let Some(other) = next.insert(*before, t.id) {
                    wrong.push(format!("row {k}: {other} and {} both changed what {before} left", t.id));
                }
            }
        }
        let (mut at, mut n) = (0, 0);
        place.insert((k, 0), 0);
        while let Some(t) = next.get(&at).filter(|_| n < next.len()) {
            n += 1;
            place.insert((k, *t), n);
            at = *t;
        }
        if n != next.len() || last.iter().find(|r| r.0 == k).map(|r| r.1) != Some(at) {
            wrong.push(format!("row {k}: {n} of {} changes follow each other, to {at}; stored is {:?}", next.len(), last.iter().find(|r| r.0 == k)));
        }
    }
    let asked: HashMap<u64, Instant> = stored.iter().filter_map(|t| Some((t.id, t.asked?))).collect();
    // For each row: when a change of it was acknowledged, or told of, and its place.
    let mut told: Vec<Vec<(Instant, usize, &str)>> = vec![Vec::new(); KEYS as usize];
    for t in &stored {
        if let End::Stored(at) = t.end {
            t.changed.iter().filter_map(|(k, _)| Some((*k, *place.get(&(*k, t.id))?))).for_each(|(k, n)| told[k as usize].push((at, n, "its commit")));
        }
    }
    for r in reads {
        let Some(at) = r.told else { continue };
        r.rows.iter().filter_map(|(k, v, _)| Some((*k, *place.get(&(*k, *v))?))).for_each(|(k, n)| told[k as usize].push((at, n, r.what)));
    }
    for t in &mut told {
        t.sort_unstable();
        // (With who was the first to be told of it.)
        let mut most = (0, "");
        t.iter_mut().for_each(|x| {
            if x.1 > most.0 {
                most = (x.1, x.2);
            }
            (x.1, x.2) = most;
        });
    }
    for r in reads {
        let mut at: HashMap<u32, usize> = HashMap::new();
        for (k, v, _) in &r.rows {
            let Some(n) = place.get(&(*k, *v)) else {
                if r.told.is_some() {
                    wrong.push(format!("somebody was told of {v}'s change of row {k}, which isn't stored"));
                }
                continue;
            };
            at.insert(*k, *n);
            let before = told[*k as usize].partition_point(|t| t.0 < r.began);
            if before > 0 && told[*k as usize][before - 1].1 > *n {
                let later = told[*k as usize][before - 1];
                let since = told[*k as usize].iter().find(|t| t.1 > *n).map(|t| r.began.duration_since(t.0));
                wrong.push(format!("row {k}: {v}'s change was read by {} when a later one had been told of for {since:?}, last by {}", r.what, later.2));
            }
            if asked.get(v).is_some_and(|a| *a > r.ended) {
                wrong.push(format!("row {k}: {v}'s change was read before it was committed"));
            }
        }
        if r.rows.len() < KEYS as usize {
            continue;
        }
        if r.rows.iter().map(|x| x.2).sum::<i64>() != EACH * i64::from(KEYS) {
            wrong.push(format!("money was made or lost: {:?}", r.rows));
        }
        let half = |t: &&&Txn| {
            let mut seen = t.changed.iter().filter_map(|(k, _)| Some(place.get(&(*k, t.id))? <= at.get(k)?));
            let first = seen.next();
            seen.any(|s| Some(s) != first)
        };
        if let Some(t) = stored.iter().find(half) {
            wrong.push(format!("half of transaction {} was read", t.id));
        }
    }
    wrong
}

/// `first`: what happens to nodes, in any order, before it goes on with any of these.
/// `readers`: those that stay connected only read, and a node that freezes does so as a whole, as when its machine is
/// suspended: what ends its leases stands still too.
async fn storm(seed: u64, length: Duration, first: &[usize], readers: bool, patient: bool) -> Vec<String> {
    let flaky = if seed.is_multiple_of(2) { 0.0 } else { 0.003 };
    let world = if patient { World::patient } else { World::new };
    let w = world(&format!("mysql_nodes_{seed}"), seed, Faults { latency: MS * 12, jitter: MS * 9, slow: 0.02, refused: flaky, unanswered: flaky, ..Default::default() });
    let mut rng = StdRng::seed_from_u64(seed);
    let mut all = Vec::new();
    for n in 0..3 {
        all.push(w.start(&format!("node-{n}")).await);
    }
    let ports = Arc::new(Mutex::new(all.iter().map(|m| m.node.port).collect::<Vec<_>>()));
    let mut dbs = Vec::new();
    for (n, m) in all.iter().enumerate() {
        let (id, url) = m.create(&format!("d{n}")).await;
        let db = Arc::new(Database { id, url, ids: AtomicU64::new(1), txns: Mutex::default(), reads: Mutex::default(), slow: Mutex::default() });
        let rows: Vec<String> = (0..KEYS).map(|k| format!("({k}, 0, {EACH})")).collect();
        let rows = format!("REPLACE INTO acc VALUES {}", rows.join(", "));
        set_up(m, &db.url, &["CREATE TABLE IF NOT EXISTS acc (k INT PRIMARY KEY, v BIGINT NOT NULL, m BIGINT NOT NULL)", "CREATE TABLE IF NOT EXISTS done (id BIGINT PRIMARY KEY)", &rows]).await;
        dbs.push(db);
    }
    let over = Arc::new(AtomicBool::new(false));
    let clients: Vec<_> = dbs.iter().flat_map(|db| (0..8).map(move |n| (db.clone(), n))).enumerate().map(|(i, (db, n))| tokio::spawn(Client { brief: n < 3, only_reads: readers && n >= 3, db, ports: ports.clone(), rng: StdRng::seed_from_u64(seed * 1000 + i as u64) }.run(over.clone()))).collect();

    let (began, mut names, mut did) = (Instant::now(), 3, BTreeMap::<&str, u32>::new());
    let mut happened = Vec::new();
    let (kinds, mut first) = (first, first.to_vec());
    // On a machine that stands still, until enough was stored for this to mean something.
    let enough = || dbs.iter().all(|db| db.txns.lock().unwrap().iter().filter(|t| matches!(t.end, End::Stored(_))).count() >= ENOUGH);
    while began.elapsed() < length || !first.is_empty() || (!enough() && began.elapsed() < length + MS * 60_000) {
        sleep(MS * rng.gen_range(300..1200)).await;
        let what = if first.is_empty() { kinds[rng.gen_range(0..kinds.len())] } else { first.remove(rng.gen_range(0..first.len())) };
        let at = rng.gen_range(0..all.len());
        let what = match what {
            0 | 1 => {
                // New clients go elsewhere from now on, or, if it died, find out.
                let m = all.remove(at);
                let gone = |ports: &Mutex<Vec<u16>>, port| ports.lock().unwrap().retain(|p| *p != port);
                let port = m.node.port;
                if what == 0 {
                    // With commits on their way: nobody may have been told of one that never arrives.
                    m.bucket.hold(Some("dblog/"));
                    sleep(MS * rng.gen_range(50..400)).await;
                    m.die();
                    gone(&ports, port);
                } else {
                    gone(&ports, port);
                    m.leave().await;
                }
                all.push(w.start(&format!("node-{names}")).await);
                names += 1;
                ports.lock().unwrap().push(all[2].node.port);
                if what == 0 { "died" } else { "left" }
            }
            2 => {
                // A node with something to lose, for longer than its lease lasts.
                let at = all.iter().position(|m| dbs.iter().any(|d| m.has(&d.id))).unwrap_or(at);
                let stops = |on| if readers { suspend(&all[at].cluster, on) } else { all[at].cluster.fault_freeze(on) };
                stops(true);
                sleep(MS * rng.gen_range(1500..5000)).await;
                stops(false);
                "froze"
            }
            3 => {
                all[at].cluster.fault_db(true);
                sleep(MS * rng.gen_range(500..3000)).await;
                all[at].cluster.fault_db(false);
                "lost touch"
            }
            _ => {
                let key = lease(&dbs[rng.gen_range(0..dbs.len())].id);
                if !all.iter().any(|m| m.cluster.handoff(&key)) {
                    continue;
                }
                "handed over"
            }
        };
        *did.entry(what).or_default() += 1;
        happened.push((Instant::now(), what));
    }
    over.store(true, SeqCst);
    for c in clients {
        c.await.unwrap();
    }
    // What counts is what storage has: asked of a node that had no part in it.
    for m in all {
        m.leave().await;
    }
    w.bucket.faults.lock().refused = 0.0;
    w.bucket.faults.lock().unanswered = 0.0;
    let judge = w.start("judge").await;
    *ports.lock().unwrap() = vec![judge.node.port];
    let (mut wrong, mut few) = (Vec::new(), false);
    for db in &dbs {
        let mut c = Client { brief: false, only_reads: true, db: db.clone(), ports: ports.clone(), rng: StdRng::seed_from_u64(0) }.connect().await;
        let last: Vec<(u32, u64, i64)> = c.query("SELECT k, v, m FROM acc").await.unwrap();
        let done: BTreeSet<u64> = c.query::<u64, _>("SELECT id FROM done").await.unwrap().into_iter().collect();
        let (txns, reads) = (db.txns.lock().unwrap(), db.reads.lock().unwrap());
        let count = |f: fn(&End) -> bool| txns.iter().filter(|t| f(&t.end)).count();
        let (stored, unknown) = (count(|e| matches!(e, End::Stored(_))), count(|e| *e == End::Unknown));
        eprintln!("seed {seed}, {}: {stored} commits acknowledged, {unknown} unknown ({} stored), {} failed, {} reads", db.id, txns.iter().filter(|t| t.end == End::Unknown && done.contains(&t.id)).count(), txns.len() - stored - unknown, reads.len());
        for (at, long, what) in db.slow.lock().unwrap().iter() {
            eprintln!("  at {:.1} s, {:.1} s: {what}", at.duration_since(began).as_secs_f64(), long.as_secs_f64());
        }
        few |= stored < ENOUGH;
        wrong.extend(check(&txns, &reads, &done, &last).into_iter().map(|e| format!("{}: {e}", db.id)));
    }
    eprintln!("seed {seed}: nodes {did:?}; {} things wrong", wrong.len());
    for (at, what) in happened {
        eprintln!("  by {:.1} s a node {what}", at.duration_since(began).as_secs_f64());
    }
    judge.leave().await;
    assert!(!few, "too little happened");
    wrong
}

/// `ROLL_NODES_SEEDS=from-to` runs others, `ROLL_NODES_SECONDS` longer. (Real time and real sockets: a
/// seed says what happens, not exactly when.)
async fn storms(from: u64, to: u64, first: &'static [usize], readers: bool, patient: bool) {
    let _ = tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_test_writer().try_init();
    let (from, to) = std::env::var("ROLL_NODES_SEEDS").ok().and_then(|s| s.split_once('-').map(|(a, b)| (a.parse().unwrap(), b.parse().unwrap()))).unwrap_or((from, to));
    let seconds = std::env::var("ROLL_NODES_SECONDS").map_or(12, |s| s.parse().unwrap());
    let seeds: Vec<_> = (from..to).map(|s| tokio::spawn(storm(s, Duration::from_secs(seconds), first, readers, patient))).collect();
    let mut wrong = Vec::new();
    for s in seeds {
        wrong.extend(s.await.unwrap());
    }
    let shown: Vec<_> = wrong.iter().take(12).collect();
    assert!(wrong.is_empty(), "{} things: {shown:#?}", wrong.len());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nobody_is_told_what_isnt_so_whatever_happens_to_nodes() {
    storms(0, 2, &[0, 1, 2, 2, 3, 4], false, false).await
}

/// Databases that are handed over again and again while transactions are open, and whose other clients go on until then.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nobody_is_told_what_isnt_so_by_databases_that_move() {
    storms(20, 22, &[4, 4, 4], false, true).await
}

/// Nodes that lose what they serve, again and again, and don't notice for a while. Whoever stays connected to them only
/// reads: nothing but the lease tells them that another node has newer commits.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nobody_is_told_what_isnt_so_by_a_node_that_freezes() {
    storms(10, 11, &[2, 2, 2], true, false).await
}

// -- the query route: "try again" is only said of what isn't stored

/// `POST …/query`, sent on the owner, whose uploads hang: what it was told, and whether the row is there
/// in the end. `moves`: its database is handed over meanwhile.
async fn query_that_hangs(name: &str, moves: bool) -> (axum::http::StatusCode, serde_json::Value, bool) {
    let (_w, all, id, url) = pair(name).await;
    let at = owner(&all, &id).await;
    all[at].bucket.hold(Some("dblog/"));
    let (node, path) = (all[at].node.clone(), format!("/v1/mysql/databases/{id}/query"));
    let asks = all[at].runtime.as_ref().unwrap().spawn(async move { node.call("POST", &path, serde_json::json!({ "sql": "INSERT INTO t VALUES (1)" })).await });
    sleep(MS * 500).await;
    if moves {
        assert!(all[at].cluster.handoff(&lease(&id)));
    }
    // (By itself it gives up after 40 s. Once the lease has gone it only has 10 s left, for a commit on its way.)
    let (status, said) = timeout(MS * if moves { 25_000 } else { 45_000 }, asks).await.expect("an answer").unwrap();
    all[at].bucket.hold(None);
    sleep(MS * 1000).await;
    let there = async {
        loop {
            if let Ok(mut c) = all[1 - at].node.connect(&url).await
                && let Ok(r) = c.query::<i64, _>("SELECT a FROM t").await
            {
                return r == [1];
            }
            sleep(MS * 50).await;
        }
    };
    (status, said, timeout(MS * 15_000, there).await.unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_query_whose_database_moves_isnt_told_to_try_again() {
    let (status, said, stored) = query_that_hangs("mysql_query_moves", true).await;
    assert!(!stored || status.is_success() || said["code"] == "uncertain", "the row is stored, and the answer was {status} {said}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_query_that_takes_too_long_isnt_told_that_it_was_interrupted() {
    let (status, said, stored) = query_that_hangs("mysql_query_long", false).await;
    assert!(!stored || status.is_success() || said["code"] == "uncertain", "the row is stored, and the answer was {status} {said}");
}

// -- connections that only pass through a node

/// A node that leaves, and through which a client of another node's database is connected.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_node_that_leaves_lets_what_goes_through_it_end() {
    let (_w, mut all, id, url) = pair("mysql_leaves_between").await;
    let at = owner(&all, &id).await;
    let mut c = all[1 - at].node.connect(&url).await.unwrap();
    c.query_drop("DO 1").await.unwrap();
    let runs = tokio::spawn(async move { c.query_first::<i64, _>("SELECT SLEEP(1.5)").await });
    sleep(MS * 300).await;
    all.remove(1 - at).leave().await;
    let r = timeout(MS * 5000, runs).await.unwrap().unwrap();
    assert!(r.is_ok(), "a statement that had 3 s of grace was cut: {r:?}");
}

/// The owner's process stands still (its machine is paused, or its network gone): no connection to it
/// breaks. Another node has the database soon; who came through that one, and asked something?
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_of_a_node_that_stands_still_is_told() {
    let (_w, all, id, url) = pair("mysql_stands_still").await;
    let at = owner(&all, &id).await;
    let other = &all[1 - at];
    let mut through = other.node.connect(&url).await.unwrap();
    through.query_drop("DO 1").await.unwrap();
    all[at].cluster.fault_freeze(true);
    all[at].bucket.die();
    let r = all[at].runtime.as_ref().unwrap();
    for _ in 0..2 {
        r.spawn(async { std::thread::sleep(MS * 25_000) });
    }
    let began = Instant::now();
    let asks = tokio::spawn(async move { (through.query_drop("DO 1").await.is_ok(), Instant::now()) });
    let (mut tries, mut new) = (0, None);
    while new.is_none() && began.elapsed() < MS * 20_000 {
        tries += 1;
        if let Ok(Ok(mut c)) = timeout(MS * 15_000, other.node.connect(&url)).await
            && c.query_drop("DO 1").await.is_ok()
        {
            new = Some(began.elapsed());
        }
    }
    let r = timeout((began + MS * 20_000).saturating_duration_since(Instant::now()), asks).await;
    let old = r.map(|r| r.unwrap()).map(|(ok, at)| (ok, at.duration_since(began)));
    eprintln!("STILL: a new client is served after {new:?} ({tries} tries); the one that was connected: {old:?}");
    assert!(old.is_ok(), "20 s later the client that was connected still waits; new ones are served since {new:?}");
}

/// The node a client came by stands still, and the client connects again by another one: the row it had locked is
/// free soon. (No connection breaks, so nothing but the list of members tells the owner.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn who_came_by_a_node_that_stands_still_leaves_no_locks() {
    for n in 0..5 {
        let (_w, all, id, url) = pair(&format!("mysql_stale_locks_{n}")).await;
        let at = owner(&all, &id).await;
        let (owner, entry) = (&all[at], &all[1 - at]);
        let (stay, known) = (owner.cluster.tenure(&lease(&id)), owner.cluster.nodes().len());
        let r = locks_of_a_node_that_stands_still(owner, entry, &url).await;
        if stay.is_some() && owner.cluster.tenure(&lease(&id)) == stay {
            return r.unwrap();
        }
        // The machine stood still, and the owner lost the database itself: that says nothing about the other node.
        let s = owner.cluster.stats();
        eprintln!("STALE: try {n}: the owner's own lease is gone (it knew of {known} nodes; since it began {} ran out and {} were handed over), and {r:?}", s.fenced, s.handoffs);
    }
    panic!("the owner never keeps its database for as long as this takes");
}

async fn locks_of_a_node_that_stands_still(owner: &Machine, entry: &Machine, url: &str) -> Result<(), String> {
    let said = |e: Error| e.to_string();
    let (mut old, mut asleep) = (entry.node.connect(url).await.map_err(said)?, entry.node.connect(url).await.map_err(said)?);
    old.query_drop("BEGIN").await.map_err(said)?;
    old.query_drop("INSERT INTO t VALUES (1)").await.map_err(said)?;
    asleep.query_drop("DO 1").await.map_err(said)?;
    // One that came straight to the owner stays.
    let mut stays = owner.node.connect(url).await.map_err(said)?;
    stays.query_drop("SET @x = 7").await.map_err(said)?;
    let listed = "SELECT COUNT(*) FROM performance_schema.processlist";
    let before = stays.query_first::<i64, _>(listed).await.map_err(said)?;
    entry.cluster.fault_freeze(true);
    let r = entry.runtime.as_ref().unwrap();
    for _ in 0..2 {
        r.spawn(async { std::thread::sleep(MS * 20_000) });
    }
    let mut new = owner.node.connect(url).await.map_err(said)?;
    let began = Instant::now();
    new.query_drop("INSERT INTO t VALUES (1)").await.map_err(|e| format!("its own lock from before is in its way: {e}"))?;
    let took = began.elapsed();
    eprintln!("STALE: the row was free after {took:?}");
    let there: Vec<i64> = new.query("SELECT a FROM t ORDER BY a").await.map_err(said)?;
    // Nor do those that held nothing take up places.
    let after = stays.query_first::<(i64, i64), _>(format!("SELECT @x, ({listed})")).await.map_err(said)?;
    match (before, took < MS * 12_000, &there[..], after) {
        (Some(3), true, [1], Some((7, 2))) => Ok(()),
        all => Err(format!("connections before, whether it was soon, rows, @x and connections after: {all:?}")),
    }
}

/// A client that takes long over the rows it has, and said so (`net_write_timeout`; Connector/J sets 600
/// for every result it streams). Two minutes and more.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore]
async fn a_slow_reader_has_as_long_as_it_asked_for() {
    let (_w, all, id, url) = pair("mysql_slow_reader").await;
    let at = owner(&all, &id).await;
    let mut c = all[at].node.connect(&url).await.unwrap();
    c.query_drop("SET net_write_timeout = 600, cte_max_recursion_depth = 100000").await.unwrap();
    let mut rows = c.query_iter("WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 60000) SELECT i, REPEAT('x', 1000) FROM n").await.unwrap();
    assert!(rows.next().await.unwrap().is_some());
    sleep(MS * 135_000).await;
    let mut n = 1;
    let end = loop {
        match rows.next().await {
            Ok(Some(_)) => n += 1,
            Ok(None) => break Ok(()),
            Err(e) => break Err(e),
        }
    };
    assert!(end.is_ok() && n == 60_000, "after {n} of 60,000 rows: {end:?}");
}

// -- rv-wire: the end of a node's time

/// 40 clients at a node that goes and has `most` for it, each pausing `pause` ms between two commands: how many had no answer to their
/// last, and of how many of those it was stored.
async fn lost_at_the_end(name: &str, pause: std::ops::Range<u32>, most: Duration) -> (usize, usize) {
    let (_w, all, id, url) = patient_pair(name).await;
    let at = owner(&all, &id).await;
    let mut clients = Vec::new();
    for n in 0..40 {
        clients.push((n, all[at].node.connect(&url).await.unwrap()));
    }
    let asks = clients.into_iter().map(|(n, mut c)| {
        let pause = pause.clone();
        async move {
            let (mut rng, mut stored) = (StdRng::seed_from_u64(n as u64), Vec::new());
            for row in n * 10_000.. {
                let asked = Instant::now();
                if let Err(e) = c.query_drop(format!("INSERT INTO t VALUES ({row})")).await {
                    // (One that had ended before says so within 18 ms, on a busy machine.)
                    let lost = asked.elapsed() > MS * 40 && !e.to_string().contains("1053");
                    return (stored, lost.then_some(row));
                }
                stored.push(row);
                if pause.end > 0 {
                    sleep(MS * rng.gen_range(pause.clone())).await;
                }
            }
            unreachable!()
        }
    });
    let (node, cluster) = (all[at].node.clone(), all[at].cluster.clone());
    let goes = all[at].run(async move {
        sleep(MS * 500).await;
        cluster.drain(MS * 5000).await;
        let began = Instant::now();
        node.front.shutdown_within(most).await;
        began.elapsed()
    });
    let (of, took) = tokio::join!(futures::future::join_all(asks), goes);
    let there: BTreeSet<i64> = rows(&mut all[1 - at].node.connect(&url).await.unwrap()).await.into_iter().collect();
    assert!(of.iter().flat_map(|o| &o.0).all(|row| there.contains(row)), "an acknowledged row is lost");
    let lost: Vec<_> = of.iter().filter_map(|o| o.1).collect();
    let r = (lost.len(), lost.iter().filter(|row| there.contains(row)).count());
    println!("SOON {name}: {} of 40 had no answer, {} of those are stored; the node took {took:.1?}", r.0, r.1);
    r
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn soon_with_all_of_the_grace() {
    assert!(lost_at_the_end("mysql_soon_all", 50..150, GRACE).await.0 <= 4);
}

/// Less time than the grace: as from rolld, whose drain took most of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn soon_with_half_of_the_grace() {
    assert!(lost_at_the_end("mysql_soon_half", 50..150, GRACE / 2).await.0 <= 4);
}

/// An import: the next command follows each answer at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn soon_without_a_pause() {
    assert!(lost_at_the_end("mysql_soon_import", 0..0, GRACE).await.0 <= 4);
}

/// A node without clients stops, and somebody who logs in just then is told so, or is logged in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn soon_who_logs_in_as_the_only_one() {
    let (_w, all, id, url) = patient_pair("mysql_soon_login").await;
    let at = owner(&all, &id).await;
    let (node, cluster) = (all[at].node.clone(), all[at].cluster.clone());
    all[at].run(async move {
        cluster.drain(MS * 5000).await;
        node.front.shutdown().await
    })
    .await;
    let mut told = BTreeMap::new();
    for _ in 0..20 {
        let r = async { all[at].node.connect(&url).await?.query_drop("DO 1").await };
        *told.entry(r.await.map_or_else(|e| e.to_string(), |()| "answered".into())).or_insert(0) += 1;
    }
    println!("SOON logins at a node that has stopped, and had no clients: {told:?}");
}
