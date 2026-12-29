//! Whichever way a request comes in (this node's data API or another's, the control API), and whatever its client still reads when
//! its database's lease goes: each is held to the same places, bytes and time, and is told nothing of a database that isn't this
//! node's any more.

mod common;

sqlite_worker::test_worker!();

use common::{Node, Shared};
use futures::{SinkExt, StreamExt};
use roll_cluster::{Cluster, ClusterConfig, Memory, MemoryStore};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

/// A node of a cluster, with a port for its data API and one for the control API.
struct Served {
    node: Node,
    cluster: Arc<Cluster>,
    data: SocketAddr,
    api: SocketAddr,
}

async fn serve(router: axum::Router) -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, router).await });
    at
}

async fn join(shared: &Shared, store: &MemoryStore, name: &'static str) -> Served {
    join_at(shared, store, name, sqlite_control::Address::Shared("http://127.0.0.1:1".into())).await
}

async fn join_at(shared: &Shared, store: &MemoryStore, name: &'static str, address: sqlite_control::Address) -> Served {
    // (16 MB for what a database's clients send: two of the largest bodies below.)
    let mut worker = sqlite_worker::Config::new(sqlite_worker::Program::test());
    (worker.memory.owner, worker.memory.database) = (32 << 20, 16 << 20);
    let node = shared.node_at(name, sqlite_control::engine::IDLE, worker, address).await;
    let internal = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", internal.local_addr().unwrap());
    let backend = Box::new(Memory::new(store.clone()));
    // (What the second node took isn't handed back in the middle of a test, though it belongs on the first.)
    // (And a machine that is busy for a second doesn't cost a node its leases: a test holds one for half a minute.)
    let (node_ttl, lease_ttl) = (Duration::from_secs(4), Duration::from_secs(6));
    let cfg = ClusterConfig { rebalance_every: Duration::from_secs(3600), node_ttl, lease_ttl, ..ClusterConfig::for_tests(name, url, b"sqlite cluster test secret".to_vec()) };
    let cluster = tokio::task::spawn_blocking(move || Cluster::join(backend, cfg)).await.unwrap().unwrap();
    node.sqlite.control.join(cluster.clone());
    let api = sqlite_control::api::router(node.sqlite.clone());
    let forwarded = api.clone().layer(axum::middleware::from_fn_with_state(cluster.clone(), roll_cluster::accept_forwarded)).merge(sqlite_control::data::internal_router(node.sqlite.clone()));
    tokio::spawn(async move { axum::serve(internal, forwarded).await });
    let (data, api) = (serve(sqlite_control::data::router(node.sqlite.clone())).await, serve(api).await);
    Served { node, cluster, data, api }
}

/// Until each knows of the other, every database belongs on it, and moves later.
async fn meet(a: &Served, b: &Served) {
    let both = async {
        while a.cluster.nodes().len() < 2 || b.cluster.nodes().len() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), both).await.expect("they find each other");
}

/// Two nodes, and a new database that is the first one's: its id and token.
async fn two(name: &str) -> (Served, Served, impl AsyncFn() -> (String, String), Shared) {
    let (shared, store) = (Shared::new(name), MemoryStore::new());
    let (a, b) = (join(&shared, &store, "node-a").await, join(&shared, &store, "node-b").await);
    meet(&a, &b).await;
    let (control, cluster) = (a.node.sqlite.clone(), a.cluster.clone());
    let make = async move || loop {
        let d = control.control.create(tenant_control::Settings { name: Some("d".into()), ..Default::default() }).await.unwrap();
        if cluster.preferred(&tenant_control::lease_key(sqlite_control::PRODUCT, &d.id)).is_some_and(|n| n.id == "node-a") {
            let token = control.tokens().create(&d.id, Default::default()).unwrap().token;
            return (d.id, token);
        }
    };
    (a, b, make, shared)
}

/// The head of a request whose body comes later. Its length is said, or not.
fn head(path: &str, token: &str, kind: &str, length: Option<usize>) -> String {
    let length = length.map_or("transfer-encoding: chunked".into(), |n| format!("content-length: {n}"));
    format!("POST {path} HTTP/1.1\r\nhost: x\r\nauthorization: Bearer {token}\r\ncontent-type: {kind}\r\nconnection: close\r\n{length}\r\n\r\n")
}

/// A piece of its body.
fn piece(of: &[u8], chunked: bool) -> Vec<u8> {
    if chunked { [format!("{:x}\r\n", of.len()).as_bytes(), of, b"\r\n"].concat() } else { of.to_vec() }
}

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

fn request(id: i32, r: Value) -> Message {
    Message::text(json!({ "type": "request", "request_id": id, "request": r }).to_string())
}

/// On the stream that `socket` opened.
fn statement(id: i32, sql: &str) -> Message {
    request(id, json!({ "type": "execute", "stream_id": 1, "stmt": { "sql": sql } }))
}

/// A WebSocket with a stream on which `sql` was answered.
async fn socket(at: SocketAddr, token: &str, sql: &str) -> Ws {
    let mut r = format!("ws://{at}/").into_client_request().unwrap();
    r.headers_mut().insert("sec-websocket-protocol", "hrana3".parse().unwrap());
    r.headers_mut().insert("authorization", format!("Bearer {token}").parse().unwrap());
    let mut ws = tokio_tungstenite::connect_async(r).await.unwrap().0;
    ws.send(Message::text(json!({ "type": "hello", "jwt": token }).to_string())).await.unwrap();
    ws.send(request(1, json!({ "type": "open_stream", "stream_id": 1 }))).await.unwrap();
    ws.send(statement(2, sql)).await.unwrap();
    for _ in 0..3 {
        let m = ws.next().await.unwrap().unwrap();
        assert!(m.to_text().unwrap().contains("ok"), "{m:?}");
    }
    ws
}

/// An answer, or nothing within `time`.
async fn answer(s: &mut TcpStream, time: Duration) -> Option<String> {
    let mut some = [0; 1000];
    let n = tokio::time::timeout(time, s.read(&mut some)).await.ok()?.unwrap_or(0);
    Some(String::from_utf8_lossy(&some[..n]).into_owned())
}

/// Bodies that stop halfway: together they have no more than a database's part of the node's memory, and each is given up after 30 s.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn half_a_body_is_counted_and_given_up_on_every_way_in() {
    let (a, b, make, _shared) = two("sqlite_ways").await;
    let mut ways = tokio::task::JoinSet::new();
    for (what, at, control) in [("the owner's data API", a.data, false), ("another node's data API", b.data, false), ("the owner's control API", a.api, true), ("another node's control API", b.api, true)] {
        for chunked in [false, true] {
            let (id, token) = make().await;
            ways.spawn(async move {
                let path = if control { format!("/v1/sqlite/databases/{id}/query") } else { "/query".into() };
                let mut halves = tokio::task::JoinSet::new();
                for _ in 0..3 {
                    let (head, half) = (head(&path, &token, "application/json", (!chunked).then_some(8_000_000)), piece(&vec![b' '; 7_500_000], chunked));
                    halves.spawn(async move {
                        let mut s = TcpStream::connect(at).await.unwrap();
                        let start = Instant::now();
                        s.write_all(head.as_bytes()).await.unwrap();
                        // (Refused in the middle of it, it isn't read any further.)
                        let _ = s.write_all(&half).await;
                        let said = answer(&mut s, Duration::from_secs(50)).await.expect("an answer");
                        (start.elapsed(), said)
                    });
                }
                let mut said = halves.join_all().await;
                said.sort();
                println!("{what}, chunked: {chunked}: {said:?}");
                let body_time = Duration::from_secs(30);
                let refused = said.iter().filter(|(after, said)| *after < body_time && (said.is_empty() || said.contains("503"))).count();
                let late = said.iter().filter(|(after, said)| *after >= body_time && said.contains("408")).count();
                assert_eq!(refused + late, 3, "{what}, chunked: {chunked}: each is refused or given up: {said:?}");
                // (One that doesn't say its length has room for half as much again as came, so that two may be too many.)
                assert!(refused == 1 || chunked && refused == 2, "{what}, chunked: {chunked}: three are too many: {said:?}");
            });
        }
    }
    while let Some(way) = ways.join_next().await {
        way.unwrap();
    }
}

/// An import has as long as an import takes, however short it is and whichever way it comes in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_import_is_waited_for_on_every_way_in() {
    let (a, b, make, _shared) = two("sqlite_slow").await;
    let mut ways = tokio::task::JoinSet::new();
    for (what, at, control) in [("the owner's data API", a.data, false), ("another node's data API", b.data, false), ("the owner's control API", a.api, true), ("another node's control API", b.api, true)] {
        for chunked in [false, true] {
            let (id, token) = make().await;
            let node = a.node.sqlite.clone();
            ways.spawn(async move {
                let path = if control { format!("/v1/sqlite/databases/{id}/import") } else { "/import".into() };
                let (first, last) = ("CREATE TABLE t (a); ", "INSERT INTO t VALUES (7);");
                let mut s = TcpStream::connect(at).await.unwrap();
                s.write_all(head(&path, &token, "application/sql", (!chunked).then_some(first.len() + last.len())).as_bytes()).await.unwrap();
                s.write_all(&piece(first.as_bytes(), chunked)).await.unwrap();
                assert_eq!(answer(&mut s, Duration::from_secs(33)).await, None, "{what}, chunked: {chunked}");
                s.write_all(&piece(last.as_bytes(), chunked)).await.unwrap();
                if chunked {
                    s.write_all(b"0\r\n\r\n").await.unwrap();
                }
                let said = answer(&mut s, Duration::from_secs(20)).await;
                assert!(said.as_ref().is_some_and(|s| s.contains("200")), "{what}, chunked: {chunked}: {said:?}");
                let there = Node { sqlite: node }.data(&token, "SELECT a FROM t").await.1;
                assert_eq!(there["results"][0]["rows"], json!([[7]]), "{what}, chunked: {chunked}");
            });
        }
    }
    while let Some(way) = ways.join_next().await {
        way.unwrap();
    }
}

/// Whoever knows only a database's address, which is no secret, takes nothing that its clients need: neither with bodies that never
/// come, nor with WebSockets that don't say who they are.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stranger_takes_nothing_of_a_database() {
    let shared = Shared::new("sqlite_stranger");
    let address = sqlite_control::Address::Domain("sqlite.r1.roll.test".into());
    let node = shared.node_at("n", sqlite_control::engine::IDLE, sqlite_worker::Config::new(sqlite_worker::Program::test()), address).await;
    let d = node.sqlite.control.create(tenant_control::Settings { name: Some("shop".into()), ..Default::default() }).await.unwrap();
    let token = node.sqlite.tokens().create(&d.id, Default::default()).unwrap().token;
    let at = serve(sqlite_control::data::router(node.sqlite.clone())).await;
    let host = format!("host: {}.sqlite.r1.roll.test\r\n", d.id);
    let socket = "connection: upgrade\r\nupgrade: websocket\r\nsec-websocket-version: 13\r\nsec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\n";
    for (what, asks, said) in [
        ("a body", format!("POST /query HTTP/1.1\r\n{host}content-length: 10\r\n\r\n{{"), "401"),
        ("a body, as a WebSocket", format!("POST /query HTTP/1.1\r\n{host}{socket}content-length: 10\r\n\r\n{{"), "401"),
        ("a WebSocket with a body", format!("GET / HTTP/1.1\r\n{host}{socket}content-length: 10\r\n\r\n{{"), "401"),
        ("a WebSocket elsewhere", format!("GET /dump HTTP/1.1\r\n{host}{socket}\r\n"), "401"),
        ("a WebSocket", format!("GET / HTTP/1.1\r\n{host}{socket}\r\n"), "101"),
    ] {
        let mut kept = vec![];
        for _ in 0..200 {
            let mut s = TcpStream::connect(at).await.unwrap();
            s.write_all(asks.as_bytes()).await.unwrap();
            kept.push(s);
        }
        for s in &mut kept {
            let answer = answer(s, Duration::from_secs(5)).await;
            assert!(answer.as_ref().is_some_and(|a| a.starts_with(&format!("HTTP/1.1 {said}"))), "{what}: {answer:?}");
        }
        let body = r#"{"sql":"SELECT 1"}"#;
        let mut owner = TcpStream::connect(at).await.unwrap();
        owner.write_all(format!("POST /query HTTP/1.1\r\n{host}authorization: Bearer {token}\r\ncontent-length: {}\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        let heard = answer(&mut owner, Duration::from_secs(10)).await;
        assert!(heard.as_ref().is_some_and(|a| a.starts_with("HTTP/1.1 200")), "after 200 times {what} the owner hears {heard:?}");
    }
}

/// A client that says its token only in its first message, as libSQL's own do, reaches its database through any node; with a wrong
/// token, or another database's, it reaches nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_socket_without_a_token_goes_through_any_node() {
    let (shared, store) = (Shared::new("sqlite_through"), MemoryStore::new());
    let address = sqlite_control::Address::Domain("sqlite.r1.roll.test".into());
    let (a, b) = (join_at(&shared, &store, "node-a", address.clone()).await, join_at(&shared, &store, "node-b", address).await);
    meet(&a, &b).await;
    let made = async |name: &str| {
        let d = a.node.sqlite.control.create(tenant_control::Settings { name: Some(name.into()), ..Default::default() }).await.unwrap();
        let token = a.node.sqlite.tokens().create(&d.id, Default::default()).unwrap().token;
        (d.id, token)
    };
    let ((id, mine), (_, theirs)) = (made("mine").await, made("theirs").await);
    let key = tenant_control::lease_key(sqlite_control::PRODUCT, &id);
    let mut owners = 0;
    for node in [&a, &b, &a] {
        for (whose, token, good) in [("its own", &*mine, true), ("another database's", &*theirs, false), ("a wrong", "rlsq_wrong", false)] {
            let mut r = format!("ws://{}/", node.data).into_client_request().unwrap();
            r.headers_mut().insert("host", format!("{id}.sqlite.r1.roll.test").parse().unwrap());
            r.headers_mut().insert("sec-websocket-protocol", "hrana3".parse().unwrap());
            let mut ws = tokio_tungstenite::connect_async(r).await.unwrap().0;
            for m in [Message::text(json!({ "type": "hello", "jwt": token }).to_string()), request(1, json!({ "type": "open_stream", "stream_id": 1 })), statement(2, "SELECT 1")] {
                // (Refused, it may be closed before all is said.)
                let _ = ws.send(m).await;
            }
            let (mut said, mut ran) = (vec![], false);
            while !ran && let Some(Ok(m)) = tokio::time::timeout(Duration::from_secs(20), ws.next()).await.expect("an answer, or the end") {
                ran = m.to_text().is_ok_and(|t| t.contains("\"execute\""));
                said.push(m);
            }
            assert_eq!(ran, good, "at the owner: {}, {whose} token: {said:?}", node.cluster.owns(&key));
        }
        owners += node.cluster.owns(&key) as u8;
    }
    assert!((1..=2).contains(&owners), "through the owner and through the other");
}

/// A WebSocket that said nothing for so long that its database went to another node is closed when it asks for something, so that
/// its client connects there. (Here it would only ever hear that the database is busy.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_silent_socket_is_sent_to_its_database() {
    let (a, b, make, _shared) = two("sqlite_silent").await;
    let (id, token) = make().await;
    let key = tenant_control::lease_key(sqlite_control::PRODUCT, &id);
    let mut ws = socket(a.data, &token, "SELECT 1").await;
    // Its stream gives its connection back, the database sleeps, and its lease goes; then the other node has it.
    let asleep = async {
        while a.node.sqlite.engine.open_now() > 0 || !(a.cluster.release_if_idle(&key, Duration::ZERO, || true) || !a.cluster.owns(&key)) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(60), asleep).await.expect("it sleeps");
    let theirs = async {
        while !b.cluster.owns(&key) {
            let _ = b.cluster.acquire(&key);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), theirs).await.expect("the other node takes it");
    assert_eq!(b.node.data(&token, "SELECT 1").await.0, 200);
    ws.send(statement(3, "SELECT 1")).await.unwrap();
    let mut said = vec![];
    while let Ok(Some(Ok(m))) = tokio::time::timeout(Duration::from_secs(20), ws.next()).await {
        said.push(m);
    }
    assert!(said[0].to_text().is_ok_and(|t| t.contains("response_error") && t.contains("busy")), "nothing ran: {said:?}");
    assert!(matches!(said.last(), Some(Message::Close(Some(c))) if u16::from(c.code) == 1012), "{said:?}");
}

/// Notes when the lease of `key` went, by the node's own look at it (in a thread of its own: tests keep the others busy).
fn ending(cluster: &Arc<Cluster>, key: &str) -> tokio::task::JoinHandle<Instant> {
    let (cluster, key) = (cluster.clone(), key.to_string());
    tokio::task::spawn_blocking(move || {
        while cluster.owns(&key) {
            std::thread::sleep(Duration::from_micros(200));
        }
        Instant::now()
    })
}

/// What comes on `ws` until it ends, and when.
fn listen(mut ws: impl futures::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin + Send + 'static) -> tokio::task::JoinHandle<Vec<(Instant, Message)>> {
    tokio::spawn(async move {
        let mut said = vec![];
        while let Ok(Some(Ok(m))) = tokio::time::timeout(Duration::from_secs(40), ws.next()).await {
            said.push((Instant::now(), m));
        }
        said
    })
}

/// The lease runs out while clients still read: nobody tells this node, it can't reach the others. Neither what a cursor still has
/// to say, nor the next answer on a WebSocket, is told as if it were true.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_is_told_once_the_lease_ran_out() {
    let (a, _b, make, _shared) = two("sqlite_ran_out").await;
    let (id, token) = make().await;
    let key = tenant_control::lease_key(sqlite_control::PRODUCT, &id);
    assert_eq!(a.node.data(&token, "CREATE TABLE t (a)").await.0, 200);
    let counts = |to: u64| format!("WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < {to}) SELECT count(*) FROM s");
    // (The fastest of three: one that other tests held up would make the statement below end before the lease does.)
    let mut million = f64::MAX;
    for _ in 0..3 {
        let began = Instant::now();
        assert_eq!(a.node.data(&token, &counts(1_000_000)).await.0, 200);
        million = million.min(began.elapsed().as_secs_f64());
    }
    let n = (1_000_000.0 * 12.0 / million) as u64;
    let mut ws = socket(a.data, &token, "SELECT count(*) FROM t").await;
    // A cursor whose client has read a little of it. (Large rows: most of them are read after that.)
    let rows = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 60) SELECT zeroblob(1000000) FROM s";
    let body = json!({ "baton": null, "batch": { "steps": [{ "stmt": { "sql": rows } }] } }).to_string();
    let mut cursor = TcpStream::connect(a.data).await.unwrap();
    cursor.write_all(head("/v3/cursor", &token, "application/json", Some(body.len())).as_bytes()).await.unwrap();
    cursor.write_all(body.as_bytes()).await.unwrap();
    let mut heard = vec![0; 100_000];
    cursor.read_exact(&mut heard).await.unwrap();
    // A statement that ends some seconds after the lease, which has 6 s at most, on a machine of whatever speed. (30 s, and it's stopped.)
    ws.send(statement(3, &counts(n))).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let said = listen(ws);

    a.cluster.fault_db(true);
    let gone = tokio::time::timeout(Duration::from_secs(10), ending(&a.cluster, &key)).await.unwrap().unwrap();

    let _ = tokio::time::timeout(Duration::from_secs(20), cursor.read_to_end(&mut heard)).await.expect("the cursor ends");
    let heard = String::from_utf8_lossy(&heard);
    let end = &heard[heard.len().saturating_sub(400)..];
    println!("cursor: {} MB, then {end}", heard.len() >> 20);
    assert!(!heard.contains("step_end"), "{end}");
    let said = said.await.unwrap();
    let said: Vec<_> = said.iter().map(|(at, m)| (at.saturating_duration_since(gone), m)).collect();
    println!("socket, by when after the lease went: {said:?}");
    assert!(!said.iter().any(|(_, m)| m.to_text().is_ok_and(|t| t.contains("response_ok"))), "{said:?}");
    assert!(said.iter().any(|(_, m)| matches!(m, Message::Close(Some(c)) if u16::from(c.code) == 1012)), "{said:?}");
}

/// A node stands still as a whole, also what ends its leases, and another has its database meanwhile. When it goes on, a
/// client whose WebSocket stayed there asks before anything tells the node: it hears nothing of what the database was.
#[cfg(debug_assertions)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_that_wakes_up_tells_nothing_of_before() {
    let (a, b, make, _shared) = two("sqlite_wakes_up").await;
    let (id, token) = make().await;
    let key = tenant_control::lease_key(sqlite_control::PRODUCT, &id);
    assert_eq!(a.node.data(&token, "CREATE TABLE t (a)").await.0, 200);
    // (Its transaction keeps the connection it has, and reads nothing yet.)
    let mut ws = socket(a.data, &token, "BEGIN").await;
    a.cluster.fault_suspend(true);
    let theirs = async {
        while !b.cluster.owns(&key) {
            let _ = b.cluster.acquire(&key);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), theirs).await.expect("the other node takes it");
    assert_eq!(b.node.data(&token, "INSERT INTO t VALUES (1)").await.0, 200);
    assert!(tenant_control::Engine::is_open(&*a.node.sqlite.engine, &id), "something told the node, and this shows nothing");
    ws.send(statement(3, "SELECT count(*) FROM t")).await.unwrap();
    let said: Vec<_> = listen(ws).await.unwrap().into_iter().map(|(_, m)| m).collect();
    assert!(said[0].to_text().is_ok_and(|t| t.contains("response_error") && t.contains("uncertain")), "{said:?}");
    assert!(matches!(said.last(), Some(Message::Close(Some(c))) if u16::from(c.code) == 1012), "{said:?}");
    a.cluster.fault_suspend(false);
}
