//! A machine is suspended for more than a day while it writes a database out: one table is
//! stored, and no state names it yet. Its clocks are right when it wakes up. The collector has deleted that table by then,
//! as nobody named it for longer than the quarantine. A state that names it now loses what was acknowledged.
//! So the state is refused, the database ends, and its next open writes that table anew. (Found by rv-log.)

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

/// How many of 200 acknowledged rows are lost. `hours`: how long the machine was suspended. The collector makes a pass
/// every six of them. It looks for what nobody names once an owner died, so one did.
async fn lost(hours: u32) -> (usize, String) {
    let bucket = Bucket::new(1, Faults { latency: MS * 6, ..Default::default() });
    let config = || LogConfig { min_gap: Duration::ZERO, quarantine: DAY, ..Default::default() };
    let options = || StoreOptions { cache_bytes: 1, table_bytes: 48 << 10, block_bytes: 4 << 10, inline_bytes: 1 << 10, ..Default::default() };
    let its = bucket.another();
    let log = Log::start("one", its.objects(), config()).await.unwrap();
    let store = Store::new(log.clone(), options()).unwrap();
    let collector = Log::start("collector", bucket.another().objects(), config()).await.unwrap();
    store.create("mysql/a", Duration::ZERO).await.unwrap();
    let db = store.open("mysql/a").await.unwrap();
    let mut db = db;
    for n in 0..10 {
        if n == 5 {
            // (Not closed.)
            drop(db);
            db = store.open("mysql/a").await.unwrap();
        }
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
    // (Storage lists whole directories only.)
    let tables = async || bucket.objects().list("dblog/t/mysql/a/o/").await.unwrap().iter().filter(|o| o.0.contains("/table-")).count();
    for _ in 0..10_000 {
        if tables().await > 0 {
            break;
        }
        sleep(MS).await;
    }
    // The first is stored, and the others aren't.
    its.hold(Some("/o/table-"));
    sleep(MS * 20).await;
    let before = tables().await;
    assert!(!flush.is_finished() && (1..5).contains(&before), "{before}");
    log.flush().await.unwrap();
    let mut gone = 0;
    for _ in 0..hours / 6 {
        AHEAD.fetch_add(6 * 3_600_000, SeqCst);
        gone += collector.collect_garbage().await.unwrap().gone;
    }
    let after = tables().await;
    assert_eq!(after == 0, hours >= 72, "after {hours} hours {after} of {before} tables are there");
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
    for hours in [0, 6, 24, 72, 120] {
        let (lost, how) = lost(hours).await;
        println!("{how}");
        wrong += lost;
    }
    assert_eq!(wrong, 0, "acknowledged rows are lost");
}
