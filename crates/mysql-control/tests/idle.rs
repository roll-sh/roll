//! What databases cost that nobody uses (docs/databases/README.md, "The budget"): nothing on the
//! node, and no request to object storage. `ROLL_IDLE_DATABASES=10000 ROLL_IDLE_SECONDS=60` is the
//! whole budget; by default a tenth of it in a few seconds, against a tenth of the bound.

mod common;

use common::Shared;
use futures::StreamExt;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::time::{Duration, Instant};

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
    let (databases, seconds) = (asked("ROLL_IDLE_DATABASES", 1_000), asked("ROLL_IDLE_SECONDS", 5));
    let shared = Shared::new("mysql_idle");
    let n = shared.node("test", None).await;
    // Each made and used once, then all of them let go and counted.
    let use_once = async |count: u64| {
        futures::stream::iter(0..count)
            .for_each_concurrent(16, |i| {
                let n = &n;
                async move {
                    let (id, _) = n.create(&format!("d{i}")).await;
                    n.console(&id, "CREATE TABLE t (a INT)").await;
                    n.console(&id, "INSERT INTO t VALUES (1)").await;
                }
            })
            .await;
        n.closed().await;
        n.mysql.control.usage.flush().await;
        assert_eq!(n.mysql.control.usage.pending(), 0);
    };
    // What a node has once it was in use: its pools and caches of everything but databases.
    use_once(64).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let empty = LIVE.load(Relaxed);
    let started = Instant::now();
    use_once(databases).await;
    println!("{databases} databases made, used and let go in {:.1?}", started.elapsed());

    tokio::time::sleep(Duration::from_secs(2)).await;
    let (before, held) = (n.mysql.control.log.stats(), LIVE.load(Relaxed) - empty);
    println!("{held} bytes held for {databases} idle databases");
    tokio::time::sleep(Duration::from_secs(seconds)).await;
    assert_eq!(n.mysql.control.log.stats(), before, "an idle node asked object storage for something");
    assert!(held < (2 << 20) * databases as i64 / 10_000 + (64 << 10), "{held} bytes held for {databases} idle databases");
}
