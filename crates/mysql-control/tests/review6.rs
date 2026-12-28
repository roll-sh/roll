//! rv-wire: clients that are slow to take a large answer through a node that doesn't serve the database: the statement
//! is stopped, or the database goes elsewhere in the middle. What comes is rows, each once, and then an error or the end.

mod common;

use common::{Node, Shared};
use mysql_async::Conn;
use mysql_async::prelude::Queryable;
use roll_cluster::{Cluster, ClusterConfig, Memory, MemoryStore};
use roll_edge::splice::{Handlers, Signer, router};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

const SECRET: &str = "mysql cluster test secret";

async fn join(shared: &Shared, store: &MemoryStore, name: &'static str) -> (Node, Arc<Cluster>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let backend = Box::new(Memory::new(store.clone()));
    // (A busy machine that stands still for a second or two doesn't cost a node its leases.)
    let (node_ttl, lease_ttl) = (Duration::from_secs(4), Duration::from_secs(6));
    let cfg = ClusterConfig { node_ttl, lease_ttl, ..ClusterConfig::for_tests(name, url, SECRET.as_bytes().to_vec()) };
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

fn sql(length: usize) -> String {
    format!("WITH RECURSIVE s AS (SELECT 0 n UNION ALL SELECT n + 1 FROM s WHERE n < 99) \
        SELECT a.n * 10000 + b.n * 100 + c.n, REPEAT(CHAR(97 + (a.n * 10000 + b.n * 100 + c.n) MOD 26 USING utf8mb4), {length} + (a.n * 10000 + b.n * 100 + c.n) MOD 7) FROM s a JOIN s b JOIN s c")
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
                assert!(s.len() == length + i % 7 && s.bytes().all(|b| b == b'a' + (i % 26) as u8), "row {i}");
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
    match e {
        Some(Error::Server(_) | Error::Io(_)) => true,
        Some(Error::Driver(DriverError::ConnectionClosed)) => true,
        _ => false,
    }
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
        let (id, url) = a.create("d").await;
        a.connect(&url).await.unwrap().query_drop("SELECT 1 FROM DUAL WHERE 2 = 2").await.unwrap();
        let mut held = a.connect(&url).await.unwrap();
        held.query_drop("BEGIN").await.unwrap();
        held.query_drop("CREATE TEMPORARY TABLE mine (a INT)").await.unwrap();
        let (owner, cluster) = if a.engine.node.is_loaded(&id) { (&a, &ca) } else { (&b, &cb) };
        let mut all = vec![];
        for (n, node) in [&a, &b, &a, &b].into_iter().enumerate() {
            let mut c = node.connect(&format!("{url}{}", if n > 1 { "?compression=fast" } else { "" })).await.unwrap();
            all.push(tokio::spawn(async move {
                let r = slowly(&mut c, 70_000, tokio::time::sleep(Duration::from_secs(14))).await;
                (n, r)
            }));
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        if loses {
            cluster.fault_freeze(true);
        } else {
            owner.front.shutdown().await;
        }
        for t in all {
            let (n, (rows, e)) = t.await.unwrap();
            println!("loses its lease: {loses}, client {n}: {rows} rows, then {e:?}");
            assert!(fair(&e), "{e:?}");
        }
    }
}

/// Silent through long calls, by the node that has the database and by the other one, while others come and go there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_silent_client_of_another_node_isnt_taken_for_gone() {
    let (shared, store) = (Shared::new("rv7_silent"), MemoryStore::new());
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
