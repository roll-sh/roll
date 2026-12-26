//! Memory counts for the whole process, so this has one of its own.

mod common;

use common::*;
use pg_storage::{Objects, StorageConfig};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};
use std::time::Duration;
use tenant_log::*;

struct Live;
static LIVE: AtomicIsize = AtomicIsize::new(0);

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
static ALLOCATOR: Live = Live;

/// Real files, for what is stored not to count as memory.
#[tokio::test]
async fn databases_used_once_leave_nothing_in_memory() {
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
