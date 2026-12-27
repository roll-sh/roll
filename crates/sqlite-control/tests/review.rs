//! rv-worker's last look at roll sqlite as a whole: says what should hold, and fails where it doesn't.

mod common;

sqlite_worker::test_worker!();

use common::{Node, Shared};
use futures::{SinkExt, StreamExt};
use roll_cluster::{Cluster, ClusterConfig, Memory, MemoryStore};
use serde_json::{Value, json};
use sqlite_control::{Address, PRODUCT, Sqlite};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tenant_control::{Catalog, Payer, Settings};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const DOMAIN: &str = "sqlite.r1.roll.test";

/// A node as behind the edge: each database at a host of its own.
async fn behind_the_edge(dir: &std::path::Path, name: &str) -> (Arc<Sqlite>, SocketAddr) {
    let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.join("sqlite.db")), name).unwrap();
    let catalog = Catalog::open(db, PRODUCT).unwrap();
    let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(dir.join("objects"))).unwrap();
    let store = sqlite_store::Store::start(tenant_log::Log::start("n", objects, Default::default()).await.unwrap(), Default::default()).unwrap();
    let worker = sqlite_worker::Config::new(sqlite_worker::Program::test());
    let s = Sqlite::new(catalog, store, worker, sqlite_control::engine::IDLE, "r1", Address::Domain(DOMAIN.into())).unwrap();
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    let router = sqlite_control::data::router(s.clone());
    tokio::spawn(async move { axum::serve(l, router).await });
    (s, at)
}

async fn query(at: SocketAddr, id: &str, token: &str, sql: &str) -> (u16, String) {
    let body = json!({ "sql": sql }).to_string();
    let mut c = TcpStream::connect(at).await.unwrap();
    c.write_all(format!("POST /query HTTP/1.1\r\nhost: {id}.{DOMAIN}\r\nauthorization: Bearer {token}\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
    let mut said = String::new();
    c.read_to_string(&mut said).await.unwrap();
    (said[9..12].parse().unwrap(), said.rsplit("\r\n\r\n").next().unwrap().to_string())
}

/// A. Whoever knows only a database's address, which is no secret, can't keep its clients out.
#[tokio::test(flavor = "multi_thread")]
async fn a_stranger_takes_nothing_of_a_database() {
    let dir = tempfile::tempdir().unwrap();
    let (s, at) = behind_the_edge(dir.path(), "sqlite_stranger").await;
    let d = s.control.create(Settings { name: Some("shop".into()), ..Default::default() }).await.unwrap();
    let token = s.tokens().create(&d.id, Default::default()).unwrap().token;
    assert_eq!(query(at, &d.id, &token, "CREATE TABLE t (a)").await.0, 200);
    let mut kept = vec![];
    for with in ["", "connection: upgrade\r\nupgrade: websocket\r\n"] {
        let start = Instant::now();
        for _ in 0..200 {
            let mut c = TcpStream::connect(at).await.unwrap();
            c.write_all(format!("POST /query HTTP/1.1\r\nhost: {}.{DOMAIN}\r\n{with}content-length: 10\r\n\r\n{{", d.id).as_bytes()).await.unwrap();
            kept.push(c);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        let (status, said) = query(at, &d.id, &token, "SELECT count(*) FROM t").await;
        println!("strangers, upgrade: {}: after {:?} the owner hears {status} {said}", !with.is_empty(), start.elapsed());
        let mut some = [0; 200];
        let first = tokio::time::timeout(Duration::from_millis(200), kept.last_mut().unwrap().read(&mut some)).await.map(|n| String::from_utf8_lossy(&some[..n.unwrap_or(0)]).lines().next().unwrap_or("").to_string());
        println!("strangers, upgrade: {}: one of them hears {first:?}", !with.is_empty());
        assert_eq!(status, 200, "with nothing but its address: {said}");
        kept.clear();
    }
}

/// B. An account that changes its plan has the new part of the node, also for a database that is never idle.
#[tokio::test(flavor = "multi_thread")]
async fn a_busy_database_gets_its_new_plan() {
    let shared = Shared::new("sqlite_plan");
    let n = shared.node("n").await;
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = asked.clone();
    n.sqlite.control.paid_by(Box::new(move |_| {
        count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(Some(Payer { account: "a".into(), percent: 25 }))
    }));
    let d = n.sqlite.control.create(Settings { name: Some("a".into()), ..Default::default() }).await.unwrap();
    let token = n.sqlite.tokens().create(&d.id, Default::default()).unwrap().token;
    assert_eq!(n.data(&token, "SELECT 1").await.0, 200);
    let before = asked.load(std::sync::atomic::Ordering::Relaxed);
    let until = Instant::now() + Duration::from_secs(70);
    while Instant::now() < until {
        assert_eq!(n.data(&token, "SELECT 1").await.0, 200);
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let after = asked.load(std::sync::atomic::Ordering::Relaxed);
    println!("plan: asked who pays {before} times, and in 70 s of use {} times more", after - before);
    assert!(after > before, "nobody asks again while it's in use");
}

async fn join(shared: &Shared, store: &MemoryStore, name: &'static str) -> (Node, Arc<Cluster>, SocketAddr) {
    let node = shared.node_with(name, Duration::from_millis(500)).await;
    let internal = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", internal.local_addr().unwrap());
    let backend = Box::new(Memory::new(store.clone()));
    let cluster = tokio::task::spawn_blocking(move || Cluster::join(backend, ClusterConfig::for_tests(name, url, b"sqlite cluster test secret".to_vec()))).await.unwrap().unwrap();
    node.sqlite.control.join(cluster.clone());
    let forwarded = sqlite_control::data::internal_router(node.sqlite.clone());
    tokio::spawn(async move { axum::serve(internal, forwarded).await });
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    let router = sqlite_control::data::router(node.sqlite.clone());
    tokio::spawn(async move { axum::serve(l, router).await });
    (node, cluster, at)
}

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

/// A WebSocket on which one statement was answered.
async fn greeted(at: SocketAddr, token: &str) -> Ws {
    let mut r = format!("ws://{at}/").into_client_request().unwrap();
    r.headers_mut().insert("sec-websocket-protocol", "hrana3".parse().unwrap());
    r.headers_mut().insert("authorization", format!("Bearer {token}").parse().unwrap());
    let mut ws = tokio_tungstenite::connect_async(r).await.unwrap().0;
    let on = |id: i32, r: Value| Message::text(json!({ "type": "request", "request_id": id, "request": r }).to_string());
    let sql = |id: i32, stream: i32| on(id, json!({ "type": "execute", "stream_id": stream, "stmt": { "sql": "SELECT 1" } }));
    ws.send(Message::text(json!({ "type": "hello", "jwt": token }).to_string())).await.unwrap();
    ws.send(on(1, json!({ "type": "open_stream", "stream_id": 1 }))).await.unwrap();
    ws.send(sql(2, 1)).await.unwrap();
    for _ in 0..3 {
        assert!(ws.next().await.unwrap().unwrap().to_text().unwrap().contains("ok"));
    }
    ws
}

/// C. A WebSocket that was silent while its database went to another node goes on, or is closed so that its client connects again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_silent_socket_finds_its_database_again() {
    let (shared, store) = (Shared::new("sqlite_silent"), MemoryStore::new());
    let (a, cluster_a, at) = join(&shared, &store, "node-a").await;
    let mut sockets = vec![];
    for _ in 0..8 {
        let d = a.sqlite.control.create(Settings { name: Some("d".into()), ..Default::default() }).await.unwrap();
        let token = a.sqlite.tokens().create(&d.id, Default::default()).unwrap().token;
        sockets.push((d.id, token.clone(), greeted(at, &token).await));
    }
    // A node joins, which some of them belong on from now on.
    let (b, cluster_b, _) = join(&shared, &store, "node-b").await;
    let until = Instant::now() + Duration::from_secs(10);
    let (id, token, mut ws) = loop {
        let theirs = sockets.iter().position(|(id, ..)| cluster_a.preferred(&tenant_control::lease_key(PRODUCT, id)).is_some_and(|n| n.id == "node-b"));
        if let Some(i) = theirs {
            break sockets.swap_remove(i);
        }
        assert!(Instant::now() < until, "none of 8 belongs on the new node");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let key = tenant_control::lease_key(PRODUCT, &id);
    let on = |id: i32, r: Value| Message::text(json!({ "type": "request", "request_id": id, "request": r }).to_string());
    let sql = |id: i32, stream: i32| on(id, json!({ "type": "execute", "stream_id": stream, "stmt": { "sql": "SELECT 1" } }));
    // It says nothing until the database sleeps, and its lease is given back. The next request comes in at the other node.
    let asleep = async {
        while a.sqlite.engine.open_now() > 0 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(40), asleep).await.expect("it sleeps");
    let until = Instant::now() + Duration::from_secs(10);
    while !(cluster_a.release_if_idle(&key, Duration::ZERO, || true) || !cluster_a.owns(&key)) && Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    while !cluster_b.owns(&key) && Instant::now() < until {
        let _ = cluster_b.acquire(&key);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(cluster_b.owns(&key));
    assert_eq!(b.data(&token, "SELECT 1").await.0, 200);
    assert!(b.sqlite.engine.open_now() > 0 && cluster_b.owns(&key) && !cluster_a.owns(&key), "it is served by the other node");
    let (mut said, mut good) = (vec![], false);
    for i in 0..8 {
        // (A new stream each time, as clients do after an error.)
        let _ = ws.send(on(10 + 2 * i, json!({ "type": "open_stream", "stream_id": 10 + i }))).await;
        let _ = ws.send(sql(11 + 2 * i, 10 + i)).await;
        while let Ok(Some(Ok(m))) = tokio::time::timeout(Duration::from_millis(700), ws.next()).await {
            good |= matches!(m, Message::Close(_)) || m.to_text().is_ok_and(|t| t.contains("\"execute\""));
            said.push(m.to_text().unwrap_or("?").to_string());
        }
        assert_eq!(b.data(&token, "SELECT 1").await.0, 200, "the database is there all the time");
    }
    println!("silent socket: {}", said.join("\nsilent socket: "));
    assert!(good, "neither answered nor closed");
}

/// D. A client that says its token only in its first message, as libSQL's do, reaches its database through any node; with a wrong
/// token, or another database's, it reaches nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_socket_without_a_token_goes_through_any_node() {
    let (shared, store) = (Shared::new("sqlite_through"), MemoryStore::new());
    let mut nodes = vec![];
    for name in ["node-a", "node-b"] {
        let worker = sqlite_worker::Config::new(sqlite_worker::Program::test());
        let node = shared.node_at(name, sqlite_control::engine::IDLE, worker, Address::Domain(DOMAIN.into())).await;
        let internal = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", internal.local_addr().unwrap());
        let backend = Box::new(Memory::new(store.clone()));
        let cluster = tokio::task::spawn_blocking(move || Cluster::join(backend, ClusterConfig::for_tests(name, url, b"sqlite cluster test secret".to_vec()))).await.unwrap().unwrap();
        node.sqlite.control.join(cluster.clone());
        let forwarded = sqlite_control::data::internal_router(node.sqlite.clone());
        tokio::spawn(async move { axum::serve(internal, forwarded).await });
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = l.local_addr().unwrap();
        let router = sqlite_control::data::router(node.sqlite.clone());
        tokio::spawn(async move { axum::serve(l, router).await });
        nodes.push((node, cluster, at));
    }
    let mut made = vec![];
    for name in ["mine", "theirs"] {
        let d = nodes[0].0.sqlite.control.create(Settings { name: Some(name.into()), ..Default::default() }).await.unwrap();
        let token = nodes[0].0.sqlite.tokens().create(&d.id, Default::default()).unwrap().token;
        made.push((d.id, token));
    }
    let key = tenant_control::lease_key(PRODUCT, &made[0].0);
    assert_eq!(query(nodes[0].2, &made[0].0, &made[0].1, "SELECT 1").await.0, 200);
    let mut wrong = vec![];
    for (node, cluster, at) in &nodes {
        let _ = node;
        for (whose, token, good) in [("its own", &made[0].1, true), ("another database's", &made[1].1, false), ("a wrong", &"rlsq_wrong".to_string(), false)] {
            let mut r = format!("ws://{at}/").into_client_request().unwrap();
            r.headers_mut().insert("host", format!("{}.{DOMAIN}", made[0].0).parse().unwrap());
            r.headers_mut().insert("sec-websocket-protocol", "hrana3".parse().unwrap());
            let what = format!("at the owner: {}, {whose} token", cluster.owns(&key));
            let mut ws = match tokio_tungstenite::connect_async(r).await {
                Ok((ws, _)) => ws,
                Err(e) => {
                    println!("through: {what}: no socket: {e}");
                    wrong.push(what);
                    continue;
                }
            };
            let on = |id: i32, r: Value| Message::text(json!({ "type": "request", "request_id": id, "request": r }).to_string());
            let _ = ws.send(Message::text(json!({ "type": "hello", "jwt": token }).to_string())).await;
            let _ = ws.send(on(1, json!({ "type": "open_stream", "stream_id": 1 }))).await;
            let _ = ws.send(on(2, json!({ "type": "execute", "stream_id": 1, "stmt": { "sql": "SELECT 1" } }))).await;
            let mut said = vec![];
            while let Ok(Some(Ok(m))) = tokio::time::timeout(Duration::from_secs(2), ws.next()).await {
                said.push(m.to_text().unwrap_or("?").to_string());
            }
            let ran = said.iter().any(|m| m.contains("\"execute\""));
            println!("through: {what}: ran {ran}: {}", said.join(" ").chars().take(200).collect::<String>());
            if ran != good {
                wrong.push(what);
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:?}");
}
