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
    rt().block_on(a_disk_that_hangs_keeps_nothing_in_memory());
    rt().block_on(what_is_cached_counts_for_what_it_takes());
}

/// Blocks and filters that don't pack are read from object storage in larger parts, of which the cache keeps only them.
async fn what_is_cached_counts_for_what_it_takes() {
    const ROWS: u32 = 16_000;
    let dir = tempfile::tempdir().unwrap();
    let options = StoreOptions { cache_bytes: 8 << 20, disk_cache: Some((dir.path().join("cache"), 2 << 30)), ..Default::default() };
    let store = store_in(dir.path(), options, LogConfig::default()).await;
    store.create("mysql/a", Duration::ZERO).await.unwrap();
    let db = store.open("mysql/a").await.unwrap();
    let tx = db.begin(TxOptions::default()).unwrap();
    for i in 0..ROWS {
        tx.load(key(i), Some(value(i.into(), 2000).slice(..1000))).await.unwrap();
    }
    tx.commit().await.unwrap();
    db.flush().await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    // Twice as much is read as the cache may have.
    let (before, counted) = (NOW.load(Relaxed), store.stats().cache.memory_bytes);
    for scan in [false, true] {
        let tx = db.begin(TxOptions::default()).unwrap();
        if scan {
            assert_eq!(all(&tx).await.len(), ROWS as usize);
        } else {
            for i in (0..ROWS).step_by(11) {
                assert_eq!(tx.get(&key(i)).await.unwrap().unwrap().len(), 1000);
            }
        }
        drop(tx);
        tokio::time::sleep(Duration::from_millis(500)).await;
        let (takes, says) = (NOW.load(Relaxed) - before, store.stats().cache.memory_bytes - counted);
        println!("{} fill the cache with {} KB, counted {} KB", if scan { "scans" } else { "reads by key" }, takes >> 10, says >> 10);
        assert!(says > 6 << 20 && takes * 5 < says * 6, "{takes} bytes taken, {says} counted");
    }
}

/// Without the bound that is all of the 40 values of 2 MB.
async fn a_disk_that_hangs_keeps_nothing_in_memory() {
    let without = LargeReads::new(2, 4, 10, 2 << 20, false).await.read().await;
    let reads = LargeReads::new(2, 4, 10, 2 << 20, true).await;
    let with = reads.read().await;
    println!("40 values of 2 MB, (MB at most, requests): {without:?} without a disk, {with:?} beside one that hangs");
    assert!(with.0 < 48, "{} MB", with.0);
    // What isn't cached is asked for as often as if there were no cache.
    assert!(with.1 <= without.1, "{} requests, and {} without a disk", with.1, without.1);
    // It comes back, and takes what is read from then on.
    reads.comes_back().await;
    for n in 0..5 {
        let mut tries = 0;
        while reads.asked_for(n).await > 0 {
            tries += 1;
            assert!(tries < 200, "value {n} isn't cached");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// Large values that nobody has read yet, by connections that read `each` of them one after the other.
///
/// The disk hangs because the files that the cache writes first are pipes.
struct LargeReads {
    dir: tempfile::TempDir,
    store: Arc<Store>,
    dbs: Vec<Db>,
    connections: usize,
    each: usize,
    size: usize,
}

impl LargeReads {
    async fn new(owners: usize, connections: usize, each: usize, size: usize, hangs: bool) -> LargeReads {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache");
        std::fs::create_dir(&cache).unwrap();
        let options = StoreOptions { cache_bytes: 64 << 20, disk_cache: hangs.then_some((cache, 2 << 30)), ..Default::default() };
        let store = store_in(dir.path(), options, LogConfig::default()).await;
        let mut dbs = Vec::new();
        for o in 0..owners {
            let id = format!("mysql/o{o}");
            store.create(&id, Duration::ZERO).await.unwrap();
            dbs.push(store.open(&id).await.unwrap());
        }
        let reads = LargeReads { dir, store, dbs, connections, each, size };
        if hangs {
            assert!(std::process::Command::new("mkfifo").args(reads.pipes()).status().unwrap().success());
        }
        for n in 0..connections * each {
            let tx = reads.db(n).begin(TxOptions::default()).unwrap();
            let mut x = (n as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let noise = std::iter::repeat_with(|| { x ^= x << 13; x ^= x >> 7; x ^= x << 17; x.to_le_bytes() }).take(size / 8);
            tx.load(key(n as u32), Some(noise.flatten().collect::<Vec<_>>().into())).await.unwrap();
            tx.commit().await.unwrap();
        }
        // Nothing of the store's own is under way while they are read.
        for db in &reads.dbs {
            db.flush().await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        reads
    }

    /// (No other store of this program has a disk cache: its files are numbered from 0.)
    fn pipes(&self) -> Vec<std::path::PathBuf> {
        (0..self.connections * self.each + 100).map(|n| self.dir.path().join(format!("cache/tmp-{}-{n}", std::process::id()))).collect()
    }

    fn db(&self, n: usize) -> &Db {
        &self.dbs[n / self.each % self.dbs.len()]
    }

    async fn get(&self, n: usize) {
        let tx = self.db(n).begin(TxOptions::default()).unwrap();
        assert_eq!(tx.get(&key(n as u32)).await.unwrap().unwrap().len(), self.size);
    }

    /// How often object storage is asked for one of them.
    async fn asked_for(&self, n: usize) -> u64 {
        let before = self.store.stats().cache.gets;
        self.get(n).await;
        self.store.stats().cache.gets - before
    }

    /// What there is in memory for it at most, in MB, and how often object storage is asked.
    async fn read(&self) -> (usize, u64) {
        let (before, asked) = (NOW.load(Relaxed), self.store.stats().cache.gets);
        MOST.store(before, Relaxed);
        futures::future::join_all((0..self.connections).map(|c| async move {
            for n in c * self.each..(c + 1) * self.each {
                self.get(n).await;
            }
        }))
        .await;
        let most = (MOST.load(Relaxed) - before) >> 20;
        (most, self.store.stats().cache.gets - asked)
    }

    /// Whoever writes to a pipe goes on, with an error. From here on there are files.
    async fn comes_back(&self) {
        use std::os::unix::fs::OpenOptionsExt;
        let ends: Vec<_> = self.pipes().iter().filter_map(|p| std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(p).ok()).collect();
        self.pipes().iter().for_each(|p| drop(std::fs::remove_file(p)));
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(ends);
    }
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
