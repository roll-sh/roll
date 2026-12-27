//! What the store takes, asked of the allocator: a program of its own, one test after the other.

mod common;
use common::*;
use kv_store::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Duration;
use tenant_log::{Log, LogConfig};

struct Counting;
static NOW: AtomicUsize = AtomicUsize::new(0);
static MOST: AtomicUsize = AtomicUsize::new(0);

fn more(n: usize) {
    MOST.fetch_max(NOW.fetch_add(n, Relaxed) + n, Relaxed);
}

// SAFETY: it only counts what the system's allocator does.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        more(l.size());
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        NOW.fetch_sub(l.size(), Relaxed);
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        more(n);
        NOW.fetch_sub(l.size(), Relaxed);
        unsafe { System.realloc(p, l, n) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Rows of `size` bytes, half of which pack.
fn value(n: u64, size: usize) -> bytes::Bytes {
    let mut x = n.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let noise = std::iter::repeat_with(|| { x ^= x << 13; x ^= x >> 7; x ^= x << 17; x as u8 }).take(size / 2);
    noise.chain(std::iter::repeat(b'x')).take(size).collect::<Vec<_>>().into_boxed_slice().into()
}

async fn store_in(dir: &std::path::Path, options: StoreOptions, cfg: LogConfig) -> Arc<Store> {
    let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(dir.join("bucket"))).unwrap();
    Store::new(Log::start("test", objects, cfg).await.unwrap(), StoreOptions { spill_dir: Some(dir.join("spill")), ..options }).unwrap()
}

#[test]
fn it_takes_what_it_says() {
    let rt = || tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap();
    rt().block_on(commits_in_memory_are_counted());
    rt().block_on(many_loads_take_turns());
}

/// What isn't in tables yet counts for about what it takes: more than that is unbounded, less writes
/// tables too early.
async fn commits_in_memory_are_counted() {
    let dir = tempfile::tempdir().unwrap();
    let store = store_in(dir.path(), StoreOptions { memtable_bytes: 1 << 30, memtables_bytes: 1 << 30, ..Default::default() }, LogConfig::default()).await;
    // The log keeps the first 16 MB of what was committed, for all databases (but for the first two commits,
    // which go into the manifest): not the store's rows.
    store.create("mysql/first", Duration::ZERO).await.unwrap();
    let first = store.open("mysql/first").await.unwrap();
    for some in 0..9u32 {
        let tx = first.begin(TxOptions::default()).unwrap();
        for i in 0..4000 {
            tx.load(key(some * 4000 + i), Some(value(i.into(), 1000))).await.unwrap();
        }
        tx.commit().await.unwrap();
    }
    for size in [8, 100, 1000] {
        let id = format!("mysql/m{size}");
        store.create(&id, Duration::ZERO).await.unwrap();
        let db = store.open(&id).await.unwrap();
        let (before, counted) = (NOW.load(Relaxed), store.stats().unflushed_bytes);
        for some in 0..20u32 {
            let tx = db.begin(TxOptions::default()).unwrap();
            for i in 0..2000 {
                tx.load(key(some * 2000 + i), Some(value(u64::from(some * 2000 + i), size))).await.unwrap();
            }
            tx.commit().await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let (takes, says) = (NOW.load(Relaxed) - before, store.stats().unflushed_bytes - counted);
        println!("40,000 rows of {size} bytes take {takes} bytes, counted {says}");
        assert!(says * 5 > takes * 4 && says * 4 < takes * 5, "rows of {size} bytes: {takes} bytes taken, {says} counted");
        // (Open until the end: a close would write.)
        std::mem::forget(db);
    }
}

/// Eight databases load at once, in transactions that don't fit into memory. What the store takes for all of
/// it is the sum of what it was given, however many they are.
async fn many_loads_take_turns() {
    const MB: usize = 1 << 20;
    let dir = tempfile::tempdir().unwrap();
    let (cache, memtables, work, table, tx, pending) = (8 * MB, 16 * MB, 48 * MB, 4 * MB, 2 * MB, 16 * MB);
    let options = StoreOptions { cache_bytes: cache, memtables_bytes: memtables, memtable_bytes: 4 * MB, work_bytes: work, table_bytes: table, tx_memory: tx, ..Default::default() };
    let store = store_in(dir.path(), options, LogConfig { max_pending_bytes: pending, flush_bytes: MB, ..Default::default() }).await;
    let before = NOW.load(Relaxed);
    MOST.store(before, Relaxed);
    let loads = (0..8).map(|n| {
        let store = store.clone();
        tokio::spawn(async move {
            let id = format!("mysql/l{n}");
            store.create(&id, Duration::ZERO).await.unwrap();
            let db = store.open(&id).await.unwrap();
            // One large transaction, and then many small ones.
            let load = db.begin(TxOptions::default()).unwrap();
            for i in 0..12_000u32 {
                load.load(key(i.wrapping_mul(7919) % 12_000), Some(value(i.into(), 1000))).await.unwrap();
            }
            load.commit().await.unwrap();
            for some in 0..60u32 {
                let tx = db.begin(TxOptions::default()).unwrap();
                for i in 0..100 {
                    tx.load(key(100_000 + some * 100 + i), Some(value(i.into(), 1000))).await.unwrap();
                }
                tx.commit().await.unwrap();
            }
            db.flush().await.unwrap();
            db
        })
    });
    let dbs = futures::future::try_join_all(loads.collect::<Vec<_>>()).await.unwrap();
    let most = MOST.load(Relaxed) - before;
    // (Memtables may fill to twice their bytes before writers wait.)
    let given = cache + 2 * memtables + work + 8 * tx * 3 / 2 + 2 * pending;
    println!("8 loads of 18 MB at once take {} MB at most, of {} MB given", most / MB, given / MB);
    // (Without turns these take 141 MB, and in turn 38: measured on 2026-12-27.)
    assert!(most < given / 2, "{} MB taken, {} given", most / MB, given / MB);
    for db in dbs {
        assert_eq!(all(&db.begin(TxOptions::default()).unwrap()).await.len(), 18_000);
    }
}
