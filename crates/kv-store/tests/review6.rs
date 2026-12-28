//! A reproduction of a review: what a large transaction wrote ahead of its commit is still named once its database
//! was closed. (It moves the clock of the process: a file of its own.)

mod common;

use bytes::Bytes;
use common::{Bucket, DAY, Faults, key};
use kv_store::*;
use pg_storage::Objects;
use rand::{Rng, SeedableRng, rngs::StdRng};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering::SeqCst};
use std::time::Duration;
use tenant_log::{Log, LogConfig, Tuning};
use tokio::time::sleep;

const MS: Duration = Duration::from_millis(1);
static AHEAD: AtomicI64 = AtomicI64::new(0);

fn now() -> i64 {
    (Tuning::DEFAULT.clock)() + AHEAD.load(SeqCst)
}

async fn node(name: &str, objects: Objects, dir: &std::path::Path) -> (Arc<Log>, Arc<Store>) {
    let log = Log::start(name, objects, LogConfig { min_gap: Duration::ZERO, quarantine: DAY, answer: Duration::from_secs(10), ..Default::default() }).await.unwrap();
    // (Any flush takes all of the flushes' memory: one at a time.)
    let options = StoreOptions { cache_bytes: 1, table_bytes: 64 << 10, block_bytes: 4 << 10, inline_bytes: 1 << 10, tx_memory: 32 << 10, work_bytes: 64 << 10, spill_dir: Some(dir.join(name)), ..Default::default() };
    (log.clone(), Store::new(log, options).unwrap())
}

fn value(n: u32) -> Bytes {
    let mut b = vec![0; 1000];
    StdRng::seed_from_u64(n.into()).fill(&mut b[..]);
    b.into()
}

async fn write(db: &Db, rows: std::ops::Range<u32>) {
    let tx = db.begin(TxOptions::default()).unwrap();
    for n in rows {
        tx.load(key(n), Some(value(n))).await.unwrap();
    }
    tx.commit().await.unwrap();
}

/// What is missing of 1,000 acknowledged rows after a close, and `later`. `busy`: a neighbour is writing tables just then.
async fn missing(busy: bool, history: Duration, later: &[Duration]) -> (Vec<String>, Vec<String>) {
    Tuning { clock: now, ..Tuning::DEFAULT }.set();
    let dir = tempfile::tempdir().unwrap();
    let bucket = Bucket::new(1, Faults::default());
    let objects = Objects::over(bucket.clone(), "review6");
    let (log, store) = node("one", objects.clone(), dir.path()).await;
    for id in ["mysql/a", "mysql/busy"] {
        store.create(id, history).await.unwrap();
    }
    let (db, other) = (store.open("mysql/a").await.unwrap(), store.open("mysql/busy").await.unwrap());
    for n in 0..20 {
        write(&other, n * 20..n * 20 + 20).await;
    }
    for n in 0..10 {
        write(&db, n * 20..n * 20 + 20).await;
    }
    bucket.faults.lock().speed = 100_000;
    // A large transaction: what is in memory begins to be written out, for two seconds.
    write(&db, 200..260).await;
    let before = store.stats().unflushed_bytes;
    // A small one, and another large one.
    write(&db, 260..261).await;
    write(&db, 300..360).await;
    if busy {
        let other = other.clone();
        tokio::spawn(async move { other.flush().await });
    }
    while store.stats().unflushed_bytes + 150_000 > before {
        sleep(MS).await;
    }
    db.close().await.unwrap();
    bucket.faults.lock().speed = 0;
    let m = objects.get("dblog/t/mysql/a/manifest.json").await.unwrap().unwrap();
    let m: serde_json::Value = serde_json::from_slice(&m).unwrap();
    println!("busy {busy}, history {history:?}: closed with a state up to {}, {} objects named, {} there", m["state"]["covered"], m["state"]["refs"].as_array().unwrap().len(), objects.list("dblog/t/mysql/a/o/").await.unwrap().len());
    sleep(MS * 20_000).await;
    let mut held = Vec::new();
    for d in later {
        log.flush().await.unwrap();
        AHEAD.fetch_add(d.as_millis() as i64 + 60_000, SeqCst);
        held.extend(log.collect_garbage().await.unwrap().held);
    }
    let (_, two) = node("two", objects, dir.path()).await;
    let db = two.open("mysql/a").await.unwrap();
    let tx = db.begin(TxOptions::default()).unwrap();
    let mut out = Vec::new();
    for n in (0..261).chain(300..360) {
        match tx.get(&key(n)).await {
            Ok(Some(v)) if v == value(n) => {}
            Ok(v) => out.push(format!("row {n}: {}", v.map_or("nothing", |_| "another"))),
            Err(e) => out.push(format!("row {n}: {e:#}")),
        }
    }
    (out, held)
}

#[tokio::test(start_paused = true)]
async fn a_close_names_what_its_last_commits_wrote_ahead() {
    let mut wrong = Vec::new();
    for (busy, history, later) in [(false, Duration::ZERO, vec![DAY; 3]), (true, Duration::ZERO, vec![DAY; 3]), (true, DAY * 7, vec![DAY; 3]), (true, DAY * 7, vec![DAY * 2; 8])] {
        let (lost, held) = missing(busy, history, &later).await;
        println!("  after {} days: {} rows can't be read; first {:?}; held {held:?}", later.iter().sum::<Duration>().as_secs() / 86_400, lost.len(), lost.first());
        if !lost.is_empty() {
            wrong.push((busy, history, lost.len()));
        }
    }
    assert!(wrong.is_empty(), "acknowledged rows are lost: (a busy neighbour, history, rows) {wrong:?}");
}

/// A table with large values is dropped while a merge reads it, and a state without it is stored before the merge is
/// over. What the merge makes still has its rows, hidden, and would name the object of their values again: one that is
/// deleted by then, if it was a deleted database's.
#[tokio::test(start_paused = true)]
async fn a_merge_names_nothing_again_that_a_drop_let_go_of() {
    let bucket = Bucket::new(1, Faults::default());
    let options = StoreOptions { large_value: 500, inline_bytes: 100, ..Default::default() };
    let (_, store) = common::node(&bucket, options).await;
    store.create("mysql/a", DAY).await.unwrap();
    let db = store.open("mysql/a").await.unwrap();
    let load = async |table: u8, rows: std::ops::Range<u32>, size: usize| {
        let tx = db.begin(TxOptions::default()).unwrap();
        for n in rows {
            tx.load([&[table][..], &n.to_be_bytes()].concat().into(), Some(value(n).slice(..size))).await.unwrap();
        }
        tx.commit().await.unwrap();
    };
    load(2, 0..20, 1000).await;
    db.flush().await.unwrap();
    for n in 0..3 {
        load(1, n * 100..n * 100 + 100, 400).await;
        if n == 2 {
            // The merge that the fourth of them begins takes seconds.
            db.flush().await.unwrap();
            bucket.faults.lock().speed = 20_000;
        } else {
            db.flush().await.unwrap();
        }
    }
    sleep(MS * 200).await;
    let tx = db.begin(TxOptions::default()).unwrap();
    tx.drop_range(&Span::prefix(vec![2])).unwrap();
    tx.commit().await.unwrap();
    bucket.faults.lock().speed = 0;
    db.flush().await.unwrap();
    sleep(MS * 60_000).await;
    // (`DbInner::agrees` has seen every state. A merge that broke off left its four runs.)
    load(1, 300..301, 10).await;
    db.flush().await.unwrap();
    db.close().await.unwrap();
}
