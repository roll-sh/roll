//! rv-worker's second review: each test says what should hold, and fails where it doesn't. (The first review's are in `bounds.rs`.)

mod common;
#[path = "../../sqlite-worker/tests/common/mod.rs"]
mod storage;

use futures::{SinkExt, StreamExt};
use serde_json::{Value as J, json};
use sqlite_server::*;
use sqlite_worker::{Db, Pool, Program, Share, Who};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

sqlite_worker::test_worker!();

async fn post(at: SocketAddr, path: &str, token: &str, body: J) -> (u16, J) {
    let r = reqwest::Client::new().post(format!("http://{at}{path}")).bearer_auth(token).body(body.to_string()).send().await.unwrap();
    let status = r.status().as_u16();
    (status, serde_json::from_slice(&r.bytes().await.unwrap()).unwrap_or(J::Null))
}

fn execute(sql: &str) -> J {
    json!({ "type": "execute", "stmt": { "sql": sql } })
}

/// A. Nothing is said to be done that isn't stored, also on the second connection of a stream.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_streams_next_connection_answers_is_stored() {
    let (node, at) = common::start(|c| c.answer_bytes = 64 << 10).await;
    assert_eq!(post(at, "/query", "full", json!({ "sql": "CREATE TABLE t(n)" })).await.0, 200);
    let before = node.a.store.snapshot().unwrap().version();
    node.bucket.faults.lock().refused = 1.0;
    // (A batch whose answer is too large gives its connection back. The INSERT has another.)
    let steps = vec![json!({ "stmt": { "sql": "SELECT 1" } }); 1000];
    let (status, a) = post(at, "/v3/pipeline", "full", json!({ "baton": null, "requests": [{ "type": "batch", "batch": { "steps": steps } }, execute("INSERT INTO t VALUES (1)")] })).await;
    let stored = node.a.store.snapshot().unwrap().version() > before;
    println!("settle: {status}, the batch: {}, the insert: {}, stored: {stored}", a["results"][0]["error"]["code"], a["results"][1]["type"]);
    assert!(stored || a["results"][1]["type"] != "ok", "acknowledged, and not in object storage");
}

/// Databases of several owners: the token is the database, and its first letter the owner.
struct Many(HashMap<String, Arc<Db>>);
struct One(String, Arc<Db>);

#[async_trait::async_trait]
impl Databases for Many {
    async fn find(&self, _: Option<&str>, token: Option<&str>) -> Result<Caller, Refused> {
        let id = token.ok_or_else(Refused::unauthorized)?;
        let db = self.0.get(id).ok_or_else(Refused::unauthorized)?;
        Ok(Caller { database: Arc::new(One(id.into(), db.clone())), read_only: false })
    }
}

#[async_trait::async_trait]
impl Database for One {
    fn id(&self) -> &str {
        &self.0
    }
    fn owner(&self) -> &str {
        &self.0[..1]
    }
    async fn open(&self) -> Result<Arc<Db>, Refused> {
        Ok(self.1.clone())
    }
}

/// B. Two owners can't take what a third needs. (The shares are the default ones, 64 times smaller.)
#[tokio::test(flavor = "multi_thread")]
async fn two_owners_leave_room_for_a_third() {
    let mut worker = sqlite_worker::Config::new(Program::test());
    worker.warm = Duration::ZERO;
    let small = |n: usize| n / 64;
    worker.memory = Share { node: small(worker.memory.node), owner: small(worker.memory.owner), database: small(worker.memory.database) };
    let share = worker.memory;
    let pool = Pool::new(worker);
    let store = storage::node(&storage::new_bucket(Duration::ZERO)).await;
    let mut all = HashMap::new();
    for id in ["x1", "x2", "y1", "y2", "v1"] {
        let db = Db::open_of(&pool, Who::new(&id[..1], id), storage::create(&store, &format!("sqlite/{id}")).await, |_| {}).unwrap();
        all.insert(id.to_string(), db);
    }
    let router = Server::new(Arc::new(Many(all)), &pool, Config::default()).router();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await });
    assert_eq!(post(at, "/query", "v1", json!({ "sql": "SELECT 1" })).await.0, 200);

    // Each of the four databases has one socket with a message that isn't whole yet.
    let mut held = vec![];
    for id in ["x1", "x2", "y1", "y2"] {
        let mut s = tokio::net::TcpStream::connect(at).await.unwrap();
        s.write_all(b"GET / HTTP/1.1\r\nhost: x\r\nupgrade: websocket\r\nconnection: Upgrade\r\nsec-websocket-version: 13\r\nsec-websocket-protocol: hrana3\r\nsec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n").await.unwrap();
        let hello = format!(r#"{{"type":"hello","jwt":"{id}"}}"#);
        let mut frames = vec![0x81, 0x80 | hello.len() as u8, 0, 0, 0, 0];
        frames.extend(hello.as_bytes());
        s.write_all(&frames).await.unwrap();
        let mut some = [0; 2000];
        let mut heard = vec![];
        while !String::from_utf8_lossy(&heard).contains("hello_ok") {
            let n = s.read(&mut some).await.unwrap();
            heard.extend(&some[..n]);
        }
        // (4 KB of its share count for the socket itself.)
        let half = share.database - (4 << 10) - 1000;
        let mut frame = vec![0x81, 0x80 | 127];
        frame.extend((30u64 << 20).to_be_bytes());
        frame.extend([0; 4]);
        frame.extend(vec![b' '; half]);
        s.write_all(&frame).await.unwrap();
        held.push(s);
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    println!("owners: two of them hold {} of {} KB", pool.memory().held() >> 10, share.node >> 10);
    let (status, e) = post(at, "/query", "v1", json!({ "sql": "SELECT 1" })).await;
    println!("owners: a third's SELECT 1: {status} {e}");
    drop(held);
    assert_eq!(status, 200);
}

/// C. SQLite's process has a share for each connection of a WebSocket that only listens: nothing is lost by it. (Held up.)
#[tokio::test(flavor = "multi_thread")]
async fn a_quiet_socket_holds_little() {
    let (node, at) = common::start(|_| {}).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{at}/")).await.unwrap();
    ws.send(tokio_tungstenite::tungstenite::Message::text(r#"{"type":"hello","jwt":"full"}"#)).await.unwrap();
    ws.next().await.unwrap().unwrap();
    assert!(node.pool.memory().held() <= 4 << 10);
    drop(ws);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(node.pool.memory().held(), 0);
}
