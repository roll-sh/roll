//! Three nodes of a cluster whose object storage is away for a while, with clients that go on asking, and new ones that log in.
//! The catalog and the leases are there meanwhile: they are another system.

mod common;

use common::{Node, Shared};
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Error};
use roll_cluster::{Cluster, ClusterConfig, Memory, MemoryStore};
use roll_edge::splice::{Handlers, Signer, router};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::time::{Duration, Instant};

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

const SECRET: &str = "mysql outage test secret";

async fn join(shared: &Shared, store: &MemoryStore, name: &'static str) -> (Arc<Node>, Arc<Cluster>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let backend = Box::new(Memory::new(store.clone()));
    let (node_ttl, lease_ttl) = (Duration::from_secs(4), Duration::from_secs(6));
    let cfg = ClusterConfig { rebalance_every: Duration::from_secs(3600), node_ttl, lease_ttl, ..ClusterConfig::for_tests(name, url, SECRET.as_bytes().to_vec()) };
    let cluster = tokio::task::spawn_blocking(move || Cluster::join(backend, cfg)).await.unwrap().unwrap();
    let node = shared.node(name, Some(cluster.clone())).await;
    let handlers = Handlers::default();
    handlers.register_staying(mysql_control::cluster::PRODUCT, node.front.handler());
    let internal = mysql_control::api::router(node.mysql.clone())
        .layer(axum::middleware::from_fn_with_state(cluster.clone(), roll_cluster::accept_forwarded))
        .merge(router(Signer::new(SECRET).unwrap(), handlers))
        .merge(mysql_control::api::internal_router(node.mysql.clone()));
    tokio::spawn(async move { axum::serve(listener, internal).await });
    (Arc::new(node), cluster)
}

/// What a client was told of its writes: done, not done, or nothing certain.
#[derive(Default, Debug)]
struct Told {
    done: BTreeSet<i64>,
    not: BTreeSet<i64>,
    maybe: BTreeSet<i64>,
    /// Answers by what was asked in which phase, and the longest that one took.
    answers: BTreeMap<String, (u64, Duration)>,
}

/// An error that says that nothing was done, and any other's name.
fn heard<T>(r: &Result<T, Error>) -> (bool, String) {
    match r {
        Ok(_) => (false, "ok".into()),
        Err(Error::Server(e)) => (e.message.contains("couldn't be opened just now"), format!("{} {}", e.code, e.message.chars().take(44).collect::<String>())),
        Err(e) => (false, e.to_string().chars().take(50).collect()),
    }
}

impl Told {
    fn hears(&mut self, what: &str, said: &str, took: Duration) {
        let a = self.answers.entry(format!("{what}: {said}")).or_default();
        *a = (a.0 + 1, a.1.max(took));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_nodes_while_storage_is_away() {
    let _ = tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_test_writer().try_init();
    // (`OUTAGE=60 cargo test … -- --nocapture` for a longer one, and what it found.)
    let away = Duration::from_secs(std::env::var("OUTAGE").ok().and_then(|v| v.parse().ok()).unwrap_or(6));
    let (mut shared, store) = (Shared::new("mysql_outage"), MemoryStore::new());
    shared.log.answer = Duration::from_secs(3);
    let mut nodes = Vec::new();
    for name in ["node-a", "node-b", "node-c"] {
        nodes.push(join(&shared, &store, name).await);
    }
    let mut databases = Vec::new();
    for i in 0..9 {
        let (id, url) = nodes[0].0.create(&format!("d{i}")).await;
        nodes[0].0.console(&id, "CREATE TABLE t (a INT PRIMARY KEY)").await;
        databases.push((id, url));
    }
    // The first six are used all the time, the others sleep by the time storage goes. Every client keeps its connection as long as
    // it lasts, but for two that log in each time.
    let (phase, over, wakes) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let quiet = Arc::new(AtomicBool::new(false));
    // A bit for each client whose write was answered.
    let wrote = Arc::new(AtomicU64::new(0));
    let mut clients = Vec::new();
    for (i, (_, url)) in databases.iter().enumerate() {
        let (nodes, url) = (nodes.iter().map(|n| n.0.clone()).collect::<Vec<_>>(), url.clone());
        let (phase, over, wakes, quiet, wrote) = (phase.clone(), over.clone(), wakes.clone(), quiet.clone(), wrote.clone());
        clients.push(tokio::spawn(async move {
            let (mut told, mut n, mut logins, mut kept) = (Told::default(), 0, i, None::<Conn>);
            while !over.load(SeqCst) {
                if i >= 6 && !wakes.load(SeqCst) || quiet.load(SeqCst) {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    continue;
                }
                n += 1;
                let p = || ["before", "away", "back"][phase.load(SeqCst) as usize];
                let kind = if i < 6 { "busy" } else { "asleep" };
                let mut c = match kept.take() {
                    Some(c) => c,
                    None => {
                        logins += 1;
                        let (at, p) = (Instant::now(), p());
                        let r = nodes[logins % 3].connect(&url).await;
                        told.hears(&format!("{p} {kind} login"), &heard(&r).1, at.elapsed());
                        match r {
                            Ok(c) => c,
                            Err(_) => {
                                tokio::time::sleep(Duration::from_millis(50)).await;
                                continue;
                            }
                        }
                    }
                };
                let (at, now) = (Instant::now(), p());
                let r: Result<Option<i64>, Error> = c.query_first("SELECT COUNT(*) FROM t").await;
                told.hears(&format!("{now} {kind} read"), &heard(&r).1, at.elapsed());
                let mut gone = matches!(&r, Err(e) if !matches!(e, Error::Server(_)));
                if i % 3 != 2 && !gone {
                    let (at, now) = (Instant::now(), p());
                    let r = c.query_drop(format!("INSERT INTO t VALUES ({n})")).await;
                    let (not, said) = heard(&r);
                    told.hears(&format!("{now} {kind} write"), &said, at.elapsed());
                    match (&r, not) {
                        (Ok(_), _) => {
                            wrote.fetch_or(1 << i, SeqCst);
                            told.done.insert(n)
                        }
                        (_, true) => told.not.insert(n),
                        _ => told.maybe.insert(n),
                    };
                    gone |= matches!(&r, Err(e) if !matches!(e, Error::Server(_)));
                }
                if !gone && i % 3 != 1 {
                    kept = Some(c);
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            told
        }));
    }
    // Until each of those that write has written, and the others sleep.
    let at = Instant::now();
    while wrote.load(SeqCst) != 0b01_1011 || nodes.iter().any(|n| databases[6..].iter().any(|d| n.0.engine.node.is_loaded(&d.0))) {
        assert!(at.elapsed() < Duration::from_secs(60), "who has written: {:b}", wrote.load(SeqCst));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // (Of each node, by the databases' numbers.)
    let open = |what: &str| eprintln!("{what}: open {:?}", nodes.iter().map(|n| databases.iter().enumerate().filter(|(_, d)| n.0.engine.node.is_loaded(&d.0)).map(|(i, _)| i).collect::<Vec<_>>()).collect::<Vec<_>>());
    let mut last = shared.storage.so_far();
    let mut asked = |what: &str| {
        let now = shared.storage.so_far();
        let since: [u64; 3] = std::array::from_fn(|i| now[i] - last[i]);
        eprintln!("{what}: reads, writes, others {since:?}");
        last = now;
        since
    };
    open("before");
    asked("3 s before");
    shared.storage.away_with_a_commit().await;
    phase.store(1, SeqCst);
    wakes.store(true, SeqCst);
    tokio::time::sleep(away / 3).await;
    asked("the first third");
    open("after it");
    // Nobody asks for anything for a while: after those that wait have their answers.
    quiet.store(true, SeqCst);
    tokio::time::sleep(shared.log.answer + Duration::from_secs(1)).await;
    asked("until everybody is answered");
    tokio::time::sleep(Duration::from_secs(5)).await;
    // Each node's log tries what it has every 5 s at most, and that is all.
    let [reads, writes, others] = asked("5 s without anybody");
    assert!(reads + others == 0 && writes <= 3 * 4, "{reads} reads, {writes} writes and {others} others without anybody who asked");
    quiet.store(false, SeqCst);
    // A node leaves in the middle of it.
    let at = Instant::now();
    let left = tokio::time::timeout(away, nodes[0].1.drain(Duration::from_secs(10))).await;
    eprintln!("node-a left: {} after {:?}", left.is_ok(), at.elapsed());
    open("after that");
    tokio::time::sleep((away * 2 / 3).saturating_sub(at.elapsed())).await;
    asked("the rest of it");
    open("at its end");
    shared.storage.away(false);
    phase.store(2, SeqCst);
    let at = Instant::now();
    let mut well = BTreeMap::new();
    while well.len() < databases.len() && at.elapsed() < Duration::from_secs(60) {
        for (i, (_, url)) in databases.iter().enumerate() {
            if !well.contains_key(&i)
                && let Ok(mut c) = nodes[2].0.connect(url).await
                && c.query_drop(format!("INSERT INTO t VALUES (-{})", 1 + at.elapsed().as_millis())).await.is_ok()
            {
                well.insert(i, at.elapsed());
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    eprintln!("written again after {well:?}");
    // (By itself, and however long it was away: the log's next try is 5 s off at most.)
    assert!(well.len() == databases.len() && well.values().all(|t| *t < Duration::from_secs(20)), "{well:?}");
    tokio::time::sleep(Duration::from_secs(1)).await;
    over.store(true, SeqCst);
    let (mut all, mut there) = (BTreeMap::<String, (u64, Duration)>::new(), 0);
    for (client, (_, url)) in clients.into_iter().zip(&databases) {
        let told = client.await.unwrap();
        let mut c = nodes[2].0.connect(url).await.unwrap();
        let all_rows = c.query::<i64, _>("SELECT a FROM t").await.unwrap();
        let rows: BTreeSet<i64> = all_rows.iter().copied().collect();
        assert_eq!(all_rows.len(), rows.len(), "a row is there twice");
        let unsure = told.maybe.intersection(&rows).count();
        there += unsure;
        eprintln!("done {}, not {}, maybe {} of which {unsure} are there", told.done.len(), told.not.len(), told.maybe.len());
        assert!(told.done.is_subset(&rows), "lost: {:?}", told.done.difference(&rows));
        assert!(told.not.is_disjoint(&rows), "there, though it was to be tried again: {:?}", told.not.intersection(&rows));
        for (k, v) in told.answers {
            let a = all.entry(k).or_default();
            *a = (a.0 + v.0, a.1.max(v.1));
        }
    }
    all.iter().for_each(|(k, (n, most))| eprintln!("{k:80} {n:6}  at most {most:?}"));
    asked("after it");
    // The commit that storage had when it went, at least: whoever made it heard neither that it's done nor that it isn't.
    assert!(there > 0, "nobody was unsure of a write that is there");
    eprintln!("{} writes landed that were refused", shared.storage.landed.load(SeqCst));
}
