//! Requests that take their time while their database is restored, deleted or closed to them: what they
//! found when they began may be over once they are here.

mod common;

sqlite_worker::test_worker!();

use axum::body::{Body, Bytes};
use axum::extract::Request;
use axum::http::StatusCode;
use common::{Node, Shared, now_ms};
use roll_cluster::{Cluster, ClusterConfig, Memory, MemoryStore};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;

/// A write whose body is still on its way when `meanwhile` happens; what it's answered.
async fn slow_write(n: &Node, token: &str, meanwhile: impl Future<Output = ()>) -> StatusCode {
    let (to, from) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(4);
    let body = Body::from_stream(futures::stream::unfold(from, async |mut f| f.recv().await.map(|b| (b, f))));
    let req = Request::post("/query").header("authorization", format!("Bearer {token}")).body(body).unwrap();
    let answer = tokio::spawn(sqlite_control::data::router(n.sqlite.clone()).oneshot(req));
    to.send(Ok(r#"{"sql":"INSERT INTO "#.into())).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    meanwhile.await;
    to.send(Ok(r#"t VALUES (7)"}"#.into())).await.unwrap();
    drop(to);
    answer.await.unwrap().unwrap().status()
}

/// A write that is acknowledged after a restore is in the database.
#[tokio::test(flavor = "multi_thread")]
async fn a_write_acknowledged_after_a_restore_is_there() {
    let n = Node::start().await;
    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await;
    let (id, token) = (d["id"].as_str().unwrap(), d["auth"]["token"].as_str().unwrap());
    let one = format!("/v1/sqlite/databases/{id}");
    n.ok("POST", &format!("{one}/query"), json!({ "sql": "CREATE TABLE t (a)" })).await;
    let then = now_ms();
    tokio::time::sleep(Duration::from_millis(20)).await;
    let status = slow_write(&n, token, async {
        n.ok("POST", &format!("{one}/restore"), json!({ "at_ms": then })).await;
    })
    .await;
    let rows = n.data(token, "SELECT count(*) FROM t").await.1["results"][0]["rows"][0][0].clone();
    assert!(!status.is_success() || rows == 1, "acknowledged ({status}) into what the database was before: {rows} rows");
    // The same of a stream that was open: its next statement isn't answered from the old data.
    let opened = n.stream(token, &Value::Null, "BEGIN IMMEDIATE").await;
    n.ok("POST", &format!("{one}/restore"), json!({ "at_ms": then })).await;
    let r = n.stream(token, &opened["baton"], "INSERT INTO t VALUES (8)").await;
    assert_ne!(r["results"][0]["type"], "ok", "{r}");
    assert_eq!(n.data(token, "SELECT count(*) FROM t").await.1["results"][0]["rows"][0][0], 0);
}

/// A token that is revoked while a request is on its way opens nothing any more.
#[tokio::test(flavor = "multi_thread")]
async fn a_revoked_token_takes_no_write() {
    let n = Node::start().await;
    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await;
    let (id, token) = (d["id"].as_str().unwrap(), d["auth"]["token"].as_str().unwrap());
    let one = format!("/v1/sqlite/databases/{id}");
    n.ok("POST", &format!("{one}/query"), json!({ "sql": "CREATE TABLE t (a)" })).await;
    let first = n.ok("GET", &format!("{one}/tokens"), Value::Null).await[0]["id"].as_str().unwrap().to_string();
    let status = slow_write(&n, token, async {
        n.ok("DELETE", &format!("{one}/tokens/{first}"), Value::Null).await;
    })
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// A deleted database is refused, also to a request that began before.
#[tokio::test(flavor = "multi_thread")]
async fn a_deleted_database_takes_no_write() {
    let n = Node::start().await;
    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await;
    let (id, token) = (d["id"].as_str().unwrap(), d["auth"]["token"].as_str().unwrap());
    let one = format!("/v1/sqlite/databases/{id}");
    n.ok("POST", &format!("{one}/query"), json!({ "sql": "CREATE TABLE t (a)" })).await;
    let status = slow_write(&n, token, async {
        n.ok("DELETE", &one, Value::Null).await;
    })
    .await;
    assert_eq!((status, n.sqlite.engine.open_now()), (StatusCode::UNAUTHORIZED, 0));
}

/// A body that stops halfway is given up in time, whichever way it came in: 30 s (`Config::body_time`).
#[tokio::test(flavor = "multi_thread")]
async fn half_a_body_is_given_up_on_every_way_in() {
    let (shared, store) = (Shared::new("sqlite_review"), MemoryStore::new());
    let node = shared.node("node-a").await;
    let alone = Node::start().await;
    let internal = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", internal.local_addr().unwrap());
    let cluster = tokio::task::spawn_blocking(move || Cluster::join(Box::new(Memory::new(store)), ClusterConfig::for_tests("node-a", url, b"sqlite cluster test secret".to_vec()))).await.unwrap().unwrap();
    node.sqlite.control.join(cluster);
    let mut ways = vec![];
    for (what, n) in [("the data API of a node of its own", &*alone), ("the data API in a cluster", &node), ("/v1/sqlite/…/query", &*alone)] {
        let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await;
        let (id, token) = (d["id"].as_str().unwrap(), d["auth"]["token"].as_str().unwrap());
        let (router, path) = if what.starts_with('/') { (sqlite_control::api::router(n.sqlite.clone()), format!("/v1/sqlite/databases/{id}/query")) } else { (sqlite_control::data::router(n.sqlite.clone()), "/query".into()) };
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut s = tokio::net::TcpStream::connect(l.local_addr().unwrap()).await.unwrap();
        tokio::spawn(async move { axum::serve(l, router).await });
        s.write_all(format!("POST {path} HTTP/1.1\r\nhost: x\r\nauthorization: Bearer {token}\r\ncontent-length: 4000000\r\n\r\n").as_bytes()).await.unwrap();
        s.write_all(&vec![b' '; 3_900_000]).await.unwrap();
        ways.push((what, s));
    }
    tokio::time::sleep(Duration::from_secs(20)).await;
    let mut kept = vec![];
    for (what, mut s) in ways {
        let mut some = [0; 200];
        let n = tokio::time::timeout(Duration::from_secs(15), s.read(&mut some)).await.map(|n| String::from_utf8_lossy(&some[..n.unwrap_or(0)]).lines().next().unwrap_or("").to_string());
        if n.is_err() {
            kept.push(what);
        }
    }
    assert!(kept.is_empty(), "kept for as long as the client likes: {kept:?}");
}

/// A database that goes to sleep the moment nobody uses it is always about to: every request finds it
/// open, or opens it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_never_meets_a_database_going_to_sleep() {
    let shared = Shared::new("sqlite_asleep");
    let n = shared.node_with("test", Duration::ZERO).await;
    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await;
    let (id, token) = (d["id"].as_str().unwrap(), d["auth"]["token"].as_str().unwrap());
    let query = format!("/v1/sqlite/databases/{id}/query");
    n.ok("POST", &query, json!({ "sql": "CREATE TABLE t (a)" })).await;
    let clients = (0..4).map(|i| {
        let (n, query) = (&n, &query);
        async move {
            for _ in 0..25 {
                let (status, e) = if i % 2 == 0 { n.call("POST", query, json!({ "sql": "INSERT INTO t VALUES (1)" })).await } else { n.data(token, "INSERT INTO t VALUES (1)").await };
                assert_eq!(status, StatusCode::OK, "{e}");
            }
        }
    });
    futures::future::join_all(clients).await;
    assert_eq!(n.data(token, "SELECT COUNT(*) FROM t").await.1["results"][0]["rows"][0][0], 100);
}

/// A restore that began is finished, also if whoever asked for it is gone: the old data is let go.
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_goes_on_without_its_client() {
    let n = Node::start().await;
    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": "a" })).await;
    let (id, token) = (d["id"].as_str().unwrap(), d["auth"]["token"].as_str().unwrap());
    let one = format!("/v1/sqlite/databases/{id}");
    n.ok("POST", &format!("{one}/query"), json!({ "sql": "CREATE TABLE t (a)" })).await;
    let then = now_ms();
    tokio::time::sleep(Duration::from_millis(20)).await;
    let opened = n.stream(token, &Value::Null, "BEGIN IMMEDIATE").await;
    let req = Request::post(format!("{one}/restore")).body(Body::from(json!({ "at_ms": then }).to_string())).unwrap();
    let mut asked = Box::pin(sqlite_control::api::router(n.sqlite.clone()).oneshot(req));
    // It is polled once, and its client leaves.
    assert!(futures::FutureExt::now_or_never(&mut asked).is_none());
    drop(asked);
    let done = async {
        while n.ok("GET", "/v1/sqlite/databases?deleted=true", Value::Null).await[0]["name"] != "a-before-restore" || n.sqlite.engine.open_now() > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), done).await.expect("the restore is finished and the old data closed");
    let r = n.stream(token, &opened["baton"], "INSERT INTO t VALUES (1)").await;
    assert_ne!(r["results"][0]["type"], "ok", "{r}");
}
