//! What queries over HTTP hold of the node's memory is counted, all of it, from when a body begins to come until its answer is
//! read, and within what one database may have.

mod common;

use axum::body::{Body, Bytes};
use axum::http::{Request, StatusCode};
use common::{Node, Shared};
use futures::StreamExt;
use serde_json::{Value, json};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};
use std::time::{Duration, Instant};
use tower::ServiceExt;

static LIVE: AtomicIsize = AtomicIsize::new(0);

struct Live;

// SAFETY: all of it is the system's; only sizes are added up.
unsafe impl GlobalAlloc for Live {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size() as isize, Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static ALLOCATOR: thread_heap::Counting<Live> = thread_heap::Counting(Live);

/// Ask, and read the answer without keeping it: its status, how long it is, and how it begins.
async fn ask(n: &Node, id: &str, body: Bytes) -> (StatusCode, usize, String) {
    let req = Request::post(format!("/v1/mysql/databases/{id}/query")).body(Body::from(body)).unwrap();
    let r = mysql_control::api::router(n.mysql.clone()).oneshot(req).await.unwrap();
    let (status, mut body, mut length, mut first) = (r.status(), r.into_body().into_data_stream(), 0, String::new());
    while let Some(piece) = body.next().await {
        let piece = piece.unwrap();
        if first.is_empty() {
            first = String::from_utf8_lossy(&piece[..piece.len().min(300)]).into();
        }
        length += piece.len();
    }
    (status, length, first)
}

const MB: isize = 1 << 20;

/// `body` so many times at once: how each ended. Nothing of them is left uncounted, at any moment.
async fn at_once(n: &Arc<Node>, id: &str, body: String, many: usize) -> Vec<(StatusCode, usize, String)> {
    let body = Bytes::from(body);
    let memory = n.engine.node.cfg.memory.clone();
    let (live, held) = (LIVE.load(Relaxed), memory.held() as isize);
    let jobs: Vec<_> = (0..many).map(|_| (n.clone(), id.to_string(), body.clone())).map(|(n, id, body)| tokio::spawn(async move { ask(&n, &id, body).await })).collect();
    let (mut most, mut uncounted, began) = (0, 0, Instant::now());
    while !jobs.iter().all(|j| j.is_finished()) {
        let (now, counted) = (LIVE.load(Relaxed) - live, memory.held() as isize - held);
        (most, uncounted) = (most.max(now), uncounted.max(now - counted));
        assert!(began.elapsed() < Duration::from_secs(120));
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    println!("{many} of {} kB: at most {} MB, {} MB of it uncounted, {:?}", body.len() >> 10, most / MB, uncounted / MB, began.elapsed());
    assert!(uncounted < 12 * MB, "{} MB are held that nobody counts", uncounted / MB);
    assert!(most <= (memory.share().database as isize) + 24 * MB, "{} MB", most / MB);
    let all = futures::future::join_all(jobs).await.into_iter().map(Result::unwrap).collect();
    for _ in 0..200 {
        if memory.held() as isize <= held + MB {
            return all;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("{} bytes are still counted", memory.held() as isize - held);
}

async fn node(name: &str) -> (Shared, Arc<Node>, String) {
    let shared = Shared::new(name);
    let n = Arc::new(shared.node("test", None).await);
    let (id, _) = n.create("shop").await;
    n.console(&id, "SELECT 1").await;
    (shared, n, id)
}

fn ones(n: usize) -> String {
    vec!["1"; n].join(",")
}

#[tokio::test(flavor = "multi_thread")]
async fn what_queries_hold_is_counted() {
    let (_shared, n, id) = node("mysql_held").await;

    // More values than a statement has places for: refused as they're read.
    let body = format!(r#"{{"read_only":true,"statements":[{{"sql":"SELECT SLEEP(3)"}},{{"sql":"SELECT 1","params":[{}]}}]}}"#, ones(4_100_000));
    for (status, _, said) in at_once(&n, &id, body, 12).await {
        assert!(status == StatusCode::BAD_REQUEST && said.contains("65535") || status == StatusCode::SERVICE_UNAVAILABLE && said.contains("busy"), "{status} {said}");
    }

    // As many as there may be in all: each statement's are made when its turn comes.
    let one = format!(r#"{{"sql":"SELECT 1","params":[{}]}}"#, ones(40_000));
    let body = format!(r#"{{"read_only":true,"statements":[{{"sql":"SELECT SLEEP(3)"}},{}]}}"#, vec![one; 99].join(","));
    for (status, _, said) in at_once(&n, &id, body, 12).await {
        // (1210: none of them has a place for one.)
        assert!(status == StatusCode::BAD_REQUEST && said.contains("1210") || status == StatusCode::SERVICE_UNAVAILABLE && said.contains("busy"), "{status} {said}");
    }

    // Rows, while the next statement works.
    n.console(&id, "CREATE TABLE n (a INT PRIMARY KEY)").await;
    n.console(&id, &format!("INSERT INTO n VALUES {}", (0..400).map(|i| format!("({i})")).collect::<Vec<_>>().join(","))).await;
    let rows = json!({ "read_only": true, "statements": [{ "sql": "SELECT 1 FROM n x, n y LIMIT 50000" }, { "sql": "SELECT SLEEP(3)" }] }).to_string();
    for (status, length, said) in at_once(&n, &id, rows, 12).await {
        assert!(status == StatusCode::OK && length > 200_000 || said.contains("1041"), "{status} {length} {said}");
    }

    // And they all have their place again.
    let (status, _, said) = ask(&n, &id, r#"{"sql":"SELECT ? + ?, ?","params":[1, 2.5, "é"]}"#.into()).await;
    assert_eq!(status, StatusCode::OK, "{said}");
    let said: Value = serde_json::from_str(&said).unwrap();
    assert_eq!(said["results"][0]["rows"], json!([[3.5, "é"]]));
}
