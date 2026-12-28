//! Review rv-log (5c16afa95c): a machine is suspended for some days while the write of a manifest is on its way. That request
//! never arrives. When the machine wakes up, with its clocks right, nobody has answered for long, and the log sends the same
//! manifest again: a new request, with a signature of now. What it names first may have been deleted by then.

mod common;

use bytes::Bytes;
use common::{Bucket, DAY, Faults, key};
use kv_store::*;
use rand::{Rng, SeedableRng, rngs::StdRng};
use std::sync::atomic::{AtomicI64, Ordering::SeqCst};
use std::time::Duration;
use tenant_log::{Log, LogConfig, Tuning};
use tokio::time::sleep;

const MS: Duration = Duration::from_millis(1);
static AHEAD: AtomicI64 = AtomicI64::new(0);

fn now() -> i64 {
    (Tuning::DEFAULT.clock)() + AHEAD.load(SeqCst)
}

fn value(n: u32) -> Bytes {
    let mut b = vec![0; 1000];
    StdRng::seed_from_u64(n.into()).fill(&mut b[..]);
    b.into()
}

/// How many of 200 acknowledged rows are lost.
async fn lost(days: u32) -> (usize, String) {
    let bucket = Bucket::new(1, Faults { latency: MS * 6, ..Default::default() });
    let config = || LogConfig { min_gap: Duration::ZERO, quarantine: DAY, ..Default::default() };
    let options = || StoreOptions { cache_bytes: 1, table_bytes: 48 << 10, block_bytes: 4 << 10, inline_bytes: 1 << 10, ..Default::default() };
    let its = bucket.another();
    let log = Log::start("one", its.objects(), config()).await.unwrap();
    let store = Store::new(log, options()).unwrap();
    let collector = Log::start("collector", bucket.another().objects(), config()).await.unwrap();
    store.create("mysql/a", Duration::ZERO).await.unwrap();
    {
        // Whoever had it didn't close it, so unnamed objects are looked for.
        let died = Store::new(Log::start("zero", bucket.another().objects(), config()).await.unwrap(), options()).unwrap();
        let db = died.open("mysql/a").await.unwrap();
        for n in 1000..1010 {
            let tx = db.begin(TxOptions::default()).unwrap();
            tx.load(key(n), Some(value(n))).await.unwrap();
            tx.commit().await.unwrap();
        }
    }
    let db = store.open_claiming("mysql/a", true).await.unwrap();
    for n in 0..10 {
        let tx = db.begin(TxOptions::default()).unwrap();
        for n in n * 20..n * 20 + 20 {
            tx.load(key(n), Some(value(n))).await.unwrap();
        }
        tx.commit().await.unwrap();
    }
    sleep(MS * 500).await;
    let tables = async || bucket.objects().list("dblog/t/mysql/a/o/").await.unwrap().iter().filter(|o| o.0.contains("/o/table-")).count();
    // All tables are stored, and the manifest that names them waits. That request never arrives.
    its.hold(Some("manifest.json"));
    let flush = tokio::spawn({
        let db = db.clone();
        async move { db.flush().await }
    });
    sleep(MS * 1000).await;
    let before = tables().await;
    its.hangs.store(1, SeqCst);
    its.hold(None);
    sleep(MS * 50).await;
    assert!(!flush.is_finished() && its.hangs.load(SeqCst) == 0, "the write of the manifest is on its way");
    // (No time goes by for the suspended machine: the others' requests take none.)
    bucket.faults.lock().latency = Duration::ZERO;
    let mut gone = 0;
    for _ in 0..days {
        AHEAD.fetch_add(25 * 3_600_000, SeqCst);
        gone += collector.collect_garbage().await.unwrap().gone;
    }
    let after = tables().await;
    assert!(!flush.is_finished());
    let flushed = flush.await.unwrap();
    drop((db, store));
    let two = Log::start("two", bucket.another().objects(), config()).await.unwrap();
    let db = Store::new(two, options()).unwrap().open_claiming("mysql/a", true).await.unwrap();
    let tx = db.begin(TxOptions::default()).unwrap();
    let mut lost = 0;
    for n in 0..200 {
        lost += usize::from(!matches!(tx.get(&key(n)).await, Ok(Some(v)) if v == value(n)));
    }
    (lost, format!("suspended for {days} times 25 hours: {before} tables stored before, {after} after a collection of {gone}; the flush: {flushed:?}; {lost} of 200 acknowledged rows are lost"))
}

#[tokio::test(start_paused = true)]
async fn a_manifest_that_is_sent_again_after_days_names_nothing_that_is_gone() {
    // (Longer than the real 100 ms, so that the test can get in between, and shorter than the wait for an answer, as in life.)
    Tuning { clock: now, patience: Duration::from_secs(3), ..Tuning::DEFAULT }.set();
    let mut wrong = 0;
    for days in [0, 1, 2, 3] {
        let (lost, how) = lost(days).await;
        println!("{how}");
        wrong += lost;
    }
    assert_eq!(wrong, 0, "acknowledged rows are lost");
}
