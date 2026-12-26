//! roll sqlite on two nodes in one process: a request that reaches either runs where its database is
//! served, and what a database is served by moves when that node goes.

mod common;

sqlite_worker::test_worker!();

use axum::http::StatusCode;
use common::{Node, Shared};
use roll_cluster::{Cluster, ClusterConfig, Memory, MemoryStore};
use serde_json::{Value, json};
use tenant_control::Engine as _;
use std::sync::Arc;
use std::time::Duration;

async fn join(shared: &Shared, store: &MemoryStore, name: &'static str) -> (Node, Arc<Cluster>) {
    let node = shared.node(name).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let backend = Box::new(Memory::new(store.clone()));
    let cluster = tokio::task::spawn_blocking(move || Cluster::join(backend, ClusterConfig::for_tests(name, url, b"sqlite cluster test secret".to_vec()))).await.unwrap().unwrap();
    node.sqlite.control.join(cluster.clone());
    let internal = sqlite_control::api::router(node.sqlite.clone())
        .layer(axum::middleware::from_fn_with_state(cluster.clone(), roll_cluster::accept_forwarded))
        .merge(sqlite_control::data::internal_router(node.sqlite.clone()));
    tokio::spawn(async move { axum::serve(listener, internal).await });
    (node, cluster)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_through_any_node_runs_on_the_databases_owner() {
    let (shared, store) = (Shared::new("sqlite_cluster"), MemoryStore::new());
    let (a, cluster_a) = join(&shared, &store, "node-a").await;
    let (b, cluster_b) = join(&shared, &store, "node-b").await;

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
            assert_eq!(node.data(token, "INSERT INTO t VALUES (1)").await.0, StatusCode::OK);
            assert_eq!(node.data(token, "SELECT COUNT(*) FROM t").await.1["results"][0]["rows"][0][0], n);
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
        assert_eq!(b.data(token, "SELECT COUNT(*) FROM t").await.1["results"][0]["rows"][0][0], 3);
        assert!(b.sqlite.engine.is_open(id));
    }
}

/// What an open stream read here isn't told once another node has the database, and the database that is
/// open here from before isn't used again when it comes back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_counts_only_under_the_lease_it_was_made_under() {
    let (shared, store) = (Shared::new("sqlite_lease"), MemoryStore::new());
    let (a, cluster) = join(&shared, &store, "node-a").await;
    let d = a.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await;
    let (id, token) = (d["id"].as_str().unwrap(), d["auth"]["token"].as_str().unwrap());
    let key = tenant_control::lease_key(sqlite_control::PRODUCT, id);
    a.ok("POST", &format!("/v1/sqlite/databases/{id}/query"), json!({ "sql": "CREATE TABLE t (a)" })).await;
    let begun = a.stream(token, &Value::Null, "BEGIN IMMEDIATE").await;
    let epoch = cluster.epoch(&key).unwrap();
    assert!(cluster.handoff(&key));
    // It comes back to the only node there is, under another epoch.
    let r = a.stream(token, &begun["baton"], "INSERT INTO t VALUES (1)").await;
    assert_ne!(r["results"][0]["type"], "ok", "{r}");
    assert_eq!(a.data(token, "SELECT COUNT(*) FROM t").await.1["results"][0]["rows"][0][0], 0);
    assert!(cluster.epoch(&key).unwrap() > epoch);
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

fn store_leases(c: &Cluster) -> usize {
    c.owned().iter().filter(|(k, _)| k.starts_with("sqlite:db:")).count()
}
