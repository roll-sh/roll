//! rv-worker's third look: each test says what should hold, and fails where it doesn't. (The earlier ones are in `bounds.rs`.)

mod common;

use axum::response::IntoResponse;
use futures::{SinkExt, StreamExt};
use serde_json::{Value as J, json};
use sqlite_server::*;
use sqlite_worker::{Bounds, Statement as Sql, Who};
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message;

sqlite_worker::test_worker!();

async fn post(at: SocketAddr, path: &str, body: J) -> (u16, J) {
    let r = reqwest::Client::new().post(format!("http://{at}{path}")).bearer_auth("full").body(body.to_string()).send().await.unwrap();
    let status = r.status().as_u16();
    (status, serde_json::from_slice(&r.bytes().await.unwrap()).unwrap_or(J::Null))
}

async fn count(at: SocketAddr) -> J {
    post(at, "/query", json!({ "sql": "SELECT count(*) FROM t" })).await.1["results"][0]["rows"][0][0].clone()
}

/// A. "Try again" is said only where nothing was handed over: also by a batch of which some was committed.
#[tokio::test(flavor = "multi_thread")]
async fn a_batch_that_committed_never_says_try_again() {
    let (node, at) = common::start(|_| {}).await;
    assert_eq!(post(at, "/query", json!({ "sql": "CREATE TABLE t(n)" })).await.0, 200);
    // Other connections of the database hold its room for answers over 128 KB.
    let db = node.a.open().await.unwrap();
    let bounds = Bounds { read_only: true, time_ms: 1000, answer_bytes: 32 << 20, truncate: false };
    let mut held = vec![];
    loop {
        let mut c = db.connect().await.unwrap();
        match c.execute(Sql::new("SELECT randomblob(1000000)", vec![]), bounds).await {
            Ok(a) => held.push((a, c)),
            Err(_) => break,
        }
    }
    let step = |sql: &str| json!({ "stmt": { "sql": sql } });
    let steps = [step("INSERT INTO t VALUES (1)"), step("SELECT randomblob(30000)"), step("SELECT randomblob(30000)"), step("SELECT 1")];
    let (status, a) = post(at, "/v3/pipeline", json!({ "baton": null, "requests": [{ "type": "batch", "batch": { "steps": steps } }, { "type": "close" }] })).await;
    held.clear();
    let (error, there) = (a["results"][0]["error"].clone(), count(at).await);
    println!("batch: {status} {error}, and the table has {there} rows");
    assert!(there == 0 || !(error["code"] == "busy" || error["message"].as_str().is_some_and(|m| m.contains("try again"))));
}

/// B. A socket that is ended for one message says so to the requests before it, or at least not "try again later" (1013).
#[tokio::test(flavor = "multi_thread")]
async fn a_socket_that_ends_does_not_say_try_again_for_what_ran() {
    let (node, at) = common::start(|_| {}).await;
    assert_eq!(post(at, "/query", json!({ "sql": "CREATE TABLE t(n)" })).await.0, 200);
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{at}/")).await.unwrap();
    let on = |id: i32, r: J| Message::text(json!({ "type": "request", "request_id": id, "request": r }).to_string());
    ws.send(Message::text(r#"{"type":"hello","jwt":"full"}"#)).await.unwrap();
    ws.send(on(1, json!({ "type": "open_stream", "stream_id": 1 }))).await.unwrap();
    for _ in 0..2 {
        ws.next().await.unwrap().unwrap();
    }
    // It's committed at once, and object storage takes a second to say so.
    let _awake = node.a.open().await.unwrap().connect().await.unwrap();
    node.bucket.faults.lock().latency = Duration::from_secs(1);
    ws.send(on(2, json!({ "type": "execute", "stream_id": 1, "stmt": { "sql": "INSERT INTO t VALUES (1)" } }))).await.unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    // The database's other clients have most of its memory: the next message fits, its values don't.
    let mut others = vec![];
    let mut size = 32 << 20;
    while size >= 1 << 10 {
        match node.pool.memory().take(&Who::new("a", "a"), size) {
            Ok(h) => others.push(h),
            Err(_) => size /= 2,
        }
    }
    others.iter_mut().filter(|h| h.size() >= 64 << 10).last().unwrap().shrink_to(0);
    let args: Vec<J> = (0..700).map(|_| json!({ "type": "null" })).collect();
    ws.send(on(3, json!({ "type": "execute", "stream_id": 1, "stmt": { "sql": "SELECT 1", "args": args } }))).await.unwrap();
    let (mut heard, start) = (vec![], Instant::now());
    while let Ok(Some(Ok(m))) = tokio::time::timeout(Duration::from_secs(15), ws.next()).await {
        heard.push(m);
    }
    others.clear();
    node.bucket.faults.lock().latency = Duration::ZERO;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let there = count(at).await;
    println!("socket: heard {:?} in {:?}; the table has {there} rows", heard.iter().map(|m| format!("{m:?}").chars().take(160).collect::<String>()).collect::<Vec<_>>(), start.elapsed());
    let answered = heard.iter().any(|m| m.to_text().is_ok_and(|t| t.contains(r#""request_id":2"#)));
    let again = heard.iter().any(|m| matches!(m, Message::Close(Some(c)) if u16::from(c.code) == 1013));
    assert!(answered || there == 0 || !again);
}

/// C. `Intake::enter` holds for a body that doesn't say how long it is: it's counted, and has to be here in time.
#[tokio::test(flavor = "multi_thread")]
async fn a_chunked_body_comes_in_the_same_way() {
    let (node, at) = common::start(|c| c.body_time = Duration::from_secs(1)).await;
    let _ = at;
    let intake = node.intake.get().unwrap().clone();
    // (As `/v1/sqlite/…/query` does: its handler asks for the whole body, up to 8 MB.)
    let app = axum::Router::new().fallback(move |req: axum::extract::Request| {
        let intake = intake.clone();
        async move {
            let run = |req: axum::extract::Request| async move { axum::body::to_bytes(req.into_body(), 8 << 20).await.map(|b| b.len().to_string()).unwrap_or_default().into_response() };
            intake.enter(&Who::new("a", "a"), 8 << 20, req, run).await
        }
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await });
    let mut said = vec![];
    for (what, head) in [("content-length", "content-length: 4000000\r\n\r\n"), ("chunked", "transfer-encoding: chunked\r\n\r\n3d0900\r\n")] {
        let mut s = tokio::net::TcpStream::connect(other).await.unwrap();
        s.write_all(format!("POST /query HTTP/1.1\r\nhost: x\r\n{head}").as_bytes()).await.unwrap();
        s.write_all(&vec![b' '; 3_000_000]).await.unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        let held = node.pool.memory().held();
        let mut some = [0; 100];
        let n = tokio::time::timeout(Duration::from_secs(6), s.read(&mut some)).await.map(|n| String::from_utf8_lossy(&some[..n.unwrap_or(0)]).lines().next().unwrap_or("").to_string());
        println!("enter: 3 of 4 MB with {what}: {held} bytes counted, then {n:?}");
        said.push(held >= 3_000_000 && n.is_ok());
    }
    assert_eq!(said, [true, true]);
}
