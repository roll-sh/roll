//! What the store costs: `cargo run --release -p kv-store --example bench`. Object storage is in
//! memory, so the times are the store's own; what S3 would add is printed as requests. Under a minute.

#[path = "../tests/common/mod.rs"]
mod common;

use bytes::Bytes;
use common::*;
use kv_store::*;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tenant_log::{Log, LogConfig};

const ROWS: u32 = 1_000_000;

fn row(n: u32) -> Bytes {
    let mut x = u64::from(n) + 1;
    let half: Vec<u8> = (0..50).map(|_| { x = x.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f); (x >> 56) as u8 }).collect();
    // Half of a row packs well.
    [&half[..], &[b'x'; 50]].concat().into()
}

fn begin(db: &Db) -> Tx {
    db.begin(TxOptions::default()).unwrap()
}

fn say(what: &str, n: u64, took: Duration) {
    println!("{what:<44} {:>10.0}/s {:>9.2} us each", n as f64 / took.as_secs_f64(), took.as_secs_f64() * 1e6 / n as f64);
}

fn shuffled(i: u32) -> u32 {
    (u64::from(i) * 7_368_787 % u64::from(ROWS)) as u32
}

async fn reads(db: &Db, n: u32, what: &str) {
    let tx = begin(db);
    let t = Instant::now();
    for i in 0..n {
        assert!(tx.get(&key(shuffled(i))).await.unwrap().is_some());
    }
    say(what, n.into(), t.elapsed());
}

async fn scan(db: &Db, what: &str) {
    let tx = begin(db);
    let t = Instant::now();
    let mut c = tx.scan(index().into(), ScanOptions::default()).unwrap();
    let mut n = 0;
    loop {
        let b = c.next_batch().await.unwrap();
        if b.is_empty() {
            break;
        }
        n += b.iter().map(|(_, v)| usize::from(v.len() == 100)).sum::<usize>() as u64;
    }
    assert_eq!(n, u64::from(ROWS));
    say(what, n, t.elapsed());
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() {
    let options = StoreOptions { cache_bytes: 512 << 20, ..Default::default() };
    let (bucket, store, db) = database(options.clone()).await;

    let t = Instant::now();
    for from in (0..ROWS).step_by(10_000) {
        let tx = begin(&db);
        for i in from..from + 10_000 {
            insert(&tx, i, row(i)).await.unwrap();
        }
        tx.commit().await.unwrap();
    }
    say("inserts, 10,000 a transaction", ROWS.into(), t.elapsed());
    db.flush().await.unwrap();

    reads(&db, 300_000, "point reads, the first time each").await;
    reads(&db, 300_000, "point reads, in memory").await;
    scan(&db, "scan, in memory").await;

    let t = Instant::now();
    for i in 0..100_000 {
        let tx = begin(&db);
        tx.get_locked(&index(), &key(shuffled(i)), LockMode::Exclusive, OnLocked::Wait).await.unwrap().unwrap();
        tx.update(key(shuffled(i)), row(i)).await.unwrap();
        tx.rollback().await;
    }
    say("begin, lock, update, roll back", 100_000, t.elapsed());

    let tx = begin(&db);
    let t = Instant::now();
    let all = LockScan { index: index(), range: index().into(), direction: Direction::Forward, mode: LockMode::Exclusive, on_locked: OnLocked::Wait, semi_consistent: false };
    let mut c = tx.scan_locked(all).unwrap();
    for _ in 0..200_000 {
        c.next().await.unwrap().unwrap();
    }
    say("locking scan", 200_000, t.elapsed());
    drop((c, tx));

    db.close().await.unwrap();
    drop((db, store));
    let (log, store) = node(&bucket, options.clone()).await;
    let t = Instant::now();
    let db = store.open("mysql/a").await.unwrap();
    begin(&db).get(&key(500_000)).await.unwrap().unwrap();
    println!("{:<44} {:>9.2} ms, {:?}", "open and read a row", t.elapsed().as_secs_f64() * 1e3, log.stats());
    scan(&db, "scan, cold").await;
    let got = log.stats();
    println!("{:<44} {} requests, {} MB", "  all of it read", got.gets, got.bytes_got >> 20);
    db.close().await.unwrap();
    drop((db, store));

    // With the log's own spacing of uploads, as on a node.
    println!("\ncommits of one row for 3 s each, uploads at least 50 ms apart; $5 a million PUTs");
    for (databases, writers) in [(1, 1), (1, 100), (100, 1)] {
        commits(databases, writers, options.clone()).await;
    }
}

async fn commits(databases: u32, writers: u32, options: StoreOptions) {
    let bucket = Bucket::new(1, Faults::default());
    let log: Arc<Log> = Log::start("bench", bucket.objects(), LogConfig::default()).await.unwrap();
    let store = Store::new(log.clone(), options).unwrap();
    let mut dbs = Vec::new();
    for n in 0..databases {
        let id = format!("mysql/{n}");
        store.create(&id, DAY).await.unwrap();
        dbs.push(store.open(&id).await.unwrap());
    }
    let before = log.stats().puts;
    let end = Instant::now() + Duration::from_secs(3);
    let tasks: Vec<_> = dbs
        .iter()
        .flat_map(|db| (0..writers).map(move |w| (db.clone(), w)))
        .map(|(db, w)| {
            tokio::spawn(async move {
                let mut n = 0u32;
                while Instant::now() < end {
                    let tx = begin(&db);
                    insert(&tx, w << 20 | n, row(n)).await.unwrap();
                    tx.commit().await.unwrap();
                    n += 1;
                }
                u64::from(n)
            })
        })
        .collect();
    let mut n = 0;
    for t in tasks {
        n += t.await.unwrap();
    }
    let puts = log.stats().puts - before;
    println!("{databases:>4} databases, {writers:>3} writers each: {:>7.0} commits/s, {puts} PUTs, ${:.2} a million commits", n as f64 / 3.0, puts as f64 * 5.0 / n as f64);
}
