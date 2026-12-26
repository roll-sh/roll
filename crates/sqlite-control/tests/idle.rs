//! What databases cost that nobody uses (docs/databases/README.md, "The budget"): nothing on the
//! node, and no request to object storage. `ROLL_IDLE_DATABASES=10000 ROLL_IDLE_SECONDS=60` is the
//! whole budget; by default a tenth of it in a few seconds, against a tenth of the bound.

mod common;

use common::Shared;
use futures::StreamExt;
use serde_json::json;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::time::{Duration, Instant};

sqlite_worker::test_worker!();

/// Bytes allocated and not freed: what the process really holds, whatever the allocator keeps.
static LIVE: AtomicI64 = AtomicI64::new(0);

struct Counting;

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size() as i64, Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as i64, Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn asked(name: &str, or: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(or)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn databases_nobody_uses_cost_nothing() {
    if sqlite_worker::is_worker() {
        return;
    }
    let (databases, seconds) = (asked("ROLL_IDLE_DATABASES", 1_000), asked("ROLL_IDLE_SECONDS", 5));
    let shared = Shared::new("sqlite_idle");
    let n = shared.node_with("test", Duration::from_millis(500)).await;
    // Each made and used once, then all of them let go and counted.
    let use_once = async |count: u64| {
        futures::stream::iter(0..count)
            .for_each_concurrent(16, |i| {
                let n = &n;
                async move {
                    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": format!("d{i}"), "token": false })).await;
                    let statements = json!({ "statements": [{ "sql": "CREATE TABLE t (a)" }, { "sql": "INSERT INTO t VALUES (1)" }] });
                    n.ok("POST", &format!("/v1/sqlite/databases/{}/query", d["id"].as_str().unwrap()), statements).await;
                }
            })
            .await;
        let started = Instant::now();
        while n.sqlite.engine.open_now() > 0 {
            assert!(started.elapsed() < Duration::from_secs(30), "{} databases are still open", n.sqlite.engine.open_now());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        n.sqlite.control.usage.flush().await;
        assert_eq!(n.sqlite.control.usage.pending(), 0);
    };
    // What a node has once it was in use: its pools and caches of everything but databases.
    use_once(64).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let empty = LIVE.load(Relaxed);
    let started = Instant::now();
    use_once(databases).await;
    println!("{databases} databases made, used and let go in {:.1?}", started.elapsed());

    tokio::time::sleep(Duration::from_secs(2)).await;
    let (before, held) = (n.sqlite.control.log.stats(), LIVE.load(Relaxed) - empty);
    println!("{held} bytes held for {databases} idle databases");
    tokio::time::sleep(Duration::from_secs(seconds)).await;
    assert_eq!(n.sqlite.control.log.stats(), before, "an idle node asked object storage for something");
    assert!(held < (2 << 20) * databases as i64 / 10_000 + (64 << 10), "{held} bytes held for {databases} idle databases");
}
