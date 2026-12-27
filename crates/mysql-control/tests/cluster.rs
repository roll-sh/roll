//! roll mysql on two nodes in one process: a client that connects to either is served where its
//! database is, and goes on there when the database moves.

mod common;

use common::{Node, Shared};
use mysql_async::Conn;
use mysql_async::prelude::Queryable;
use roll_cluster::{Cluster, ClusterConfig, Memory, MemoryStore};
use roll_edge::splice::{Handlers, Signer, router};
use std::sync::Arc;
use std::time::Duration;

const SECRET: &str = "mysql cluster test secret";

async fn join(shared: &Shared, store: &MemoryStore, name: &'static str) -> (Node, Arc<Cluster>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let backend = Box::new(Memory::new(store.clone()));
    let cluster = tokio::task::spawn_blocking(move || Cluster::join(backend, ClusterConfig::for_tests(name, url, SECRET.as_bytes().to_vec()))).await.unwrap().unwrap();
    let node = shared.node(name, Some(cluster.clone())).await;
    let handlers = Handlers::default();
    handlers.register(mysql_control::cluster::PRODUCT, node.front.handler());
    let internal = mysql_control::api::router(node.mysql.clone())
        .layer(axum::middleware::from_fn_with_state(cluster.clone(), roll_cluster::accept_forwarded))
        .merge(router(Signer::new(SECRET).unwrap(), handlers))
        .merge(mysql_control::api::internal_router(node.mysql.clone()));
    tokio::spawn(async move { axum::serve(listener, internal).await });
    (node, cluster)
}

async fn count(c: &mut Conn) -> i64 {
    c.query_first("SELECT COUNT(*) FROM t").await.unwrap().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_client_of_any_node_is_served_by_the_owner_and_follows_its_database() {
    let _ = tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_test_writer().try_init();
    let (shared, store) = (Shared::new("mysql_cluster"), MemoryStore::new());
    let (a, cluster_a) = join(&shared, &store, "node-a").await;
    let (b, _cluster_b) = join(&shared, &store, "node-b").await;

    let mut all: Vec<(String, Conn, bool)> = Vec::new();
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
        let on_a = a.engine.node.is_loaded(&id);
        all.push((id, on_b, on_a));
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

    // `a` leaves: its databases go to `b`, and the clients that came through `b` notice nothing.
    tokio::time::timeout(Duration::from_secs(30), cluster_a.drain(Duration::from_secs(15))).await.unwrap();
    for (id, client, _) in &mut all {
        assert_eq!(count(client).await, 3);
        assert!(b.engine.node.is_loaded(id));
    }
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
