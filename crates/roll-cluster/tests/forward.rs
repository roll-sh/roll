//! Forwarding end to end, with real axum servers on random ports: methods, headers, queries,
//! large streamed bodies, streamed responses, retry after Unavailable, the hop limit, and
//! signature checks.

mod common;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use roll_cluster::{Cluster, ClusterConfig, Forwarded, Guard, Indexing, MAX_HOPS, Node, accept_forwarded, hops, unavailable};
use common::*;
use futures::StreamExt;
use roll_crypto::hmac::{Hmac, Mac};
use http_body_util::BodyExt;
use roll_crypto::sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

struct TestNode {
    cluster: Arc<Cluster>,
    addr: SocketAddr,
    flaky: Arc<AtomicUsize>,
    loops: Arc<AtomicUsize>,
    peer: Arc<OnceLock<Node>>,
}

impl TestNode {
    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }
}

#[derive(Clone)]
struct AppState {
    cluster: Arc<Cluster>,
    flaky: Arc<AtomicUsize>,
    loops: Arc<AtomicUsize>,
    peer: Arc<OnceLock<Node>>,
}

async fn routed(State(s): State<AppState>, Path((key, _rest)): Path<(String, String)>, req: Request) -> Response {
    let st = s.clone();
    s.cluster.dispatch(&key, req, move |req, guard| handle(st, req, guard)).await
}

/// The application, run where the key lives.
async fn handle(s: AppState, req: Request, guard: Guard) -> Response {
    let me = s.cluster.node_id().to_string();
    let path = req.uri().path().to_string();
    let mut resp = if path.ends_with("/echo") {
        let fwd = req.extensions().get::<Forwarded>().cloned();
        let mut lines = vec![
            format!("node={me}"),
            format!("epoch={}", guard.epoch()),
            format!("method={}", req.method()),
            format!("pq={}", req.uri().path_and_query().unwrap()),
            format!("from={}", fwd.as_ref().map_or("-".into(), |f| f.node.clone())),
            format!("hops={}", fwd.as_ref().map_or(0, |f| f.hops)),
            format!("client={}", fwd.as_ref().and_then(|f| f.client.clone()).unwrap_or("-".into())),
            format!("signed={}", req.headers().keys().filter(|k| k.as_str().starts_with("x-roll-code-")).map(|k| k.as_str()).collect::<Vec<_>>().join(",")),
        ];
        for h in ["x-custom", "x-drop", "host", "transfer-encoding", "content-length"] {
            let v: Vec<&str> = req.headers().get_all(h).iter().map(|v| v.to_str().unwrap()).collect();
            lines.push(format!("{h}={}", v.join(",")));
        }
        let body = req.into_body().collect().await.unwrap().to_bytes();
        lines.push(format!("body={}", String::from_utf8_lossy(&body)));
        lines.join("\n").into_response()
    } else if path.ends_with("/upload") {
        // Read it all, then send it back: both directions stream through the forwarder.
        let body = req.into_body().collect().await.unwrap().to_bytes();
        Response::new(Body::from(body))
    } else if path.ends_with("/events") {
        let stream = futures::stream::unfold(0, |i| async move {
            if i == 5 {
                return None;
            }
            if i > 0 {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            Some((Ok::<_, std::convert::Infallible>(Bytes::from(format!("data: {i}\n\n"))), i + 1))
        });
        let mut r = Response::new(Body::from_stream(stream));
        r.headers_mut().insert("content-type", HeaderValue::from_static("text/event-stream"));
        r
    } else if path.ends_with("/tail") {
        // It goes on for good, and has nothing to say for now.
        let stream = futures::stream::iter([Ok::<_, std::convert::Infallible>(Bytes::from("first"))]).chain(futures::stream::pending());
        Response::new(Body::from_stream(stream))
    } else if path.ends_with("/waits") {
        // Only a answers.
        if me != "a" {
            std::future::pending::<()>().await;
        }
        "answered".into_response()
    } else if path.ends_with("/ws") {
        // An upgrade (a WebSocket, or any protocol): switch, then echo every byte back.
        let mut req = req;
        let on = hyper::upgrade::on(&mut req);
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let Ok(u) = on.await else { return };
            let mut io = hyper_util::rt::TokioIo::new(u);
            let mut buf = vec![0u8; 64 << 10];
            loop {
                match io.read(&mut buf).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => {
                        if io.write_all(&buf[..n]).await.is_err() {
                            return;
                        }
                    }
                }
            }
        });
        let mut r = Response::new(Body::empty());
        *r.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
        r.headers_mut().insert("upgrade", HeaderValue::from_static("echo"));
        r.headers_mut().insert("connection", HeaderValue::from_static("upgrade"));
        r
    } else if path.ends_with("/dropfirst") {
        // The first one dies without an answer (its connection drops), as a node going away
        // mid-request or a pooled connection closing under it would.
        if s.flaky.fetch_add(1, Ordering::SeqCst) == 0 {
            panic!("dropping the connection on purpose");
        }
        "second time".into_response()
    } else if path.ends_with("/indexing") {
        let mut r = StatusCode::SERVICE_UNAVAILABLE.into_response();
        r.extensions_mut().insert(Indexing);
        r
    } else if path.ends_with("/like-indexing") {
        (StatusCode::SERVICE_UNAVAILABLE, [("x-roll-code-indexing", "1")]).into_response()
    } else if path.ends_with("/flaky") {
        // Read the body first, so a client still sending it sees the answer, not a broken pipe.
        let body = req.into_body().collect().await.unwrap().to_bytes();
        if s.flaky.fetch_add(1, Ordering::SeqCst) == 0 {
            return unavailable(Duration::from_millis(100));
        }
        format!("ok {} bytes", body.len()).into_response()
    } else {
        StatusCode::NOT_FOUND.into_response()
    };
    resp.headers_mut().insert("x-echo-node", HeaderValue::from_str(&me).unwrap());
    resp
}

/// Forwards everything to the peer node, whatever the key: a loop.
async fn looping(State(s): State<AppState>, req: Request) -> Response {
    s.loops.fetch_add(1, Ordering::SeqCst);
    let hops = hops(&req);
    let peer = s.peer.get().unwrap().clone();
    s.cluster.forward(&peer, req, hops).await
}

const OWN: &str = "/internal/own";

/// What nodes answer each other on the one that has the key: the first who is asked thinks that's the other.
async fn relay(State(s): State<AppState>, req: Request) -> Response {
    match hops(&req) {
        1 => s.cluster.forward(s.peer.get().unwrap(), req, 1).await,
        _ => "there".into_response(),
    }
}

/// Sends a client's request to what nodes answer each other, and says that it's the node's own.
async fn sends_on(State(s): State<AppState>, mut req: Request) -> Response {
    *req.uri_mut() = OWN.parse().unwrap();
    req.extensions_mut().remove::<axum::extract::OriginalUri>();
    req.extensions_mut().insert(roll_cluster::Own);
    s.cluster.forward(s.peer.get().unwrap(), req, 0).await
}

async fn start(env: &Env, id: &str) -> TestNode {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    start_at(env, id, listener, addr, |_| {}).await
}

/// A node behind something that can fall silent, like a machine that dies: it accepts nothing then, passes nothing on and closes
/// nothing.
async fn start_mutable(env: &Env, id: &str) -> (TestNode, tokio::sync::watch::Sender<bool>) {
    let (listener, door) = (tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap(), tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap());
    let (to, addr) = (listener.local_addr().unwrap(), door.local_addr().unwrap());
    let (silent, hears) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        let falls_silent = |mut hears: tokio::sync::watch::Receiver<bool>| async move {
            let _ = hears.wait_for(|silent| *silent).await;
        };
        loop {
            let mut from = tokio::select! {
                c = door.accept() => c.unwrap().0,
                () = falls_silent(hears.clone()) => return std::future::pending::<()>().await,
            };
            let silent = falls_silent(hears.clone());
            tokio::spawn(async move {
                let mut there = tokio::net::TcpStream::connect(to).await.unwrap();
                tokio::select! {
                    _ = tokio::io::copy_bidirectional(&mut from, &mut there) => {}
                    () = silent => std::future::pending().await,
                }
            });
        }
    });
    (start_at(env, id, listener, addr, |_| {}).await, silent)
}

/// `addr`: where it says it is.
async fn start_at(env: &Env, id: &str, listener: tokio::net::TcpListener, addr: SocketAddr, set: impl FnOnce(&mut ClusterConfig)) -> TestNode {
    let mut cfg = env.scaled(ClusterConfig::for_tests(id, format!("http://{addr}"), SECRET));
    set(&mut cfg);
    let backend = env.backend();
    let cluster = tokio::task::spawn_blocking(move || Cluster::join(backend, cfg).unwrap()).await.unwrap();
    let state = AppState { cluster: cluster.clone(), flaky: Arc::default(), loops: Arc::default(), peer: Arc::default() };
    let app = Router::new()
        .route("/r/{key}/{*rest}", any(routed))
        .route("/loop/{*rest}", any(looping))
        .route("/sends-on", any(sends_on))
        .with_state(state.clone())
        .merge(
            Router::new()
                .route(OWN, any(|| async { "own" }))
                .route("/internal/relay", any(relay).with_state(state.clone()))
                .route("/internal/door/{*path}", any(|| async { "door" }))
                .route("/internal/door/own", any(|| async { "own, behind a door" }))
                .route_layer(axum::middleware::from_fn_with_state(cluster.clone(), roll_cluster::require_signed)),
        )
        .merge(cluster.router())
        // (Twice, as where a product has the layer inside rolld's.)
        .layer(axum::middleware::from_fn_with_state(cluster.clone(), accept_forwarded))
        .layer(axum::middleware::from_fn_with_state(cluster.clone(), accept_forwarded));
    tokio::spawn(async move { axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await.unwrap() });
    TestNode { cluster, addr, flaky: state.flaky, loops: state.loops, peer: state.peer }
}

async fn pair(name: &str) -> (Env, TestNode, TestNode) {
    pair_with(name, |_| {}).await
}

/// `set`: for node a.
async fn pair_with(name: &str, set: impl FnOnce(&mut ClusterConfig)) -> (Env, TestNode, TestNode) {
    let env = Env::new(Kind::Memory, name).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let a = start_at(&env, "a", listener, addr, set).await;
    let b = start(&env, "b").await;
    let _ = a.peer.set(b.cluster.node());
    let _ = b.peer.set(a.cluster.node());
    let deadline = Instant::now() + Duration::from_secs(5);
    while !(a.cluster.nodes().len() == 2 && b.cluster.nodes().len() == 2) {
        assert!(Instant::now() < deadline, "views never converged");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    (env, a, b)
}

fn parse(text: &str) -> HashMap<String, String> {
    text.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn forwards_methods_headers_and_queries_to_the_owner() {
    let (_env, a, b) = pair("fwd_basic").await;
    let key = key_for(&["a", "b"], "b", "repo");
    let http = client();
    for method in [Method::GET, Method::POST, Method::PUT, Method::DELETE, Method::PATCH] {
        let pq = format!("/r/{key}/echo?x=1&y=a%20b&z=%2F");
        let body = if method == Method::GET { "" } else { "payload" };
        let resp = http
            .request(method.clone(), a.url(&pq))
            .header("x-custom", "v1")
            .header("connection", "x-drop")
            .header("x-drop", "must not pass")
            .body(body)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200, "{method}");
        assert_eq!(resp.headers()["x-echo-node"], "b", "response headers come back");
        let m = parse(&resp.text().await.unwrap());
        assert_eq!(m["node"], "b", "{method}: ran on the owner");
        assert_eq!(m["method"], method.as_str());
        assert_eq!(m["pq"], pq, "path and query arrive unchanged");
        assert_eq!(m["from"], "a");
        assert_eq!(m["hops"], "1");
        assert_eq!(m["client"], "127.0.0.1");
        assert_eq!(m["signed"], "", "{method}: the hop's signature stops at accept_forwarded (a minute's replay anywhere)");
        assert_eq!(m["x-custom"], "v1");
        assert_eq!(m["x-drop"], "", "headers named in Connection are hop-by-hop");
        assert_eq!(m["host"], format!("{}", a.addr), "the original Host is kept");
        assert_eq!(m["body"], body);
        assert!(is_new(m["epoch"].parse().unwrap()), "{}", m["epoch"]);
    }
    // Straight to the owner: runs locally, not forwarded.
    let m = parse(&http.get(b.url(&format!("/r/{key}/echo"))).send().await.unwrap().text().await.unwrap());
    assert_eq!((m["node"].as_str(), m["from"].as_str(), m["hops"].as_str()), ("b", "-", "0"));
    // And a key a owns runs on a.
    let mine = key_for(&["a", "b"], "a", "repo");
    let m = parse(&http.get(a.url(&format!("/r/{mine}/echo"))).send().await.unwrap().text().await.unwrap());
    assert_eq!(m["node"], "a");
    assert!(b.cluster.owns(&key) && a.cluster.owns(&mine));
}

fn pattern(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect()
}

/// A node that has no room to keep a request's body passes it on all the same, once: when the owner can't serve it just then, that's
/// the answer. One without a body needs no room.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forward_without_room_goes_once() {
    let (_env, a, _b) = pair_with("fwd_room", |c| c.keep = 1000).await;
    let key = key_for(&["a", "b"], "b", "repo");
    let http = client();
    let post = |path: &str, body: Vec<u8>| http.post(a.url(&format!("/r/{key}/{path}"))).body(body).send();
    let data = pattern(100_000);
    let resp = post("upload", data.clone()).await.unwrap();
    assert_eq!((resp.status(), resp.headers()["x-echo-node"].to_str().unwrap()), (StatusCode::OK, "b"));
    assert!(resp.bytes().await.unwrap() == data, "it arrives whole");
    // (The first of these is told "unavailable", and the next one is served.)
    assert_eq!(post("flaky", data).await.unwrap().status(), StatusCode::SERVICE_UNAVAILABLE);

    let (_env, a, _b) = pair_with("fwd_no_body", |c| c.keep = 0).await;
    assert_eq!(client().get(a.url(&format!("/r/{key}/flaky"))).send().await.unwrap().text().await.unwrap(), "ok 0 bytes");
}

/// While nobody can say who a key's owner is (the backend can't be reached), only so many requests wait for it, on a node and for one
/// key. More are told at once to come back, and those who waited are served once it's there again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_so_many_wait_for_a_next_owner() {
    let (_env, a, _b) = pair_with("fwd_waits", |c| (c.waits, c.waits_for_one, c.handoff_timeout) = (5, 3, Duration::from_secs(20))).await;
    let keys = [key_for(&["a", "b"], "a", "one"), key_for(&["a", "b"], "a", "two")];
    let ask = |key: &str| {
        let (cluster, key) = (a.cluster.clone(), key.to_string());
        async move { cluster.dispatch_waiting(&key, Request::new(Body::empty()), |_| async { StatusCode::OK.into_response() }).await }
    };
    a.cluster.fault_db(true);
    let asked: Vec<_> = [0, 0, 0, 0, 1, 1, 1, 1].map(|k| tokio::spawn(ask(&keys[k]))).into_iter().collect();
    let told = || asked.iter().filter(|r| r.is_finished()).count();
    let began = Instant::now();
    while told() < 3 {
        assert!(began.elapsed() < Duration::from_secs(10), "{} were told to come back", told());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!((told(), asked[..4].iter().filter(|r| !r.is_finished()).count() <= 3), (3, true), "five wait, and no more than three of them for one");
    a.cluster.fault_db(false);
    let mut ok = 0;
    for r in asked {
        let r = r.await.unwrap();
        ok += usize::from(r.status() == 200);
        assert!(r.status() == 200 || (r.status() == 503 && r.headers().contains_key("retry-after")), "{r:?}");
    }
    assert_eq!(ok, 5, "those who waited are served");
}

/// A body that takes long to arrive is passed on as it comes, whole, and others have its place meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_body_that_takes_long_gives_up_its_place() {
    let (_env, a, _b) = pair_with("fwd_slow", |c| c.keep = 1 << 20).await;
    let key = key_for(&["a", "b"], "b", "repo");
    let data = pattern(500_000);
    let (first, rest) = data.split_at(1000);
    let (send, pieces) = tokio::sync::mpsc::unbounded_channel::<Result<Vec<u8>, std::io::Error>>();
    send.send(Ok(first.to_vec())).unwrap();
    let body = reqwest::Body::wrap_stream(futures::stream::unfold(pieces, |mut p| async move { p.recv().await.map(|v| (v, p)) }));
    let slow = tokio::spawn(client().post(a.url(&format!("/r/{key}/upload"))).header("content-length", data.len()).body(body).send());
    let place = || async { matches!(a.cluster.keep(Body::from(vec![0; 700_000]), 1 << 20).await, Ok(roll_cluster::Keep::Whole(_))) };
    let began = Instant::now();
    // (Not asked over and over: asking takes the room itself for a moment, and the body would find none.)
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!place().await, "it has a place at first");
    while !place().await {
        assert!(began.elapsed() < Duration::from_secs(9), "it keeps its place");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    send.send(Ok(rest.to_vec())).unwrap();
    drop(send);
    let resp = slow.await.unwrap().unwrap();
    assert_eq!((resp.status(), resp.headers()["x-echo-node"].to_str().unwrap()), (StatusCode::OK, "b"));
    assert!(resp.bytes().await.unwrap() == data, "it arrives whole");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streams_large_bodies_both_ways() {
    let (_env, a, _b) = pair("fwd_large").await;
    let key = key_for(&["a", "b"], "b", "repo");
    let http = client();
    let url = a.url(&format!("/r/{key}/upload"));
    // Sized and bigger than the buffer (streamed), unsized (chunked, streamed), and small
    // (buffered).
    for (name, size, chunked) in [("16 MiB", 16 << 20, false), ("12 MiB chunked", 12 << 20, true), ("1 MiB", 1 << 20, false)] {
        let data = pattern(size);
        let want = Sha256::digest(&data);
        let body = if chunked {
            let chunks: Vec<Result<Vec<u8>, std::io::Error>> = data.chunks(64 << 10).map(|c| Ok(c.to_vec())).collect();
            reqwest::Body::wrap_stream(futures::stream::iter(chunks))
        } else {
            reqwest::Body::from(data.clone())
        };
        let resp = http.post(&url).body(body).send().await.unwrap();
        assert_eq!(resp.status(), 200, "{name}");
        assert_eq!(resp.headers()["x-echo-node"], "b");
        let mut stream = resp.bytes_stream();
        let (mut got, mut n, mut chunks) = (Sha256::new(), 0usize, 0usize);
        while let Some(c) = stream.next().await {
            let c = c.unwrap();
            n += c.len();
            chunks += 1;
            got.update(&c);
        }
        assert_eq!(n, size, "{name}");
        assert_eq!(got.finalize(), want, "{name}: the body came back intact");
        eprintln!("{name}: {chunks} chunks back");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streams_responses_incrementally() {
    let (_env, a, _b) = pair("fwd_sse").await;
    let key = key_for(&["a", "b"], "b", "repo");
    let started = Instant::now();
    let resp = client().get(a.url(&format!("/r/{key}/events"))).send().await.unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers()["content-type"], "text/event-stream");
    let mut stream = resp.bytes_stream();
    let mut arrivals = Vec::new();
    let mut text = String::new();
    while let Some(c) = stream.next().await {
        text.push_str(std::str::from_utf8(&c.unwrap()).unwrap());
        arrivals.push(started.elapsed());
    }
    assert_eq!(text, (0..5).map(|i| format!("data: {i}\n\n")).collect::<String>());
    let (first, last) = (arrivals[0], *arrivals.last().unwrap());
    eprintln!("first event after {first:?}, last after {last:?}, {} chunks", arrivals.len());
    assert!(arrivals.len() >= 3, "events arrived in one lump: {arrivals:?}");
    assert!(last - first >= Duration::from_millis(700), "events weren't streamed as they were sent: {arrivals:?}");
}

/// The head of an HTTP/1.1 response read off a raw connection (up to the blank line).
async fn read_head(s: &mut tokio::net::TcpStream) -> String {
    use tokio::io::AsyncReadExt;
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        assert_eq!(s.read(&mut b).await.unwrap(), 1, "connection closed in the head: {}", String::from_utf8_lossy(&head));
        head.push(b[0]);
    }
    String::from_utf8(head).unwrap().to_ascii_lowercase()
}

/// An HTTP/1.1 upgrade (a WebSocket) through a node that doesn't own the key reaches the owner,
/// which switches protocols; then bytes flow both ways through the forwarding node, large
/// writes included, until the client closes. A key nobody has yet is taken on the way, as for
/// any request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn upgrades_are_forwarded_and_stream_both_ways() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (_env, a, b) = pair("fwd_upgrade").await;
    let key = key_for(&["a", "b"], "b", "ws");
    let mut s = tokio::net::TcpStream::connect(a.addr).await.unwrap();
    s.write_all(format!("GET /r/{key}/ws?x=1 HTTP/1.1\r\nHost: preview.test\r\nConnection: Upgrade\r\nUpgrade: echo\r\n\r\n").as_bytes()).await.unwrap();
    let head = read_head(&mut s).await;
    assert!(head.starts_with("http/1.1 101"), "{head}");
    assert!(head.contains("upgrade: echo") && head.contains("x-echo-node: b"), "switched on the owner: {head}");
    assert!(b.cluster.owns(&key) && !a.cluster.owns(&key));
    for msg in ["hello", "through a", "to b"] {
        s.write_all(msg.as_bytes()).await.unwrap();
        let mut back = vec![0u8; msg.len()];
        s.read_exact(&mut back).await.unwrap();
        assert_eq!(back, msg.as_bytes());
    }
    let big = pattern(3 << 20);
    let (mut r, mut w) = s.into_split();
    let sent = big.clone();
    let writer = tokio::spawn(async move {
        w.write_all(&sent).await.unwrap();
        w
    });
    let mut back = vec![0u8; big.len()];
    r.read_exact(&mut back).await.unwrap();
    assert!(back == big, "3 MiB came back intact");
    // The client closes: the echo sees the end, and so does the client.
    let mut w = writer.await.unwrap();
    w.shutdown().await.unwrap();
    let mut rest = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), r.read_to_end(&mut rest)).await.expect("the connection closes").unwrap();
    assert!(rest.is_empty());
    // A plain request on the same route still works, and a non-upgrade answer passes through.
    let resp = client().get(a.url(&format!("/r/{key}/echo"))).send().await.unwrap();
    assert_eq!(parse(&resp.text().await.unwrap())["node"], "b");
    let mut s = tokio::net::TcpStream::connect(a.addr).await.unwrap();
    s.write_all(format!("GET /r/{key}/nothing HTTP/1.1\r\nHost: x\r\nConnection: Upgrade\r\nUpgrade: echo\r\n\r\n").as_bytes()).await.unwrap();
    let head = read_head(&mut s).await;
    assert!(head.starts_with("http/1.1 404") && head.contains("x-echo-node: b"), "{head}");
}

/// A forwarded read whose connection drops before an answer (the owner's connection broke, or a
/// pooled connection closed as it was reused) is sent again; a write in the same spot isn't
/// (it may have run): the client gets an answer that says to retry.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reads_are_sent_again_when_the_connection_drops_before_an_answer() {
    let (_env, a, b) = pair("fwd_drop").await;
    let key = key_for(&["a", "b"], "b", "repo");
    let http = client();
    let resp = http.get(a.url(&format!("/r/{key}/dropfirst"))).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.text().await.unwrap(), "second time");
    assert_eq!(b.flaky.load(Ordering::SeqCst), 2, "sent twice");
    b.flaky.store(0, Ordering::SeqCst);
    let resp = http.post(a.url(&format!("/r/{key}/dropfirst"))).body("x").send().await.unwrap();
    assert!(resp.status().is_server_error(), "{}", resp.status());
    assert_eq!(b.flaky.load(Ordering::SeqCst), 1, "a write is never sent twice");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retries_once_after_the_owner_answers_unavailable() {
    let (_env, a, b) = pair("fwd_retry").await;
    let key = key_for(&["a", "b"], "b", "repo");
    let http = client();
    let resp = http.post(a.url(&format!("/r/{key}/flaky"))).body("hello").send().await.unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.text().await.unwrap(), "ok 5 bytes");
    assert_eq!(b.flaky.load(Ordering::SeqCst), 2, "the forwarder routed again and retried once");

    // A body too big to buffer is streamed once: the Unavailable answer reaches the client.
    b.flaky.store(0, Ordering::SeqCst);
    let resp = http.post(a.url(&format!("/r/{key}/flaky"))).body(pattern(8 << 20)).send().await.unwrap();
    assert_eq!(resp.status(), 503);
    assert!(resp.headers().contains_key("retry-after"));
    assert!(resp.headers().contains_key("x-roll-code-unavailable"));
    assert_eq!(b.flaky.load(Ordering::SeqCst), 1);

    // A node that can't be reached: 503 (retryable), after one retry.
    let gone = Node { id: "gone".into(), url: "http://127.0.0.1:1".into() };
    let req = Request::builder().uri("/r/x/echo").body(Body::from("x")).unwrap();
    let resp = a.cluster.forward(&gone, req, 0).await;
    assert_eq!(resp.status(), 503);
    assert!(resp.headers().contains_key("x-roll-code-unavailable"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owners_indexing_answer_is_marked_here_too() {
    let (_env, a, b) = pair("fwd_indexing").await;
    let key = key_for(&["a", "b"], "b", "repo");
    // Only what the owner's own code marked: an answer with the header itself isn't.
    for (what, marked) in [("indexing", true), ("like-indexing", false)] {
        let req = Request::builder().uri(format!("/r/{key}/{what}")).body(Body::empty()).unwrap();
        let resp = a.cluster.forward(&b.cluster.node(), req, 0).await;
        assert_eq!((resp.status().as_u16(), resp.extensions().get::<Indexing>().is_some()), (503, marked), "{what}");
        assert!(!resp.headers().contains_key("x-roll-code-indexing"), "{what}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_that_goes_round_is_to_come_again() {
    let (_env, a, b) = pair("fwd_hops").await;
    let resp = client().get(a.url("/loop/x")).send().await.unwrap();
    let again = |status: u16, h: &HeaderMap| status == 503 && h.contains_key("x-roll-code-unavailable") && h.contains_key("retry-after");
    assert!(again(resp.status().as_u16(), resp.headers()), "{resp:?}");
    // a (0) → b (1) → a (2) → b (3), which refuses; each of them tried twice.
    assert_eq!(a.loops.load(Ordering::SeqCst) + b.loops.load(Ordering::SeqCst), (1 << (MAX_HOPS + 1)) - 1);
    let req = Request::builder().uri("/r/x/echo").body(Body::empty()).unwrap();
    let resp = a.cluster.forward(&b.cluster.node(), req, MAX_HOPS).await;
    assert!(again(resp.status().as_u16(), resp.headers()), "{resp:?}");
}

fn manual_sig(secret: &[u8], node: &str, ts: i64, method: &str, pq: &str, hop: &str, client: &str) -> HeaderMap {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(secret).unwrap();
    m.update(format!("roll-code-sig-v1\n{node}\n{ts}\n{method}\n{pq}\n{hop}\n{client}").as_bytes());
    let mut h = HeaderMap::new();
    h.insert("x-roll-code-node", HeaderValue::from_str(node).unwrap());
    h.insert("x-roll-code-ts", HeaderValue::from(ts));
    h.insert("x-roll-code-sig", HeaderValue::from_str(&hex::encode(m.finalize().into_bytes())).unwrap());
    if !hop.is_empty() {
        h.insert("x-roll-code-hop", HeaderValue::from_str(hop).unwrap());
    }
    if !client.is_empty() {
        h.insert("x-roll-code-client", HeaderValue::from_str(client).unwrap());
    }
    h
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rejects_unsigned_and_tampered_internal_requests() {
    let (_env, a, b) = pair("fwd_auth").await;
    let key = key_for(&["a", "b"], "b", "repo");
    let http = client();
    let pq = format!("/r/{key}/echo");
    let now = code_sql::now_ms();
    let status = |h: HeaderMap, path: String| {
        let http = http.clone();
        let url = b.url(&path);
        async move { http.get(url).headers(h).send().await.unwrap().status() }
    };

    // Claiming to be forwarded without a signature.
    let mut h = HeaderMap::new();
    h.insert("x-roll-code-hop", HeaderValue::from_static("1"));
    assert_eq!(status(h, pq.clone()).await, 401);
    let mut h = HeaderMap::new();
    h.insert("x-roll-code-client", HeaderValue::from_static("6.6.6.6"));
    assert_eq!(status(h, pq.clone()).await, 401, "a client can't claim another address");

    // Properly signed (as a forward would be) is accepted.
    let good = manual_sig(SECRET, "a", now, "GET", &pq, "1", "10.0.0.1");
    let resp = http.get(b.url(&pq)).headers(good.clone()).send().await.unwrap();
    assert_eq!(resp.status(), 200);
    let m = parse(&resp.text().await.unwrap());
    assert_eq!((m["from"].as_str(), m["hops"].as_str(), m["client"].as_str()), ("a", "1", "10.0.0.1"));

    // Signed for another path, method, hop count or client.
    assert_eq!(status(good.clone(), format!("{pq}?evil=1")).await, 401);
    assert_eq!(http.post(b.url(&pq)).headers(good.clone()).send().await.unwrap().status(), 401);
    let mut h = good.clone();
    h.insert("x-roll-code-hop", HeaderValue::from_static("0"));
    assert_eq!(status(h, pq.clone()).await, 401);
    let mut h = good.clone();
    h.insert("x-roll-code-client", HeaderValue::from_static("6.6.6.6"));
    assert_eq!(status(h, pq.clone()).await, 401);
    // The wrong secret, a stale timestamp, a garbled signature.
    assert_eq!(status(manual_sig(b"some other cluster's secret!!!!!", "a", now, "GET", &pq, "1", ""), pq.clone()).await, 401);
    assert_eq!(status(manual_sig(SECRET, "a", now - 120_000, "GET", &pq, "1", ""), pq.clone()).await, 401);
    let mut h = good.clone();
    h.insert("x-roll-code-sig", HeaderValue::from_static("zz"));
    assert_eq!(status(h, pq.clone()).await, 401);

    // The internal ping only answers signed requests.
    assert_eq!(http.get(b.url("/internal/code/ping")).send().await.unwrap().status(), 401);
    let resp = http.get(b.url("/internal/code/ping")).headers(a.cluster.sign(&Method::GET, "/internal/code/ping")).send().await.unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.text().await.unwrap(), "b");
    assert_eq!(a.cluster.ping(&b.cluster.node()).await.unwrap(), "b");
    assert_eq!(b.cluster.ping(&a.cluster.node()).await.unwrap(), "a");
}

/// What nodes answer each other answers no client's request, whoever passes it on and however: only a node's own call, and by a door what
/// is behind it. One that doesn't say whose it is gets in for now and is counted, and so does one from a node that can't say it yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_clients_request_gets_in_only_by_a_door() {
    use roll_cluster::{Door, FromOutside, Own};
    type Set = fn(&mut axum::http::Extensions);
    // (As in service for now; the other one is as in tests, and from the next release on.)
    let (_env, b, a) = pair_with("fwd_whose", |cfg| cfg.refuse_unsaid = false).await;
    let (own, door, outside): (Set, Set, Set) = (|e| _ = e.insert(Own), |e| _ = e.insert(Door("/internal/door")), |e| _ = e.insert(FromOutside));
    for (path, set, gets) in [
        (OWN, own, 200),
        (OWN, outside, 404),
        (OWN, (|e| _ = (e.insert(FromOutside), e.insert(Own))) as Set, 404),
        (OWN, door, 200), // (It isn't under that door, so it says nothing.)
        (OWN, (|e| _ = (e.insert(FromOutside), e.insert(Door("/internal/door")))) as Set, 404),
        ("/internal/door/a?b", (|e| _ = (e.insert(FromOutside), e.insert(Door("/internal/door")))) as Set, 200),
        ("/internal/door/own", door, 404),
        ("/internal/door/own", own, 200),
        ("/internal/door/a", outside, 404),
        ("/internal/nothing", outside, 404),
    ] {
        let mut req = Request::builder().uri(path).body(Body::empty()).unwrap();
        set(req.extensions_mut());
        assert_eq!(a.cluster.forward(&b.cluster.node(), req, 0).await.status(), gets, "{path}");
    }
    let stats = b.cluster.stats();
    assert_eq!((stats.unsaid, stats.from_before, stats.turned_away), (1, 0, 6));
    assert_eq!(client().get(a.url("/sends-on")).send().await.unwrap().status(), 404);
    let silent = Request::builder().uri(OWN).body(Body::empty()).unwrap();
    assert_eq!((b.cluster.forward(&a.cluster.node(), silent, 0).await.status().as_u16(), a.cluster.stats().unsaid), (404, 1));

    // From a node of the release before, which also passes on what it doesn't know of a hop before it.
    let mut before = manual_sig(SECRET, "a", code_sql::now_ms(), "GET", OWN, "1", "");
    for more in [&[][..], &[("x-roll-code-for", "passed"), ("x-roll-code-sig2", "00ff")]] {
        before.extend(more.iter().map(|(k, v)| (axum::http::HeaderName::from_static(k), HeaderValue::from_static(v))));
        assert_eq!(client().get(b.url(OWN)).headers(before.clone()).send().await.unwrap().status(), 200);
    }
    assert_eq!((b.cluster.stats().unsaid, b.cluster.stats().from_before), (1, 2));
    // Whatever it was it stays on its way over more nodes.
    let relayed = async |whose: Set| {
        let mut req = Request::builder().uri("/internal/relay").body(Body::empty()).unwrap();
        whose(req.extensions_mut());
        b.cluster.forward(&a.cluster.node(), req, 0).await
    };
    assert_eq!((relayed(own).await.status().as_u16(), relayed(outside).await.status().as_u16()), (200, 404));
    let before = manual_sig(SECRET, "c", code_sql::now_ms(), "GET", "/internal/relay", "1", "");
    assert_eq!(client().get(a.url("/internal/relay")).headers(before).send().await.unwrap().status(), 200);
    assert_eq!((a.cluster.stats().from_before, b.cluster.stats().from_before), (1, 3));
    // No client says it of itself.
    assert_eq!(client().get(b.url(OWN)).header("x-roll-code-for", "own").send().await.unwrap().status(), 401);
}

/// The owner's machine dies without a word while requests forwarded to it are open. None is left hanging: a WebSocket and an answer
/// that is still coming end, a request that may have run fails (a POST, also one that asks for an upgrade), and one that may be
/// sent again runs on the next owner.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_forwarded_waits_for_a_node_that_is_gone() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let env = Env::new(Kind::Memory, "fwd_gone").unwrap();
    let a = start(&env, "a").await;
    let (b, silent) = start_mutable(&env, "b").await;
    let deadline = Instant::now() + Duration::from_secs(20);
    while a.cluster.nodes().len() != 2 || b.cluster.nodes().len() != 2 {
        assert!(Instant::now() < deadline, "they never saw each other");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let key = key_for(&["a", "b"], "b", "gone");
    let mut ws = tokio::net::TcpStream::connect(a.addr).await.unwrap();
    ws.write_all(format!("GET /r/{key}/ws HTTP/1.1\r\nHost: x\r\nConnection: Upgrade\r\nUpgrade: echo\r\n\r\n").as_bytes()).await.unwrap();
    assert!(read_head(&mut ws).await.starts_with("http/1.1 101"));
    ws.write_all(b"x").await.unwrap();
    assert_eq!(ws.read_u8().await.unwrap(), b'x');
    let mut tail = client().get(a.url(&format!("/r/{key}/tail"))).send().await.unwrap().bytes_stream();
    assert_eq!(tail.next().await.unwrap().unwrap(), "first");
    // (Whatever asks for an upgrade is sent on a connection of its own.)
    let mut upgrade = tokio::net::TcpStream::connect(a.addr).await.unwrap();
    upgrade.write_all(format!("POST /r/{key}/waits HTTP/1.1\r\nHost: x\r\nConnection: Upgrade\r\nUpgrade: echo\r\n\r\n").as_bytes()).await.unwrap();
    // One that asks for an upgrade and gets an ordinary answer, which goes on coming.
    let mut refused = tokio::net::TcpStream::connect(a.addr).await.unwrap();
    refused.write_all(format!("GET /r/{key}/tail HTTP/1.1\r\nHost: x\r\nConnection: Upgrade\r\nUpgrade: echo\r\n\r\n").as_bytes()).await.unwrap();
    assert!(read_head(&mut refused).await.starts_with("http/1.1 200"));
    let mut came = vec![];
    while !came.ends_with(b"first\r\n") {
        came.push(refused.read_u8().await.unwrap());
    }
    let [get, post] = [Method::GET, Method::POST].map(|m| tokio::spawn(client().request(m, a.url(&format!("/r/{key}/waits"))).send()));

    // While it is there, however long they take, all go on.
    let cfg = a.cluster.config();
    tokio::time::sleep(cfg.lease_ttl * 2 + Duration::from_secs(2)).await;
    assert!(!get.is_finished() && !post.is_finished());
    assert!(tokio::time::timeout(Duration::from_millis(100), refused.read_u8()).await.is_err());
    ws.write_all(b"y").await.unwrap();
    assert_eq!(ws.read_u8().await.unwrap(), b'y');

    silent.send_replace(true);
    b.cluster.fault_kill();
    let ends = async {
        assert!(!matches!(ws.read(&mut [0; 9]).await, Ok(n) if n > 0));
        assert!(tail.next().await.is_none_or(|more| more.is_err()));
        assert!(!matches!(refused.read(&mut [0; 9]).await, Ok(n) if n > 0), "nothing more comes, and no end of the answer");
        let (get, post) = (get.await.unwrap().unwrap(), post.await.unwrap().unwrap());
        assert_eq!((get.status(), post.status()), (StatusCode::OK, StatusCode::BAD_GATEWAY));
        assert!(post.headers().contains_key(roll_cluster::FORWARD_FAILED));
        assert_eq!(get.text().await.unwrap(), "answered");
        let head = read_head(&mut upgrade).await;
        assert!(head.starts_with("http/1.1 502") && head.contains(roll_cluster::FORWARD_FAILED), "{head}");
    };
    tokio::time::timeout(Duration::from_secs(20), ends).await.expect("something still waits for it");
}
