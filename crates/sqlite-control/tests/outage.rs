//! Three nodes of a cluster whose object storage is away for a while, with clients that go on asking. The catalog and the leases
//! are there meanwhile: they are another system.

mod common;

sqlite_worker::test_worker!();

use axum::http::StatusCode;
use common::{Node, Shared};
use roll_cluster::{Cluster, ClusterConfig, Memory, MemoryStore};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::time::{Duration, Instant};
use tenant_control::Engine as _;

async fn join(shared: &Shared, store: &MemoryStore, name: &'static str) -> (Arc<Node>, Arc<Cluster>) {
    let node = shared.node_with(name, Duration::from_secs(2)).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let backend = Box::new(Memory::new(store.clone()));
    let (node_ttl, lease_ttl) = (Duration::from_secs(4), Duration::from_secs(6));
    let cfg = ClusterConfig { rebalance_every: Duration::from_secs(3600), node_ttl, lease_ttl, ..ClusterConfig::for_tests(name, url, b"sqlite outage test secret".to_vec()) };
    let cluster = tokio::task::spawn_blocking(move || Cluster::join(backend, cfg)).await.unwrap().unwrap();
    node.sqlite.control.join(cluster.clone());
    let internal = sqlite_control::api::router(node.sqlite.clone())
        .layer(axum::middleware::from_fn_with_state(cluster.clone(), roll_cluster::accept_forwarded))
        .merge(sqlite_control::data::internal_router(node.sqlite.clone()));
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

impl Told {
    fn hears(&mut self, what: &str, (status, v): &(StatusCode, Value), took: Duration) {
        let a = self.answers.entry(format!("{what}: {} {}", status.as_u16(), v["code"].as_str().unwrap_or(""))).or_default();
        *a = (a.0 + 1, a.1.max(took));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_nodes_while_storage_is_away() {
    let _ = tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_test_writer().try_init();
    // (`OUTAGE=60 cargo test … -- --nocapture` for a longer one, and what it found.)
    let away = Duration::from_secs(std::env::var("OUTAGE").ok().and_then(|v| v.parse().ok()).unwrap_or(6));
    let (mut shared, store) = (Shared::new("sqlite_outage"), MemoryStore::new());
    shared.log.answer = Duration::from_secs(3);
    let mut nodes = Vec::new();
    for name in ["node-a", "node-b", "node-c"] {
        nodes.push(join(&shared, &store, name).await);
    }
    let mut databases = Vec::new();
    for i in 0..9 {
        let d = nodes[0].0.ok("POST", "/v1/sqlite/databases", json!({ "name": format!("d{i}") })).await;
        let (id, token) = (d["id"].as_str().unwrap().to_string(), d["auth"]["token"].as_str().unwrap().to_string());
        assert_eq!(nodes[0].0.data(&token, "CREATE TABLE t (a INTEGER PRIMARY KEY)").await.0, StatusCode::OK);
        databases.push((id, token));
    }
    // The first six are used all the time, the others sleep by the time storage goes.
    let (phase, over, wakes) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let quiet = Arc::new(AtomicBool::new(false));
    // A bit for each client whose write was answered.
    let wrote = Arc::new(AtomicU64::new(0));
    let mut clients = Vec::new();
    for (i, (_, token)) in databases.iter().enumerate() {
        let (nodes, token) = (nodes.iter().map(|n| n.0.clone()).collect::<Vec<_>>(), token.clone());
        let (phase, over, wakes, quiet, wrote) = (phase.clone(), over.clone(), wakes.clone(), quiet.clone(), wrote.clone());
        clients.push(tokio::spawn(async move {
            let (mut told, mut n) = (Told::default(), 0);
            while !over.load(SeqCst) {
                if i >= 6 && !wakes.load(SeqCst) || quiet.load(SeqCst) {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    continue;
                }
                n += 1;
                let (node, p) = (&nodes[n as usize % 3], ["before", "away", "back"][phase.load(SeqCst) as usize]);
                let kind = if i < 6 { "busy" } else { "asleep" };
                let at = Instant::now();
                let r = node.data(&token, "SELECT COUNT(*) FROM t").await;
                told.hears(&format!("{p} {kind} read"), &r, at.elapsed());
                // (Two of the six are only read.)
                if i % 3 != 2 {
                    let at = Instant::now();
                    let r = node.data(&token, &format!("INSERT INTO t VALUES ({n})")).await;
                    told.hears(&format!("{p} {kind} write"), &r, at.elapsed());
                    match r.0 {
                        StatusCode::OK => {
                            wrote.fetch_or(1 << i, SeqCst);
                            told.done.insert(n)
                        }
                        StatusCode::SERVICE_UNAVAILABLE => told.not.insert(n),
                        _ => told.maybe.insert(n),
                    };
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            told
        }));
    }
    // Until each of those that write has written, and the others sleep.
    let at = Instant::now();
    while wrote.load(SeqCst) != 0b01_1011 || nodes.iter().any(|n| databases[6..].iter().any(|d| n.0.sqlite.engine.is_open(&d.0))) {
        assert!(at.elapsed() < Duration::from_secs(60), "who has written: {:b}", wrote.load(SeqCst));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // (Of each node, by the databases' numbers.)
    let open = |what: &str| eprintln!("{what}: open {:?}", nodes.iter().map(|n| databases.iter().enumerate().filter(|(_, d)| n.0.sqlite.engine.is_open(&d.0)).map(|(i, _)| i).collect::<Vec<_>>()).collect::<Vec<_>>());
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
    // A node leaves in the middle of it, and a database is made.
    let at = Instant::now();
    let made = nodes[1].0.call("POST", "/v1/sqlite/databases", json!({ "name": "new" })).await;
    eprintln!("a new database: {} {} after {:?}", made.0, made.1, at.elapsed());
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
        for (i, (_, token)) in databases.iter().enumerate() {
            if !well.contains_key(&i) && nodes[2].0.data(token, &format!("INSERT INTO t VALUES (-{})", 1 + at.elapsed().as_millis())).await.0 == StatusCode::OK {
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
    for (client, (_, token)) in clients.into_iter().zip(&databases) {
        let told = client.await.unwrap();
        let rows = nodes[2].0.data(token, "SELECT a FROM t").await;
        let all_rows: Vec<i64> = rows.1["results"][0]["rows"].as_array().unwrap_or_else(|| panic!("{rows:?}")).iter().map(|r| r[0].as_i64().unwrap()).collect();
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
    // Who asked for a database that couldn't be opened may ask again: nothing else is said while storage is away but of a commit
    // that was on its way.
    let odd: Vec<_> = all.keys().filter(|k| k.starts_with("away") && !["200 ", "503 busy", "500 uncertain"].iter().any(|ok| k.ends_with(ok))).collect();
    assert!(odd.is_empty(), "{odd:?}");
    all.iter().for_each(|(k, (n, most))| eprintln!("{k:40} {n:6}  at most {most:?}"));
    asked("after it");
    // The commit that storage had when it went, at least: whoever made it heard neither that it's done nor that it isn't.
    assert!(there > 0, "nobody was unsure of a write that is there");
    eprintln!("{} writes landed that were refused", shared.storage.landed.load(SeqCst));
}
