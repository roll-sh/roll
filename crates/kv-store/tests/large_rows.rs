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

/// What `f` takes at most, beside what was there before.
async fn most<T>(what: &str, size: usize, f: impl Future<Output = T>) -> T {
    let before = NOW.load(Relaxed);
    MOST.store(before, Relaxed);
    let r = f.await;
    let most = MOST.load(Relaxed) - before;
    println!("{what}: {} MB at most, {:.1} times {} MB; {} MB stay", most / MB, most as f64 / size as f64, size / MB, NOW.load(Relaxed).saturating_sub(before) / MB);
    r
}

#[test]
fn large_rows() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap();
    rt.block_on(async {
        for (size, rows, noise) in [(60, 1, true), (60, 1, false), (60, 8, true), (8, 1, true), (2, 1, true)] {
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
                most("write, beside the row", size, tx.load(key(n as u32), Some(v))).await.unwrap();
            }
            most("commit", size, tx.commit()).await.unwrap();
            most("flush", size, db.flush()).await.unwrap();
            let tx = db.begin(TxOptions::default()).unwrap();
            let v = most("read", size, tx.get(&key(0))).await.unwrap().unwrap();
            assert!(v == value(0, size, noise));
            drop((v, tx));
            db.close().await.unwrap();
            drop((db, Arc::clone(&store)));
        }
    });
}
