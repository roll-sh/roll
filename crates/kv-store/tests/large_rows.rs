//! What large rows take on their way through the store, asked of the allocator: a program of its own.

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

const MB: usize = 1 << 20;

/// Nothing of it packs (`noise`), or nearly all.
fn value(n: u64, size: usize, noise: bool) -> bytes::Bytes {
    let mut x = n.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut v = vec![b'x'; size];
    if noise {
        v.chunks_mut(8).for_each(|c| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            c.copy_from_slice(&x.to_le_bytes()[..c.len()]);
        });
    }
    v.into()
}

/// What `f` takes, beside what was there before: no more than `size`, `times` so often, and some MB that don't grow with it.
async fn most<T>(what: &str, size: usize, times: usize, f: impl Future<Output = T>) -> T {
    let before = NOW.load(Relaxed);
    MOST.store(before, Relaxed);
    let r = f.await;
    let most = MOST.load(Relaxed) - before;
    println!("{what}: {} MB at most, {:.1} times {} MB; {} MB stay", most / MB, most as f64 / size as f64, size / MB, NOW.load(Relaxed).saturating_sub(before) / MB);
    assert!(most <= size * times + 8 * MB, "{what}: {} MB", most / MB);
    r
}

#[test]
fn large_rows() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap();
    rt.block_on(async {
        for (size, rows, noise) in [(60, 1, true), (60, 1, false), (60, 8, true), (8, 1, true), (6, 1, true), (2, 1, true)] {
            println!("== {rows} rows of {size} MB, noise {noise}");
            let size = size * MB;
            let dir = tempfile::tempdir().unwrap();
            let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(dir.path().join("bucket"))).unwrap();
            // (As on a node of 4 GB.)
            let options = StoreOptions { spill_dir: Some(dir.path().join("spill")), cache_bytes: 32 * MB, memtables_bytes: 16 * MB, work_bytes: 128 * MB, ..Default::default() };
            let store = Store::new(Log::start("test", objects, LogConfig::default()).await.unwrap(), options).unwrap();
            store.create("mysql/a", Duration::ZERO).await.unwrap();
            let db = store.open("mysql/a").await.unwrap();
            let tx = db.begin(TxOptions::default()).unwrap();
            for n in 0..rows {
                let v = value(n, size, noise);
                // (As the engine has it: the value and a little before and after it. Up to 8 MB it is put together.)
                let pieces = Pieces(vec![v.slice(..3), v.slice(3..size - 1), v.slice(size - 1..)]);
                let times = usize::from(size < 8 * MB);
                most("write, beside the row", size, times, tx.load_pieces(key(n as u32), Some(pieces))).await.unwrap();
            }
            // (One of several MB is most of what this database may have in memory: a flush begins beside it, which takes it twice.)
            most("commit", size, if size >= 8 * MB { 1 } else { 5 }, tx.commit()).await.unwrap();
            most("flush", size, 2, db.flush()).await.unwrap();
            let tx = db.begin(TxOptions::default()).unwrap();
            let v = most("read", size, 2, tx.get(&key(0))).await.unwrap().unwrap();
            assert!(v == value(0, size, noise));
            drop((v, tx));
            db.close().await.unwrap();
            drop((db, Arc::clone(&store)));
        }
    });
}

/// How fast rows of some sizes are written and committed. (Not a test: it says what it measured. `--ignored`.)
#[test]
#[ignore]
fn how_fast() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap();
    rt.block_on(async {
        // (Transactions that stay in memory, and those that don't.)
        for (size, rows) in [(100, 20_000), (100, 400_000), (10 << 10, 500), (10 << 10, 20_000), (100 << 10, 2000), (MB, 200), (20 * MB, 10)] {
            let values: Vec<_> = (0..16).map(|n| value(n, size, n % 2 == 0)).collect();
            let mut took = Vec::new();
            for _ in 0..5 {
                let dir = tempfile::tempdir().unwrap();
                let objects = pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory");
                let options = StoreOptions { spill_dir: Some(dir.path().join("spill")), ..Default::default() };
                let store = Store::new(Log::start("test", objects, LogConfig::default()).await.unwrap(), options).unwrap();
                store.create("mysql/a", Duration::ZERO).await.unwrap();
                let db = store.open("mysql/a").await.unwrap();
                let began = std::time::Instant::now();
                let tx = db.begin(TxOptions::default()).unwrap();
                for n in 0..rows as u32 {
                    tx.load(key(n), Some(values[n as usize % 16].clone())).await.unwrap();
                }
                tx.commit().await.unwrap();
                db.flush().await.unwrap();
                took.push(began.elapsed().as_millis());
            }
            took.sort_unstable();
            println!("SPEED {rows} rows of {size} bytes: {took:?} ms");
        }
    });
}
