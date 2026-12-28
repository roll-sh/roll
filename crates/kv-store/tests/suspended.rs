//! Review rv-log (5c16afa95c): a machine is suspended for more than a day while it writes a database out: one table is
//! stored, and no state names it yet. Its clocks are right when it wakes up. The collector has deleted that table by then,
//! as nobody named it for longer than the quarantine. A state that names it now loses what was acknowledged.
//!
//! (Not run to its end yet: the cloud machines went away in the middle of the first run.)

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

/// How many of 200 acknowledged rows are lost. `hours`: how long the machine was suspended.
async fn lost(hours: u32) -> (usize, String) {
    let bucket = Bucket::new(1, Faults { latency: MS * 6, ..Default::default() });
    let config = || LogConfig { min_gap: Duration::ZERO, quarantine: DAY, ..Default::default() };
    let options = || StoreOptions { cache_bytes: 1, table_bytes: 48 << 10, block_bytes: 4 << 10, inline_bytes: 1 << 10, ..Default::default() };
    let its = bucket.another();
    let log = Log::start("one", its.objects(), config()).await.unwrap();
    let store = Store::new(log, options()).unwrap();
    let collector = Log::start("collector", bucket.another().objects(), config()).await.unwrap();
    store.create("mysql/a", Duration::ZERO).await.unwrap();
    let db = store.open("mysql/a").await.unwrap();
    for n in 0..10 {
        let tx = db.begin(TxOptions::default()).unwrap();
        for n in n * 20..n * 20 + 20 {
            tx.load(key(n), Some(value(n))).await.unwrap();
        }
        tx.commit().await.unwrap();
    }
    let flush = tokio::spawn({
        let db = db.clone();
        async move { db.flush().await }
    });
    let tables = async || bucket.objects().list("dblog/t/mysql/a/o/table-").await.unwrap().len();
    while tables().await == 0 {
        sleep(MS).await;
    }
    // The first is stored, and the others aren't.
    its.hold(Some("/o/table-"));
    sleep(MS * 20).await;
    let before = tables().await;
    assert!(!flush.is_finished() && before < 5, "{before}");
    AHEAD.fetch_add(i64::from(hours) * 3_600_000, SeqCst);
    let gone = collector.collect_garbage().await.unwrap().gone;
    let after = tables().await;
    its.hold(None);
    let flushed = flush.await.unwrap();
    drop((db, store));
    let two = Log::start("two", bucket.another().objects(), config()).await.unwrap();
    let db = Store::new(two, options()).unwrap().open("mysql/a").await.unwrap();
    let tx = db.begin(TxOptions::default()).unwrap();
    let mut lost = 0;
    for n in 0..200 {
        lost += usize::from(!matches!(tx.get(&key(n)).await, Ok(Some(v)) if v == value(n)));
    }
    (lost, format!("suspended for {hours} hours: {before} tables stored before, {after} after a collection of {gone}; the flush: {flushed:?}; {lost} of 200 acknowledged rows are lost"))
}

#[tokio::test(start_paused = true)]
async fn a_machine_that_was_suspended_names_no_table_that_is_gone() {
    Tuning { clock: now, ..Tuning::DEFAULT }.set();
    let mut wrong = 0;
    for hours in [0, 11, 25, 72] {
        let (lost, how) = lost(hours).await;
        println!("{how}");
        wrong += lost;
    }
    assert_eq!(wrong, 0, "acknowledged rows are lost");
}
