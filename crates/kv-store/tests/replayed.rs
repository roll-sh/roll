//! Review rv-log (5c16afa95c): what a large transaction wrote ahead of its commit is still named after the node died before
//! its next flush, and the next owner stores a state for a large transaction of its own first. (It moves the clock of the
//! process: a file of its own.)

mod common;

use bytes::Bytes;
use common::{Bucket, DAY, Faults, key};
use kv_store::*;
use rand::{Rng, SeedableRng, rngs::StdRng};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering::SeqCst};
use std::time::Duration;
use tenant_log::{Log, LogConfig, Tuning};

static AHEAD: AtomicI64 = AtomicI64::new(0);

fn now() -> i64 {
    (Tuning::DEFAULT.clock)() + AHEAD.load(SeqCst)
}

fn value(n: u32) -> Bytes {
    let mut b = vec![0; 1000];
    StdRng::seed_from_u64(n.into()).fill(&mut b[..]);
    b.into()
}

async fn node(name: &str, bucket: &Arc<Bucket>, dir: &std::path::Path) -> (Arc<Log>, Arc<Store>) {
    let log = Log::start(name, bucket.objects(), LogConfig { min_gap: Duration::ZERO, quarantine: DAY, ..Default::default() }).await.unwrap();
    let options = StoreOptions { cache_bytes: 1, table_bytes: 64 << 10, block_bytes: 4 << 10, inline_bytes: 1 << 10, tx_memory: 32 << 10, spill_dir: Some(dir.join(name)), ..Default::default() };
    (log.clone(), Store::new(log, options).unwrap())
}

async fn write(db: &Db, rows: std::ops::Range<u32>) {
    let tx = db.begin(TxOptions::default()).unwrap();
    for n in rows {
        tx.load(key(n), Some(value(n))).await.unwrap();
    }
    tx.commit().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn an_open_names_what_a_replayed_commit_wrote_ahead() {
    Tuning { clock: now, ..Tuning::DEFAULT }.set();
    let dir = tempfile::tempdir().unwrap();
    let bucket = Bucket::new(1, Faults { latency: Duration::from_millis(6), ..Default::default() });
    let (first, second) = (bucket.another(), bucket.another());
    let (_, store) = node("first", &first, dir.path()).await;
    store.create("mysql/a", Duration::ZERO).await.unwrap();
    let db = store.open("mysql/a").await.unwrap();
    for n in 0..10 {
        write(&db, n * 20..n * 20 + 20).await;
    }
    // Uploads take a second for 100 rows from here on.
    bucket.faults.lock().speed = 100_000;
    // Too large for memory. Its node dies before the flush that follows has written the small ones out.
    write(&db, 200..300).await;
    first.die();
    let (_, store) = node("second", &second, dir.path()).await;
    let db = store.open_claiming("mysql/a", true).await.unwrap();
    // Its state goes no further than the one before, and lets go of nothing that the first one's commit names.
    write(&db, 300..400).await;
    second.die();
    bucket.faults.lock().speed = 0;
    let (log, _) = node("collector", &bucket.another(), dir.path()).await;
    for _ in 0..4 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        AHEAD.fetch_add(DAY.as_millis() as i64 + 60_000, SeqCst);
        log.collect_garbage().await.unwrap();
    }
    let (_, store) = node("third", &bucket.another(), dir.path()).await;
    let db = store.open_claiming("mysql/a", true).await.unwrap();
    let tx = db.begin(TxOptions::default()).unwrap();
    let mut lost = Vec::new();
    for n in (0..200).chain(200..300).chain(300..400) {
        if !matches!(tx.get(&key(n)).await, Ok(Some(v)) if v == value(n)) {
            lost.push(n);
        }
    }
    assert!(lost.is_empty(), "{} acknowledged rows are lost, from {:?}", lost.len(), lost.first());
}
