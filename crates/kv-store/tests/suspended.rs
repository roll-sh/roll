//! Review rv-log (5c16afa95c): a machine is suspended for some days while it writes a database out: one table is
//! stored, and no state names it yet. Its clocks are right when it wakes up. The collector, once a day, has found that table
//! named by nobody, and deleted it a day later. A state that names it now loses what was acknowledged.
//! (Objects that nobody names are only looked for after a database was taken over from a node that hadn't closed it.)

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

/// How many of 200 acknowledged rows are lost. `hours`: how long the machine was suspended. `crashed`: it had taken the
/// database over from a node that was gone.
async fn lost(hours: u32, crashed: bool) -> (usize, String) {
    let bucket = Bucket::new(1, Faults { latency: MS * 6, ..Default::default() });
    let config = || LogConfig { min_gap: Duration::ZERO, quarantine: DAY, ..Default::default() };
    let options = || StoreOptions { cache_bytes: 1, table_bytes: 48 << 10, block_bytes: 4 << 10, inline_bytes: 1 << 10, ..Default::default() };
    let its = bucket.another();
    let log = Log::start("one", its.objects(), config()).await.unwrap();
    let store = Store::new(log, options()).unwrap();
    let collector = Log::start("collector", bucket.another().objects(), config()).await.unwrap();
    store.create("mysql/a", Duration::ZERO).await.unwrap();
    if crashed {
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
    let flush = tokio::spawn({
        let db = db.clone();
        async move { db.flush().await }
    });
    let tables = async || bucket.objects().list("dblog/t/mysql/a/o/").await.unwrap().iter().filter(|o| o.0.contains("/o/table-")).count();
    while tables().await == 0 {
        sleep(MS).await;
    }
    // The first is stored, and the others aren't.
    its.hold(Some("/o/table-"));
    sleep(MS * 20).await;
    let before = tables().await;
    assert!(!flush.is_finished() && before < 5, "{before}");
    // The other nodes go on, and collect once a day.
    let (mut gone, mut left) = (0, i64::from(hours));
    while left > 0 {
        AHEAD.fetch_add(left.min(25) * 3_600_000, SeqCst);
        left -= 25;
        gone += collector.collect_garbage().await.unwrap().gone;
    }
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
    (lost, format!("taken over {crashed}, suspended for {hours} hours: {before} tables stored before, {after} after a collection of {gone}; the flush: {flushed:?}; {lost} of 200 acknowledged rows are lost"))
}

#[tokio::test(start_paused = true)]
async fn a_machine_that_was_suspended_names_no_table_that_is_gone() {
    Tuning { clock: now, ..Tuning::DEFAULT }.set();
    let mut wrong = 0;
    for (hours, crashed) in [(0, true), (11, true), (25, true), (50, true), (75, true), (75, false)] {
        let (lost, how) = lost(hours, crashed).await;
        println!("{how}");
        wrong += lost;
    }
    assert_eq!(wrong, 0, "acknowledged rows are lost");
}
