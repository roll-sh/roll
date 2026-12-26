//! What is held in memory. That counts for the whole process, so these tests have one of their own.

mod common;

use common::*;
use pg_storage::{Objects, StorageConfig};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};
use std::time::Duration;
use tenant_log::*;

struct Live;
static LIVE: AtomicIsize = AtomicIsize::new(0);
static MOST: AtomicIsize = AtomicIsize::new(0);
/// One at a time.
static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

unsafe impl GlobalAlloc for Live {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let now = LIVE.fetch_add(l.size() as isize, Relaxed) + l.size() as isize;
        MOST.fetch_max(now, Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static ALLOCATOR: Live = Live;

/// Real files, for what is stored not to count as memory.
#[tokio::test]
async fn databases_used_once_leave_nothing_in_memory() {
    let _turn = TURN.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let log = Log::start("n", Objects::new(&StorageConfig::Local(dir.path().into())).unwrap(), quick()).await.unwrap();
    let use_once = |i: usize| {
        let log = &log;
        async move {
            let id = format!("kv/{i:036}");
            log.create(&id, state(0, &[]), Duration::from_secs(86_400)).await.unwrap();
            let t = log.open(&id).await.unwrap().tenant;
            // Some of them name the node's log, and most of those never write there.
            for _ in 0..1 + i % 4 {
                t.durable(t.append(&[b"hello"]).unwrap()).await.unwrap();
            }
            t.close().await.unwrap();
        }
    };
    futures::StreamExt::for_each_concurrent(futures::stream::iter(0..200), 64, use_once).await;
    let before = LIVE.load(Relaxed);
    futures::StreamExt::for_each_concurrent(futures::stream::iter(200..2200), 64, use_once).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let grown = LIVE.load(Relaxed) - before;
    println!("2,000 databases used once: {grown} bytes");
    assert!(grown < 64 << 10, "{grown} bytes for databases nobody uses");
}

/// A log of `blocks` indexes in which 100 databases are in every segment.
async fn a_long_log(objects: &Objects, blocks: u64) {
    let tenants = 100u64;
    for block in 0..blocks {
        let entries: Vec<_> = (1..=256u64)
            .flat_map(|s| (0..tenants).map(move |t| (block * 256 + s, serde_json::json!({ "t": format!("kv/sqdb-{t:012}"), "e": 7, "f": block * 256 + s, "l": block * 256 + s, "ms": 1_800_000_000_000u64, "o": 900, "z": 9000, "r": 20000, "s": t * 200, "n": 200 }))))
            .collect();
        let raw = serde_json::to_vec(&serde_json::json!({ "entries": entries })).unwrap();
        objects.put(&format!("dblog/idx/old.1/{:016}.zst", (block + 1) * 256), zstd::encode_all(&raw[..], 1).unwrap().into()).await.unwrap();
    }
}

/// A day of a busy node is 6,750 indexes, as much of them as `cargo test` has time for is enough to
/// see that they don't add up.
#[tokio::test]
async fn neither_a_pass_nor_a_takeover_holds_a_long_log_in_memory() {
    let _turn = TURN.lock().await;
    let mut most = Vec::new();
    for blocks in [10, 60] {
        let b = Bucket::new(1, Faults::default());
        a_long_log(&b.objects(), blocks).await;
        let log = Log::start("n", b.objects(), LogConfig::default()).await.unwrap();
        let start = LIVE.load(Relaxed);
        MOST.store(start, Relaxed);
        log.collect_garbage().await.unwrap();
        let pass = MOST.load(Relaxed) - start;
        // One of them, whose owner died after it named the log at its start.
        log.create("kv/sqdb-000000000007", state(0, &[]), Duration::ZERO).await.unwrap();
        let key = "dblog/t/kv/sqdb-000000000007/manifest.json";
        let mut m: serde_json::Value = serde_json::from_slice(&log.objects().get(key).await.unwrap().unwrap()).unwrap();
        m["run"] = serde_json::json!({ "log": "old.1", "after": 0, "epoch": 7 });
        log.objects().put(key, serde_json::to_vec(&m).unwrap().into()).await.unwrap();
        let start = LIVE.load(Relaxed);
        MOST.store(start, Relaxed);
        let o = log.open("kv/sqdb-000000000007").await.unwrap();
        assert_eq!(o.tenant.backlog().1 as u64, blocks * 256);
        most.push((pass >> 20, (MOST.load(Relaxed) - start) >> 20));
    }
    println!("MiB at most, a pass and a takeover, of 10 and 60 indexes: {most:?}");
    assert!(most[1].0 <= most[0].0 * 2 && most[1].1 <= most[0].1 * 2, "{most:?}");
}
