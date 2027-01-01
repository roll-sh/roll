//! roll mysql on two nodes in one process: a client that connects to either is served where its
//! database is, and goes on there when the database moves.

mod common;

use common::{Node, Shared};
use mysql_async::Conn;
use mysql_async::prelude::Queryable;
use roll_cluster::{Cluster, ClusterConfig, Memory, MemoryStore};
use roll_crypto::sha2::{Digest, Sha256};
use roll_edge::splice::{Handlers, Signer, router};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

const SECRET: &str = "mysql cluster test secret";

async fn join(shared: &Shared, store: &MemoryStore, name: &'static str) -> (Node, Arc<Cluster>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let backend = Box::new(Memory::new(store.clone()));
    // (A busy machine that stands still for a second or two doesn't cost a node its leases. And one that leaves has as long as a real
    // one for the clients that go by it: with less it's gone before a slow machine has asked with each of them.)
    let (node_ttl, lease_ttl, handoff_timeout) = (Duration::from_secs(4), Duration::from_secs(6), Duration::from_secs(30));
    let cfg = ClusterConfig { node_ttl, lease_ttl, handoff_timeout, ..ClusterConfig::for_tests(name, url, SECRET.as_bytes().to_vec()) };
    let cluster = tokio::task::spawn_blocking(move || Cluster::join(backend, cfg)).await.unwrap().unwrap();
    let node = shared.node(name, Some(cluster.clone())).await;
    let handlers = Handlers::default();
    handlers.register_staying(mysql_control::cluster::PRODUCT, node.front.handler());
    let internal = mysql_control::api::router(node.mysql.clone())
        .layer(axum::middleware::from_fn_with_state(cluster.clone(), roll_cluster::accept_forwarded))
        .merge(router(Signer::new(SECRET).unwrap(), handlers))
        .merge(mysql_control::api::internal_router(node.mysql.clone()));
    tokio::spawn(async move { axum::serve(listener, internal).await });
    (node, cluster)
}

/// Which of two nodes has a database, the first or not, once it's where it stays: a node that has just joined takes its
/// share of them. (Both know of both: until then the first believes that all of them belong with it.)
async fn first_has(id: &str, a: &Cluster, b: &Cluster) -> bool {
    let key = format!("mysql:db:{id}");
    let home = |c: &Cluster| c.owns(&key) && c.preferred(&key).is_some_and(|n| n.id == c.node_id());
    let settled = async {
        while a.nodes().len() < 2 || b.nodes().len() < 2 || !home(a) && !home(b) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), settled).await.expect("some node has it");
    home(a)
}

async fn count(c: &mut Conn) -> i64 {
    c.query_first("SELECT COUNT(*) FROM t").await.unwrap().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_client_of_any_node_is_served_by_the_owner_and_follows_its_database() {
    let _ = tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_test_writer().try_init();
    let (shared, store) = (Shared::new("mysql_cluster"), MemoryStore::new());
    let (a, cluster_a) = join(&shared, &store, "node-a").await;
    let (b, cluster_b) = join(&shared, &store, "node-b").await;

    let mut all: Vec<(String, Conn, bool, String)> = Vec::new();
    // Until each node has one: where a database belongs is chance.
    for i in 0..40 {
        if i >= 6 && all.iter().any(|d| d.2) && all.iter().any(|d| !d.2) {
            break;
        }
        let (id, url) = a.create(&format!("d{i}")).await;
        let (mut on_a, mut on_b) = (a.connect(&url).await.unwrap(), b.connect(&url).await.unwrap());
        on_a.query_drop("CREATE TABLE t (a INT)").await.unwrap();
        on_b.query_drop("INSERT INTO t VALUES (1)").await.unwrap();
        a.console(&id, "INSERT INTO t VALUES (2)").await;
        b.console(&id, "INSERT INTO t VALUES (3)").await;
        assert_eq!((count(&mut on_a).await, count(&mut on_b).await), (3, 3));
        // (While its lease moves, the node it leaves still closes it.)
        let on_one = async {
            while a.engine.node.is_loaded(&id) == b.engine.node.is_loaded(&id) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), on_one).await.expect("it is open on one node");
        // (Where it stays: one that was made while `b` was new may have moved there since.)
        let on_a = first_has(&id, &cluster_a, &cluster_b).await;
        all.push((id, on_b, on_a, url));
    }
    assert!(all.iter().any(|d| d.2) && all.iter().any(|d| !d.2), "one node has them all");

    // One that leaked ends them too, found on the node that doesn't serve the database. (In a transaction: a
    // session that falls asleep is asked for its password anyway.)
    let (id, url) = a.create("leaked").await;
    let mut thief = a.connect(&url).await.unwrap();
    thief.query_drop("BEGIN").await.unwrap();
    thief.query_drop("CREATE TEMPORARY TABLE mine (a INT)").await.unwrap();
    let other = if a.engine.node.is_loaded(&id) { &b } else { &a };
    let password = url.split(':').nth(2).unwrap().split('@').next().unwrap();
    assert_eq!(other.mysql.revoke_leaked(password).unwrap().as_deref(), Some(id.as_str()));
    let ended = async { while thief.query_drop("DO 1").await.is_ok() { tokio::time::sleep(Duration::from_millis(20)).await } };
    tokio::time::timeout(Duration::from_secs(5), ended).await.expect("the thief's connection ends");
    assert!(a.connect(&url).await.is_err());

    // A new password ends the connections of the old one, whichever node they came in through.
    let (id, url) = a.create("rotated").await;
    let (mut on_a, mut on_b) = (a.connect(&url).await.unwrap(), b.connect(&url).await.unwrap());
    let r = tower::ServiceExt::oneshot(mysql_control::api::router(a.mysql.clone()), axum::extract::Request::post(format!("/v1/mysql/databases/{id}/users/app/password")).body(axum::body::Body::empty()).unwrap()).await.unwrap();
    assert_eq!(r.status(), 200);
    for client in [&mut on_a, &mut on_b] {
        // (One that was on its way already may be answered.)
        let ended = async { while client.query_drop("DO 1").await.is_ok() {} };
        tokio::time::timeout(Duration::from_secs(5), ended).await.expect("its connection ends");
    }

    // One that is idle until the end, by the node that stays. Its session sleeps on `a`.
    let (id, url) = all.iter().find(|d| d.2).map(|d| (d.0.clone(), d.3.clone())).expect("`a` has one");
    let mut idle = b.connect(&url).await.unwrap();
    idle.query_drop("DO 1").await.unwrap();

    // `a` leaves, as in rolld: `b` knows it until its clients are gone. Its databases go to `b`, and whoever came by `b` and asks
    // something before `a` ends its connections notices nothing.
    let stay = cluster_a.stay();
    let clients = async {
        cluster_a.handed_over().await;
        for (id, client, ..) in &mut all {
            assert_eq!(count(client).await, 3);
            assert!(b.engine.node.is_loaded(id));
        }
        a.front.shutdown().await;
        drop(stay);
    };
    let left = async { tokio::join!(cluster_a.drain(Duration::from_secs(20)), clients) };
    tokio::time::timeout(Duration::from_secs(40), left).await.unwrap();
    // Its connections end then, also those of clients that came by `b`: they connect again (docs/mysql/README.md, "In a cluster").
    assert!(idle.query_drop("DO 1").await.is_err());
    assert_eq!(count(&mut b.connect(&url).await.unwrap()).await, 3);
    assert!(b.engine.node.is_loaded(&id));
}

/// A restore runs on one node, and another has the old data open: its lease went there in the middle of it.
/// That node only reads, so storage doesn't tell it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_with_the_data_of_before_a_restore_lets_go_of_it() {
    // (Without a cluster each of them believes that it owns the database.)
    let shared = Shared::new("mysql_restored");
    let (a, b) = (shared.node("node-a", None).await, shared.node("node-b", None).await);
    let (id, url) = b.create("shop").await;
    let (mut asleep, mut busy) = (b.connect(&url).await.unwrap(), b.connect(&url).await.unwrap());
    asleep.query_drop("CREATE TABLE t (a INT)").await.unwrap();
    asleep.query_drop("INSERT INTO t VALUES (1)").await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let before = code_sql::now_ms();
    tokio::time::sleep(Duration::from_millis(50)).await;
    asleep.query_drop("INSERT INTO t VALUES (2)").await.unwrap();
    // One of them never falls silent, and one does.
    let reads = tokio::spawn(async move {
        while matches!(busy.query_first::<i64, _>("SELECT COUNT(*) FROM t").await, Ok(Some(2))) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    a.ok("POST", &format!("/v1/mysql/databases/{id}/restore"), serde_json::json!({ "at_ms": before })).await;
    tokio::time::timeout(Duration::from_secs(5), reads).await.expect("who never falls silent reads the old rows no more").unwrap();
    assert_eq!(count(&mut asleep).await, 1);
    assert_eq!(b.console(&id, "SELECT COUNT(*) FROM t").await[0][0], 1);
}

/// A node that is cut off still takes a database for its own, which another one has by now. The first write is the new
/// one's: the old node's is refused, though it had the database open first. And a database that nobody had is only read
/// by a client that only reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_node_that_takes_over_writes_and_the_one_before_doesnt() {
    // (Cut off: what one says about leases the others don't hear.)
    let (shared, here, there) = (Shared::new("mysql_cut_off"), MemoryStore::new(), MemoryStore::new());
    let (a, cluster_a) = join(&shared, &here, "node-a").await;
    let (id, url) = a.create("d").await;
    let key = tenant_control::lease_key(mysql_control::PRODUCT, &id);
    let until = async |what: &str, done: &dyn Fn() -> bool| {
        let wait = async {
            while !done() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(20), wait).await.unwrap_or_else(|_| panic!("{what}"));
    };
    a.console(&id, "CREATE TABLE t (a INT PRIMARY KEY)").await;
    a.console(&id, "INSERT INTO t VALUES (1)").await;
    // Closed in good order, and its lease given back.
    a.closed().await;
    until("the lease is given back", &|| !cluster_a.owns(&key) || !cluster_a.release_if_idle(&key, Duration::ZERO, || true) && !cluster_a.owns(&key)).await;
    let before = a.mysql.control.log.stats();
    // (In a transaction, so that the database stays open here.)
    let mut old = a.connect(&url).await.unwrap();
    old.query_drop("BEGIN").await.unwrap();
    assert_eq!(count(&mut old).await, 1);
    assert_eq!((a.mysql.control.log.stats().puts, cluster_a.unheld(&key)), (before.puts, Some(true)), "an ordinary wake wrote something");

    // There somebody else had it, and it moves to the second node.
    let last = tokio::task::spawn_blocking({
        let there = there.clone();
        move || Cluster::join(Box::new(Memory::new(there)), ClusterConfig::for_tests("node-x", "http://127.0.0.1:1", SECRET.as_bytes().to_vec())).unwrap()
    });
    let last = last.await.unwrap();
    assert!(last.acquire(&key).unwrap().is_some());
    let (b, cluster_b) = join(&shared, &there, "node-b").await;
    last.drain(Duration::from_secs(10)).await;
    until("its new node claims it", &|| cluster_b.unheld(&key) == Some(true)).await;
    // The old node had it open all the time.
    assert!(a.engine.node.is_loaded(&id) && cluster_a.owns(&key));
    let wrote = async {
        old.query_drop("INSERT INTO t VALUES (2)").await?;
        old.query_drop("COMMIT").await
    };
    assert!(wrote.await.is_err(), "the old node wrote");
    b.console(&id, "INSERT INTO t VALUES (3)").await;
    assert_eq!(b.console(&id, "SELECT a FROM t ORDER BY a").await, serde_json::json!([[1], [3]]));
}

// Clients that are slow to take a large answer through a node that doesn't serve the database: the statement is stopped,
// or the database goes elsewhere in the middle. What comes is rows, each once, and then an error or the end.

/// A million rows: a number, and a text that begins with its hash. (Compressed, short ones stay large enough: with a great
/// many packets of a hundred bytes on its way gVisor forgets to tell the sender that there is room again.)
fn sql(length: usize) -> String {
    format!("WITH RECURSIVE s AS (SELECT 0 n UNION ALL SELECT n + 1 FROM s WHERE n < 99) \
        SELECT n, CONCAT(SHA2(n, 256), REPEAT(CHAR(97 + n MOD 26 USING utf8mb4), {length} + n MOD 7)) FROM (SELECT a.n * 10000 + b.n * 100 + c.n AS n FROM s a JOIN s b JOIN s c) x")
}

/// Takes ten rows, waits for `then`, and takes the others: how many came, and what ended them.
async fn slowly(c: &mut Conn, length: usize, then: impl Future<Output = ()>) -> (usize, Option<mysql_async::Error>) {
    let mut seen = HashSet::new();
    let mut then = Some(then);
    let mut rows = match c.query_iter(sql(length)).await {
        Ok(r) => r,
        Err(e) => return (0, Some(e)),
    };
    loop {
        match rows.next().await {
            Ok(None) => return (seen.len(), None),
            Ok(Some(r)) => {
                let (i, s): (usize, String) = mysql_async::from_row(r);
                let hash = hex::encode(Sha256::digest(i.to_string()));
                assert!(s == hash + &char::from(b'a' + (i % 26) as u8).to_string().repeat(length + i % 7), "row {i}");
                assert!(seen.insert(i), "row {i} came twice");
            }
            Err(e) => return (seen.len(), Some(e)),
        }
        if seen.len() == 10 {
            then.take().unwrap().await;
        }
    }
}

/// An error of the server's, or the connection's end: nothing that couldn't be read.
fn fair(e: &Option<mysql_async::Error>) -> bool {
    use mysql_async::{DriverError, Error};
    matches!(e, Some(Error::Server(_) | Error::Io(_) | Error::Driver(DriverError::ConnectionClosed)))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_client_of_another_node_gets_whole_rows_and_then_the_error() {
    let (shared, store) = (Shared::new("rv6_slow"), MemoryStore::new());
    let (a, _ca) = join(&shared, &store, "node-a").await;
    let (b, _cb) = join(&shared, &store, "node-b").await;
    // (A node that has just joined takes its share of the databases, and statements that run there are cut off.)
    tokio::time::sleep(Duration::from_secs(3)).await;
    let (db, url) = a.create("d").await;
    for (at, node) in [("a", &a), ("b", &b)] {
        for more in ["", "?compression=fast"] {
            for length in [600, 70_000] {
                let mut c = node.connect(&format!("{url}{more}")).await.unwrap();
                let mut other = a.connect(&url).await.unwrap();
                let id: u64 = c.query_first("SELECT CONNECTION_ID()").await.unwrap().unwrap();
                let began = (a.engine.node.is_loaded(&db), b.engine.node.is_loaded(&db));
                let (rows, e) = slowly(&mut c, length, async {
                    tokio::time::sleep(Duration::from_millis(700)).await;
                    let there: Vec<(u64, String, String)> = other.query("SELECT ID, COMMAND, COALESCE(LEFT(INFO, 30), '') FROM information_schema.PROCESSLIST").await.unwrap();
                    other.query_drop(format!("KILL QUERY {id}")).await.unwrap_or_else(|e| panic!("{e}: {there:?}; open on a and b when it began {began:?}, now {:?}", (a.engine.node.is_loaded(&db), b.engine.node.is_loaded(&db))));
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }).await;
                println!("by {at}{more}, rows of {length}: {rows}, then {e:?}");
                assert!(matches!(&e, Some(mysql_async::Error::Server(e)) if e.code == 1317), "{e:?}");
                assert_eq!(c.query_first::<String, _>("SELECT 'fine'").await.unwrap().unwrap(), "fine");
            }
        }
    }
}

/// The owner loses its lease without a word, or leaves: in the middle of a row, most likely.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_client_whose_database_goes_elsewhere_gets_nothing_that_cant_be_read() {
    for loses in [true, false] {
        let (shared, store) = (Shared::new(if loses { "rv6_lost" } else { "rv6_left" }), MemoryStore::new());
        let (a, ca) = join(&shared, &store, "node-a").await;
        let (b, cb) = join(&shared, &store, "node-b").await;
        // (A node that doesn't know the other one yet takes every database for its own, and gives it away a moment later.)
        let both = async {
            while ca.nodes().len() < 2 || cb.nodes().len() < 2 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(20), both).await.expect("each knows the other");
        let (id, url) = a.create("d").await;
        a.connect(&url).await.unwrap().query_drop("SELECT 1 FROM DUAL WHERE 2 = 2").await.unwrap();
        let (owner, cluster) = if first_has(&id, &ca, &cb).await { (&a, &ca) } else { (&b, &cb) };
        let tenure = cluster.tenure(&format!("mysql:db:{id}"));
        let mut held = a.connect(&url).await.unwrap();
        held.query_drop("BEGIN").await.unwrap();
        held.query_drop("CREATE TEMPORARY TABLE mine (a INT)").await.unwrap();
        let (mut all, elsewhere) = (vec![], tokio_util::sync::CancellationToken::new());
        for (n, node) in [&a, &b, &a, &b].into_iter().enumerate() {
            let (more, length) = if n > 1 { ("?compression=fast", 100) } else { ("", 70_000) };
            let mut c = node.connect(&format!("{url}{more}")).await.unwrap();
            let elsewhere = elsewhere.clone();
            all.push(tokio::spawn(async move {
                let r = slowly(&mut c, length, elsewhere.cancelled()).await;
                (n, r)
            }));
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(tenure.is_some() && cluster.tenure(&format!("mysql:db:{id}")) == tenure, "the database has moved before its node stops");
        if loses {
            cluster.fault_freeze(true);
            let lost = async { while owner.engine.node.is_loaded(&id) { tokio::time::sleep(Duration::from_millis(20)).await } };
            tokio::time::timeout(Duration::from_secs(30), lost).await.expect("it lets the database go");
        } else {
            owner.front.shutdown().await;
        }
        elsewhere.cancel();
        for t in all {
            let (n, (rows, e)) = tokio::time::timeout(Duration::from_secs(60), t).await.expect("it still gets rows").unwrap();
            println!("loses its lease: {loses}, client {n}: {rows} rows, then {e:?}");
            assert!(fair(&e), "{e:?}");
        }
    }
}

/// Goes between a client and a node, and away as it's told: the client's own socket is somewhere in its driver.
async fn between(port: u16, how: tokio::sync::oneshot::Receiver<&'static str>) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let here = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut client = listener.accept().await.unwrap().0;
        let mut node = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        node.set_nodelay(true).unwrap();
        let how = tokio::select! {
            _ = tokio::io::copy_bidirectional(&mut client, &mut node) => return,
            how = how => how.unwrap(),
        };
        match how {
            "reset" => node.set_zero_linger().unwrap(),
            "half" => {
                tokio::io::AsyncWriteExt::shutdown(&mut node).await.unwrap();
                tokio::time::sleep(Duration::from_secs(20)).await;
            }
            _ => {}
        }
    });
    here
}

/// A client that came by another node goes away while its statement computes: that ends, and its row is free.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_statement_ends_with_its_client_wherever_that_came_in() {
    // (A debug build on a slow machine takes some seconds for it. By themselves they would go on for much longer.)
    const SOON: Duration = Duration::from_secs(8);
    let (shared, store) = (Shared::new("mysql_gone"), MemoryStore::new());
    let (a, ca) = join(&shared, &store, "node-a").await;
    let (b, cb) = join(&shared, &store, "node-b").await;
    let (id, url) = a.create("d").await;
    let mut c = a.connect(&url).await.unwrap();
    let numbers: Vec<String> = (1..=300).map(|n| format!("({n})")).collect();
    for sql in ["CREATE TABLE t (id INT PRIMARY KEY, v BIGINT)", "INSERT INTO t VALUES (1, 0), (2, 0)", "CREATE TABLE s (n INT PRIMARY KEY)", &format!("INSERT INTO s VALUES {}", numbers.join(", "))] {
        c.query_drop(sql).await.unwrap();
    }
    let (owner, other) = if first_has(&id, &ca, &cb).await { (&a, &b) } else { (&b, &a) };
    let (mut looks, mut locks) = (owner.connect(&url).await.unwrap(), owner.connect(&url).await.unwrap());
    let joins = "SELECT COUNT(*) FROM s a JOIN s b JOIN s c JOIN s d WHERE a.n + b.n + c.n + d.n = -1".to_string();
    let calls = format!("SELECT SUM(LENGTH({}CONCAT(n, '\\''){})) FROM s", "QUOTE(".repeat(20), ")".repeat(20));
    let mut late = Vec::new();
    for (name, sql) in [("rows", joins), ("long calls", calls)] {
        for how in ["close", "reset", "half"] {
            let (go, goes) = tokio::sync::oneshot::channel();
            let port = between(other.port, goes).await;
            let opts = mysql_async::OptsBuilder::from_opts(mysql_async::Opts::from_url(&url).unwrap()).tcp_port(port).prefer_socket(false);
            let mut c = Conn::new(opts).await.unwrap();
            c.query_drop("BEGIN").await.unwrap();
            c.query_drop("SELECT v FROM t WHERE id = 1 FOR UPDATE").await.unwrap();
            let id: u64 = c.query_first("SELECT CONNECTION_ID()").await.unwrap().unwrap();
            let sql = sql.clone();
            let runs = tokio::spawn(async move { c.query_drop(sql).await });
            tokio::time::sleep(Duration::from_millis(700)).await;
            assert!(!runs.is_finished(), "{name}: it is over already");
            let began = std::time::Instant::now();
            go.send(how).unwrap();
            let mut free = None;
            while free.is_none() && began.elapsed() < SOON * 2 {
                if locks.query_drop("SELECT v FROM t WHERE id = 1 FOR UPDATE NOWAIT").await.is_ok() {
                    free = Some(began.elapsed());
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            println!("by another node, {name}, {how}: its row was free after {free:?}");
            if free.is_none_or(|f| f > SOON) {
                late.push(format!("{name}, {how}: {free:?}"));
                let _ = looks.query_drop(format!("KILL {id}")).await;
            }
        }
    }
    assert!(late.is_empty(), "{late:#?}");
}

/// Silent through long calls, by the node that has the database and by the other one, while others come and go there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_silent_client_of_another_node_isnt_taken_for_gone() {
    let (shared, store) = (Shared::new("mysql_silent"), MemoryStore::new());
    let (a, _ca) = join(&shared, &store, "node-a").await;
    let (b, _cb) = join(&shared, &store, "node-b").await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let (_, url) = a.create("d").await;
    let mut c = a.connect(&url).await.unwrap();
    c.query_drop("CREATE TABLE s (n INT PRIMARY KEY)").await.unwrap();
    c.query_drop("INSERT INTO s VALUES (1), (2), (3)").await.unwrap();
    let calls = format!("SELECT SUM(LENGTH({}CONCAT(n, '\\''){})) FROM s", "QUOTE(".repeat(20), ")".repeat(20));
    let want: u64 = c.query_first(&calls).await.unwrap().unwrap();
    let mut all = vec![];
    for node in [&a, &b, &a, &b] {
        let mut c = node.connect(&url).await.unwrap();
        let calls = calls.clone();
        all.push(tokio::spawn(async move {
            let (began, mut n) = (std::time::Instant::now(), 0);
            c.query_drop("SET @mine = 7").await.unwrap();
            while began.elapsed() < Duration::from_secs(8) {
                assert_eq!(c.query_first::<u64, _>(&calls).await.unwrap(), Some(want));
                assert_eq!(c.query_first::<u64, _>("SELECT @mine").await.unwrap(), Some(7));
                n += 1;
            }
            n
        }));
    }
    let mut others = 0;
    while !all.iter().all(|t| t.is_finished()) {
        for node in [&a, &b] {
            let mut c = node.connect(&url).await.unwrap();
            c.query_drop("SELECT 1 + 1").await.unwrap();
            drop(c);
            others += 1;
        }
    }
    let mut n = vec![];
    for t in all {
        n.push(t.await.unwrap());
    }
    println!("{n:?} answers each by nodes a, b, a, b, while {others} others came and went");
}
