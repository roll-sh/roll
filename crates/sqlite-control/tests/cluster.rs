//! roll sqlite on two nodes in one process: a request that reaches either runs where its database is
//! served, and what a database is served by moves when that node goes.

mod common;

sqlite_worker::test_worker!();

use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use common::{Node, Shared};
use roll_cluster::{Cluster, ClusterConfig, Memory, MemoryStore};
use serde_json::{Value, json};
use tenant_control::Engine as _;
use std::sync::Arc;
use std::time::Duration;

async fn join(shared: &Shared, store: &MemoryStore, name: &'static str) -> (Node, Arc<Cluster>) {
    serve(shared.node(name).await, store, name).await
}

async fn serve(node: Node, store: &MemoryStore, name: &'static str) -> (Node, Arc<Cluster>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let backend = Box::new(Memory::new(store.clone()));
    // (A busy machine that stands still for a second or two doesn't cost a node its leases, and one that belongs on another
    // node goes there when a test says so.)
    let (node_ttl, lease_ttl) = (Duration::from_secs(4), Duration::from_secs(6));
    let cfg = ClusterConfig { rebalance_every: Duration::from_secs(3600), node_ttl, lease_ttl, ..ClusterConfig::for_tests(name, url, b"sqlite cluster test secret".to_vec()) };
    let cluster = tokio::task::spawn_blocking(move || Cluster::join(backend, cfg)).await.unwrap().unwrap();
    node.sqlite.control.join(cluster.clone());
    let internal = sqlite_control::api::router(node.sqlite.clone())
        .layer(axum::middleware::from_fn_with_state(cluster.clone(), roll_cluster::accept_forwarded))
        .merge(sqlite_control::data::internal_router(node.sqlite.clone()));
    tokio::spawn(async move { axum::serve(listener, internal).await });
    (node, cluster)
}

/// Until each knows of the other, every database belongs on it, and moves later.
async fn meet(a: &Cluster, b: &Cluster) {
    let met = async {
        while a.nodes().len() < 2 || b.nodes().len() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), met).await.expect("they find each other");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_through_any_node_runs_on_the_databases_owner() {
    let (shared, store) = (Shared::new("sqlite_cluster"), MemoryStore::new());
    let (a, cluster_a) = join(&shared, &store, "node-a").await;
    let (b, cluster_b) = join(&shared, &store, "node-b").await;
    meet(&cluster_a, &cluster_b).await;

    let mut databases = Vec::new();
    for i in 0..12 {
        let d = a.ok("POST", "/v1/sqlite/databases", json!({ "name": format!("d{i}") })).await;
        databases.push((d["id"].as_str().unwrap().to_string(), d["auth"]["token"].as_str().unwrap().to_string()));
    }
    for (id, token) in &databases {
        // Through either node, by the data API and the control API: always the same open database.
        let q = format!("/v1/sqlite/databases/{id}/query");
        a.ok("POST", &q, json!({ "sql": "CREATE TABLE t (a)" })).await;
        for (node, n) in [(&a, 1), (&b, 2)] {
            let (status, said) = node.data(token, "INSERT INTO t VALUES (1)").await;
            assert_eq!(status, StatusCode::OK, "{said}");
            let (status, said) = node.data(token, "SELECT COUNT(*) FROM t").await;
            assert_eq!(said["results"][0]["rows"][0][0], n, "{status} {said}");
        }
        b.ok("POST", &q, json!({ "sql": "INSERT INTO t VALUES (1)" })).await;
        // (While its lease moves, the node it leaves still closes it.)
        let on_one = async {
            while a.sqlite.engine.is_open(id) == b.sqlite.engine.is_open(id) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), on_one).await.expect("it is open on one node");
    }
    assert!(a.sqlite.engine.open_now() > 0 && b.sqlite.engine.open_now() > 0, "one node has them all");

    // A transaction goes on through either node: its stream waits at the owner, however it got there.
    let token = &databases[0].1;
    let begun = a.stream(token, &Value::Null, "BEGIN IMMEDIATE").await;
    let went = b.stream(token, &begun["baton"], "DELETE FROM t").await;
    assert_eq!(went["results"][0]["type"], "ok", "{went}");
    let back = a.stream(token, &went["baton"], "ROLLBACK").await;
    assert_eq!(back["results"][0]["type"], "ok", "{back}");
    assert_eq!(b.data(token, "SELECT COUNT(*) FROM t").await.1["results"][0]["rows"][0][0], 3);

    // Making and listing databases, and a request without a live token, take no lease.
    let held = || store_leases(&cluster_a) + store_leases(&cluster_b);
    let before = held();
    let d = b.ok("POST", "/v1/sqlite/databases", json!({ "name": "unused" })).await;
    let id = d["id"].as_str().unwrap();
    b.ok("GET", &format!("/v1/sqlite/databases/{id}"), Value::Null).await;
    assert_eq!(a.data("rlsq_wrong", "SELECT 1").await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(held(), before);

    // A node that leaves hands its databases over with everything it acknowledged.
    tokio::time::timeout(Duration::from_secs(20), cluster_a.drain(Duration::from_secs(10))).await.unwrap();
    for (id, token) in &databases {
        let said = b.data(token, "SELECT COUNT(*) FROM t").await;
        assert_eq!(said.1["results"][0]["rows"][0][0], 3, "{said:?}");
        assert!(b.sqlite.engine.is_open(id));
    }
}

/// A stream that is open when its database's lease goes doesn't go on, also when the lease comes back to
/// the same node: what it had open was let go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_doesnt_outlive_its_databases_lease() {
    let (shared, store) = (Shared::new("sqlite_lease"), MemoryStore::new());
    let (a, cluster) = join(&shared, &store, "node-a").await;
    let d = a.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await;
    let (id, token) = (d["id"].as_str().unwrap(), d["auth"]["token"].as_str().unwrap());
    let key = tenant_control::lease_key(sqlite_control::PRODUCT, id);
    a.ok("POST", &format!("/v1/sqlite/databases/{id}/query"), json!({ "sql": "CREATE TABLE t (a)" })).await;
    let begun = a.stream(token, &Value::Null, "BEGIN IMMEDIATE").await;
    assert!(cluster.handoff(&key));
    let r = a.stream(token, &begun["baton"], "INSERT INTO t VALUES (1)").await;
    assert_ne!(r["results"][0]["type"], "ok", "{r}");
    assert_eq!(a.data(token, "SELECT COUNT(*) FROM t").await.1["results"][0]["rows"][0][0], 0);
}

/// A node that lost its lease can't know whether the next owner saw what it just did. So it says
/// neither that it's done nor that it isn't, also if the lease is its own again by then. Nor does it say how large what it
/// still has open is: that would replace what the next owner wrote.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_is_answered_for_a_lease_that_was_lost_meanwhile() {
    let (shared, store) = (Shared::new("sqlite_lost"), MemoryStore::new());
    let (a, cluster) = join(&shared, &store, "node-a").await;
    let (b, other) = join(&shared, &store, "node-b").await;
    meet(&cluster, &other).await;
    let id = loop {
        let d = a.ok("POST", "/v1/sqlite/databases", json!({ "name": "d", "token": false })).await;
        let id = d["id"].as_str().unwrap().to_string();
        if cluster.preferred(&format!("sqlite:db:{id}")).is_some_and(|n| n.id == "node-a") {
            break id;
        }
    };
    let key = format!("sqlite:db:{id}");
    let until = async |step: &str, what: &dyn Fn() -> bool| {
        tokio::time::timeout(Duration::from_secs(15), async {
            while !what() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{step}: a has it {}, b has it {} and it's open there {}", cluster.owns(&key), other.owns(&key), b.sqlite.engine.is_open(&id)))
    };
    // (On a busy machine b takes for itself what a, which seems dead, had open, and keeps it: then a gets it only when b lets go.)
    let back = || {
        other.release_if_idle(&key, Duration::ZERO, || true);
        cluster.acquire(&key).is_ok_and(|e| e.is_some()) && cluster.owns(&key)
    };
    let size = || a.sqlite.engine.size_now(&id, &format!("sqlite/{id}"), Duration::ZERO);
    a.ok("POST", &format!("/v1/sqlite/databases/{id}/query"), json!({ "sql": "CREATE TABLE t (a)" })).await;
    assert!(size().is_some());
    // What each request does while it runs.
    for (what, lost) in [("nothing", false), ("loses it", true), ("has it back", true)] {
        let ask = Request::post("/").body(Body::empty()).unwrap();
        let r = tenant_control::run_on_owner(&a.sqlite.control, &id, ask, |_| async {
            assert!(cluster.owns(&key));
            if lost {
                cluster.fault_db(true);
                // (At that moment, before what is open is let go for it.)
                while cluster.owns(&key) {
                    tokio::time::sleep(Duration::from_micros(200)).await;
                }
                assert!(size().is_none());
            }
            if what == "has it back" {
                until("b takes it", &|| other.acquire(&key).unwrap().is_some()).await;
                cluster.fault_db(false);
                until("b gives it back", &|| other.release_if_idle(&key, Duration::ZERO, || true)).await;
                until(&format!("back after {what}"), &back).await;
            }
            StatusCode::OK.into_response()
        })
        .await;
        cluster.fault_db(false);
        let (status, retry) = (r.status(), r.headers().contains_key("retry-after"));
        let body = axum::body::to_bytes(r.into_body(), 10_000).await.unwrap();
        if lost {
            let said: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!((status, &said["code"], retry), (StatusCode::INTERNAL_SERVER_ERROR, &json!("uncertain"), false), "{what}");
        } else {
            assert_eq!(status, StatusCode::OK, "{what}");
        }
        until(&format!("back after {what}"), &back).await;
    }
}

/// The databases a node had open when it died are opened and let go by the nodes that get their
/// leases, without anyone asking for them: until then the dead node's log can't be collected.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_a_dead_node_had_open_is_put_in_order() {
    let (shared, store) = (Shared::new("sqlite_dead"), MemoryStore::new());
    let (a, cluster_a) = join(&shared, &store, "node-a").await;
    let mut ids = Vec::new();
    for i in 0..6 {
        let d = a.ok("POST", "/v1/sqlite/databases", json!({ "name": format!("d{i}") })).await;
        let id = d["id"].as_str().unwrap().to_string();
        a.ok("POST", &format!("/v1/sqlite/databases/{id}/query"), json!({ "sql": "CREATE TABLE t (a)" })).await;
        ids.push(id);
    }
    let unused = a.ok("POST", "/v1/sqlite/databases", json!({ "name": "unused" })).await;
    cluster_a.fault_kill();
    let (b, _cluster_b) = join(&shared, &store, "node-b").await;
    let all = async {
        while !ids.iter().all(|id| b.sqlite.engine.is_open(id)) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), all).await.expect("the dead node's databases were opened");
    assert!(!b.sqlite.engine.is_open(unused["id"].as_str().unwrap()), "nothing sweeps the databases nobody had open");
}

/// A lease that moved doesn't say that its old holder is done. The new one opens the database without being asked to, claiming
/// its log, and from then on nobody else can still write to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_database_that_moved_is_claimed_by_its_new_node() {
    let (shared, store) = (Shared::new("sqlite_claim"), MemoryStore::new());
    let (a, cluster_a) = join(&shared, &store, "node-a").await;
    let (b, cluster_b) = join(&shared, &store, "node-b").await;
    let until = async |what: &str, done: &dyn Fn() -> bool| {
        let wait = async {
            while !done() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(20), wait).await.unwrap_or_else(|_| panic!("{what}"));
    };
    meet(&cluster_a, &cluster_b).await;
    // One that belongs on the second node, and is on the first.
    let (key, token) = loop {
        let d = a.ok("POST", "/v1/sqlite/databases", json!({ "name": "d" })).await;
        let key = tenant_control::lease_key(sqlite_control::PRODUCT, d["id"].as_str().unwrap());
        if cluster_a.preferred(&key).is_some_and(|n| n.id == "node-b") && cluster_a.acquire(&key).unwrap().is_some() {
            break (key, d["auth"]["token"].as_str().unwrap().to_string());
        }
    };
    assert_eq!(cluster_a.unheld(&key), Some(true), "nobody had it");
    let (status, said) = a.data(&token, "CREATE TABLE t (a)").await;
    assert_eq!(status, StatusCode::OK, "{said}");
    cluster_a.handoff(&key);
    until("it moves", &|| cluster_b.owns(&key)).await;
    until("its new node opens and claims it", &|| cluster_b.unheld(&key) == Some(true)).await;
    let (status, said) = b.data(&token, "SELECT COUNT(*) FROM t").await;
    assert_eq!(said["results"][0]["rows"][0][0], 0, "{status} {said}");
}

/// A database moves to another node while its worker stands still, for five others have their turns there: that waits for no turn of its.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_database_whose_worker_stands_still_moves_as_any_other() {
    let read = |pid: u32, what: &str| std::fs::read_to_string(format!("/proc/{pid}/{what}")).unwrap_or_default();
    // The workers that come from a process which was started with this argument, and which of them are stopped. (Other tests have theirs.)
    let workers = |mark: &str| {
        let marked = |pid: u32| read(pid, "cmdline").split('\0').any(|a| a == mark);
        let parent = |pid: u32| read(pid, "stat").rsplit(')').next().and_then(|s| s.split_whitespace().nth(1)?.parse::<u32>().ok());
        let all = std::fs::read_dir("/proc").unwrap().flatten().filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok());
        all.filter(|pid| marked(*pid) && parent(*pid).is_some_and(marked)).collect::<Vec<_>>()
    };
    let stopped = |pid: u32| read(pid, "stat").contains(") T ");
    let endless = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s) SELECT count(*) FROM s";
    // (With as many places as nobody needs, none ever stands still.)
    for places in [1000, 1] {
        let (shared, store) = (Shared::new("sqlite_still"), MemoryStore::new());
        let (mark, mut program) = (format!("--skip=still-{places}"), sqlite_worker::Program::test());
        program.args.push(mark.clone().into());
        let worker = sqlite_worker::Config { cores: sqlite_worker::Cores::new(places), ..sqlite_worker::Config::new(program) };
        let (a, cluster_a) = serve(shared.node_of("node-a", sqlite_control::engine::IDLE, worker).await, &store, "node-a").await;
        // (Each is another's.)
        a.sqlite.control.paid_by(Box::new(|id| Ok(Some(tenant_control::Payer { account: id.into(), percent: 100 }))));
        let (b, cluster_b) = join(&shared, &store, "node-b").await;
        meet(&cluster_a, &cluster_b).await;
        // One that belongs on the second node and is on the first, and five that belong there.
        let (mut mine, mut others) = (None, vec![]);
        while mine.is_none() || others.len() < 5 {
            let d = a.ok("POST", "/v1/sqlite/databases", json!({ "name": "d" })).await;
            let (key, token) = (tenant_control::lease_key(sqlite_control::PRODUCT, d["id"].as_str().unwrap()), d["auth"]["token"].as_str().unwrap().to_string());
            match cluster_a.preferred(&key).is_some_and(|n| n.id == "node-b") {
                true if mine.is_none() && cluster_a.acquire(&key).unwrap().is_some() => mine = Some((key, token)),
                false if others.len() < 5 => others.push(token),
                _ => {}
            }
        }
        let (key, token) = mine.unwrap();
        assert_eq!(a.data(&token, "CREATE TABLE t (a)").await.0, StatusCode::OK);
        let [worker] = workers(&mark)[..] else { panic!("one was asked so far") };
        let a = Arc::new(a);
        let busy: Vec<_> = others.iter().chain([&token]).cloned().map(|t| {
            let a = a.clone();
            tokio::spawn(async move { a.data(&t, endless).await })
        }).collect();
        // (One without a statement stands still too, and they take turns while they are looked at one by one: so this waits for a look
        // at all six that shows it.)
        let mut saw = (0, 0);
        let seen = async {
            loop {
                let all = workers(&mark);
                saw = (all.len(), all.iter().filter(|w| stopped(**w)).count());
                if saw.0 == 6 && if places == 1 { saw.1 >= 3 } else { saw.1 == 0 } {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let seen = tokio::time::timeout(Duration::from_secs(10), seen).await;
        assert!(seen.is_ok(), "{places} places: at the last look {} of {} workers stood still", saw.1, saw.0);
        // (It's its own that stands still at this moment.)
        while places == 1 && !stopped(worker) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let began = std::time::Instant::now();
        cluster_a.handoff(&key);
        let moves = async {
            while cluster_b.unheld(&key) != Some(true) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(20), moves).await.expect("it moves");
        let (status, said) = b.data(&token, "INSERT INTO t VALUES (1)").await;
        println!("{places} places: written on its new node after {:?}", began.elapsed());
        assert_eq!(status, StatusCode::OK, "{said}");
        assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
        busy.iter().for_each(|b| b.abort());
    }
}

/// A node that is cut off still takes a database for its own, which another one has by now. The first write is the new
/// one's, or nobody's before it: the old node's is refused, though it had the database open first. And a database that
/// nobody had is only read by a request that only reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_node_that_takes_over_writes_and_the_one_before_doesnt() {
    // (Cut off: what one says about leases the others don't hear.)
    let (shared, here, there) = (Shared::new("sqlite_cut_off"), MemoryStore::new(), MemoryStore::new());
    let (a, cluster_a) = serve(shared.node_with("node-a", Duration::from_secs(60)).await, &here, "node-a").await;
    let d = a.ok("POST", "/v1/sqlite/databases", json!({ "name": "d" })).await;
    let (id, token) = (d["id"].as_str().unwrap(), d["auth"]["token"].as_str().unwrap());
    let key = tenant_control::lease_key(sqlite_control::PRODUCT, id);
    for sql in ["CREATE TABLE t (a)", "INSERT INTO t VALUES (1)"] {
        assert_eq!(a.data(token, sql).await.0, StatusCode::OK);
    }
    // Closed in good order, and its lease given back.
    let give_back = async || {
        a.sqlite.engine.close(id).await.unwrap();
        let gone = async {
            while cluster_a.owns(&key) {
                cluster_a.release_if_idle(&key, Duration::ZERO, || true);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), gone).await.expect("the lease is given back");
    };
    give_back().await;
    let before = a.sqlite.control.log.stats();
    assert_eq!(a.data(token, "SELECT a FROM t").await.1["results"][0]["rows"], json!([[1]]));
    assert_eq!((a.sqlite.control.log.stats().puts, cluster_a.unheld(&key)), (before.puts, Some(true)), "an ordinary wake wrote something");

    // There somebody else had it, and it moves to the second node.
    let last = tokio::task::spawn_blocking({
        let there = there.clone();
        move || Cluster::join(Box::new(Memory::new(there)), ClusterConfig::for_tests("node-x", "http://127.0.0.1:1", b"sqlite cluster test secret".to_vec())).unwrap()
    });
    let last = last.await.unwrap();
    assert!(last.acquire(&key).unwrap().is_some());
    let (b, cluster_b) = serve(shared.node_with("node-b", Duration::from_secs(60)).await, &there, "node-b").await;
    meet(&last, &cluster_b).await;
    last.drain(Duration::from_secs(10)).await;
    let claimed = async {
        while cluster_b.unheld(&key) != Some(true) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), claimed).await.expect("its new node claims it");
    // The old node had it open all the time.
    assert!(a.sqlite.engine.is_open(id) && cluster_a.owns(&key));
    let (status, said) = a.data(token, "INSERT INTO t VALUES (2)").await;
    assert!(!status.is_success(), "the old node wrote: {said}");
    let (status, said) = b.data(token, "INSERT INTO t VALUES (3)").await;
    assert_eq!(status, StatusCode::OK, "{said}");
    assert_eq!(b.data(token, "SELECT a FROM t").await.1["results"][0]["rows"], json!([[1], [3]]));
}

fn store_leases(c: &Cluster) -> usize {
    c.owned().iter().filter(|(k, _)| k.starts_with("sqlite:db:")).count()
}
