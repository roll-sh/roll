//! rv-worker's fourth look: each test says what should hold, and fails where it doesn't. (The earlier ones are in `bounds.rs`.)

mod common;

use axum::response::IntoResponse;
use futures::{SinkExt, StreamExt};
use serde_json::{Value as J, json};
use sqlite_server::*;
use sqlite_worker::{Bounds, Statement as Sql, Who};
use std::net::SocketAddr;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message;

sqlite_worker::test_worker!();

type Socket = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn post(at: SocketAddr, path: &str, body: J) -> (u16, J) {
    let r = reqwest::Client::new().post(format!("http://{at}{path}")).bearer_auth("full").body(body.to_string()).send().await.unwrap();
    let status = r.status().as_u16();
    (status, serde_json::from_slice(&r.bytes().await.unwrap()).unwrap_or(J::Null))
}

fn execute(sql: &str) -> J {
    json!({ "type": "execute", "stmt": { "sql": sql } })
}

async fn socket(at: SocketAddr) -> Socket {
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{at}/")).await.unwrap();
    ws.send(Message::text(r#"{"type":"hello","jwt":"full"}"#)).await.unwrap();
    ws.next().await.unwrap().unwrap();
    ask(&mut ws, 1, json!({ "type": "open_stream", "stream_id": 1 })).await;
    ws
}

async fn ask(ws: &mut Socket, id: i32, r: J) -> J {
    ws.send(Message::text(json!({ "type": "request", "request_id": id, "request": r }).to_string())).await.unwrap();
    match tokio::time::timeout(Duration::from_secs(20), ws.next()).await.expect("an answer").unwrap().unwrap() {
        Message::Text(t) => serde_json::from_str(&t).unwrap(),
        other => json!({ "socket": format!("{other:?}") }),
    }
}

/// A. After a COMMIT whose end isn't known, nothing says that the transaction was rolled back.
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_that_may_be_kept_is_never_called_rolled_back() {
    let (node, at) = common::start(|c| c.statement_time = Duration::from_secs(1)).await;
    assert_eq!(post(at, "/query", json!({ "sql": "CREATE TABLE t(b)" })).await.0, 200);
    let mut ws = socket(at).await;
    let on = |sql: &str| json!({ "type": "execute", "stream_id": 1, "stmt": { "sql": sql } });
    ask(&mut ws, 2, on("BEGIN IMMEDIATE")).await;
    // (So large that its pages are handed over before the commit, which then waits for storage longer than a statement may.)
    println!("commit: the insert: {}", ask(&mut ws, 3, on("INSERT INTO t VALUES (randomblob(15000000))")).await["type"]);
    node.bucket.hold(Some("/o/"));
    let commit = ask(&mut ws, 4, on("COMMIT")).await;
    let next = ask(&mut ws, 5, on("SELECT 1")).await;
    node.bucket.hold(None);
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (_, there) = post(at, "/query", json!({ "sql": "SELECT count(*) FROM t" })).await;
    println!("commit: {}\ncommit: the next request: {}\ncommit: rows there: {}", commit["error"], next["error"], there["results"][0]["rows"][0][0]);
    assert!(commit["error"]["code"] != "uncertain" || !next["error"]["message"].as_str().unwrap_or("").contains("rolled back the transaction"));
}

/// B. A cursor's later steps don't say "busy" after an earlier one committed, whatever else its client asked for in between.
#[tokio::test(flavor = "multi_thread")]
async fn a_cursor_that_committed_never_says_busy() {
    let (node, at) = common::start(|_| {}).await;
    assert_eq!(post(at, "/query", json!({ "sql": "CREATE TABLE t(n)" })).await.0, 200);
    let db = node.a.open().await.unwrap();
    let bounds = Bounds { read_only: true, time_ms: 1000, answer_bytes: 32 << 20, truncate: false };
    let mut said = vec![];
    for between in [false, true] {
        let mut ws = socket(at).await;
        let step = |sql: &str| json!({ "stmt": { "sql": sql } });
        ask(&mut ws, 2, json!({ "type": "open_cursor", "stream_id": 1, "cursor_id": 1, "batch": { "steps": [step("INSERT INTO t VALUES (1)"), step("SELECT 1")] } })).await;
        // (The INSERT's beginning and end.)
        ask(&mut ws, 3, json!({ "type": "fetch_cursor", "cursor_id": 1, "max_count": 2 })).await;
        if between {
            println!("cursor: something else: {}", ask(&mut ws, 4, json!({ "type": "execute", "stream_id": 1, "stmt": { "sql": "SELECT 2" } })).await["error"]["code"]);
        }
        // Now there is no room for any answer of the database: its clients haven't read theirs.
        let mut held = vec![];
        while let Ok(a) = db.connect().await.unwrap().execute(Sql::new("SELECT randomblob(30000)", vec![]), bounds).await {
            held.push(a);
        }
        let a = ask(&mut ws, 5, json!({ "type": "fetch_cursor", "cursor_id": 1, "max_count": 10 })).await;
        println!("cursor: {} answers are held; with something in between: {between}: {}", held.len(), a["response"]["entries"]);
        said.push(a.to_string().contains("busy"));
        drop(held);
    }
    println!("cursor: said busy: {said:?}");
    assert!(!said.contains(&true));
}

/// C. `Intake::enter`: half a body is given up in time, also if it announced more than the route takes.
#[tokio::test(flavor = "multi_thread")]
async fn a_body_that_announces_too_much_is_given_up_too() {
    let (node, _at) = common::start(|c| c.body_time = Duration::from_secs(1)).await;
    let intake = node.intake.get().unwrap().clone();
    let app = axum::Router::new().fallback(move |req: axum::extract::Request| {
        let intake = intake.clone();
        async move {
            // (A route that takes 1 MB, and asks for the whole body.)
            let run = |req: axum::extract::Request| async move { axum::body::to_bytes(req.into_body(), 1 << 20).await.map(|b| b.len().to_string()).unwrap_or("too large".into()).into_response() };
            intake.enter(&Who::new("a", "a"), 1 << 20, req, run).await
        }
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let to = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await });
    let mut said = vec![];
    for length in [1_000_000, 1_100_000] {
        let mut s = tokio::net::TcpStream::connect(to).await.unwrap();
        s.write_all(format!("POST /query HTTP/1.1\r\nhost: x\r\ncontent-length: {length}\r\n\r\n").as_bytes()).await.unwrap();
        s.write_all(&vec![b' '; 900_000]).await.unwrap();
        let mut some = [0; 100];
        let n = tokio::time::timeout(Duration::from_secs(5), s.read(&mut some)).await.map(|n| String::from_utf8_lossy(&some[..n.unwrap_or(0)]).lines().next().unwrap_or("").to_string());
        println!("enter: 900 KB of {length} bytes: {n:?}");
        said.push(n.is_ok());
    }
    assert_eq!(said, [true, true]);
}

/// D. (Held up?) Many sockets end at once, by us and by their clients: nothing stays behind.
#[tokio::test(flavor = "multi_thread")]
async fn sockets_that_end_leave_nothing() {
    let (node, at) = common::start(|_| {}).await;
    assert_eq!(post(at, "/query", json!({ "sql": "CREATE TABLE t(n)" })).await.0, 200);
    for i in 0..30 {
        let mut ws = socket(at).await;
        ws.send(Message::text(json!({ "type": "request", "request_id": 2, "request": { "type": "execute", "stream_id": 1, "stmt": { "sql": "INSERT INTO t VALUES (1)" } } }).to_string())).await.unwrap();
        match i % 3 {
            0 => drop(ws),
            1 => {
                ws.send(Message::text("nonsense")).await.unwrap();
                let mut heard = vec![];
                while let Ok(Some(Ok(m))) = tokio::time::timeout(Duration::from_secs(10), ws.next()).await {
                    heard.push(m);
                }
                // (Done, or it says that it wasn't.)
                assert!(["response_ok", "this wasn't run"].iter().any(|s| heard[0].to_text().unwrap().contains(s)) && heard[1].is_close(), "{heard:?}");
            }
            _ => ws.close(None).await.unwrap(),
        }
    }
    let _ = execute;
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while node.pool.memory().held() > 0 || node.a.awake().await || node.pool.running() > 0 {
        assert!(std::time::Instant::now() < until, "{} bytes, {} processes", node.pool.memory().held(), node.pool.running());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let _ = node.a.read.load(Relaxed);
}
