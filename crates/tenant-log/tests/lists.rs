//! Lists of the log's own that name each other, across a tenant and its branch: a long history folds pieces into
//! lists, and those into others. Here four pieces are enough for one.

mod common;

use common::*;
use std::cell::Cell;
use std::sync::Arc;
use std::time::Duration;
use tenant_log::*;

const LONG: Duration = Duration::from_secs(7 * 86_400);
const QUARANTINE: Duration = Duration::from_secs(1000);

thread_local! {
    /// How far the wall clock is ahead (ms).
    static AHEAD: Cell<i64> = const { Cell::new(0) };
}

/// Wakes with one commit each and no new state: each leaves a piece of its own.
async fn wakes(log: &Arc<Log>, id: &str, n: u64) {
    for i in 0..n {
        let t = log.open(id).await.unwrap().tenant;
        let lsn = t.append(&[format!("commit {i}").as_bytes()]).unwrap();
        t.durable(lsn).await.unwrap();
        t.close().await.unwrap();
    }
}

async fn start(b: &Arc<Bucket>) -> Arc<Log> {
    Tuning { clock: || (Tuning::DEFAULT.clock)() + AHEAD.get(), fold: 4, inline: 4, ..Tuning::DEFAULT }.set();
    Log::start("n", b.objects(), LogConfig { quarantine: QUARANTINE, ..quick() }).await.unwrap()
}

fn later(by: Duration) {
    AHEAD.set(AHEAD.get() + by.as_millis() as i64);
}

/// All that it has becomes its history, and that is over a second later.
async fn lets_go(log: &Arc<Log>, id: &str, covered: Lsn) {
    let t = log.open(id).await.unwrap().tenant;
    t.advance(state(covered, &[])).await.unwrap();
    t.close().await.unwrap();
    log.set_retention(id, Duration::from_secs(1)).await.unwrap();
    log.flush().await.unwrap();
}

/// A parent is deleted, and a little later its branch lets go of a list that names one of the parent's. The
/// parent's goes first. Nobody needs either, so nothing is wrong when the branch's turn comes.
#[tokio::test]
async fn a_list_may_name_one_that_went_before_it() {
    let b = Bucket::new(1, Faults::default());
    let log = start(&b).await;
    log.create("kv/a", state(0, &[]), LONG).await.unwrap();
    wakes(&log, "kv/a", 12).await;
    log.branch("kv/a", "kv/b", At::Now, LONG).await.unwrap();
    wakes(&log, "kv/b", 12).await;
    // Now all of that is its history.
    let t = log.open("kv/b").await.unwrap().tenant;
    t.advance(state(24, &[])).await.unwrap();
    t.close().await.unwrap();
    let keys = async |of: &str| b.objects().list(of).await.unwrap().into_iter().map(|o| o.0).collect::<Vec<_>>();
    let mut names = false;
    for k in keys("dblog/t/kv/b/h/").await.iter().filter(|k| k.ends_with(".index")) {
        let raw = zstd::decode_all(&b.objects().get(k).await.unwrap().unwrap()[..]).unwrap();
        let text = String::from_utf8(raw).unwrap();
        names |= text.contains("dblog/t/kv/a/h/") && text.contains(".index");
    }
    assert!(names, "a list of the branch is to name one of the parent's");

    log.set_retention("kv/b", Duration::from_secs(1)).await.unwrap();
    log.flush().await.unwrap();
    later(QUARANTINE / 10);
    log.delete("kv/a").await.unwrap();
    log.flush().await.unwrap();
    // The branch gives its history up, then the parent's lists go, then the branch's.
    for _ in 0..12 {
        later(QUARANTINE / 2);
        assert_eq!(log.collect_garbage().await.unwrap().held, Vec::<String>::new());
    }
    // (Its manifest stays while a branch comes from there.)
    assert_eq!(keys("dblog/t/kv/a/h/").await, Vec::<String>::new());
    assert_eq!(keys("dblog/t/kv/b/h/").await, Vec::<String>::new());
    assert_eq!(texts(&mut log.open("kv/b").await.unwrap()).await, Vec::<String>::new());
}

/// A deleted tenant's list names objects of the parent's, which lives on and let go of them long ago. They go with the list, whichever
/// comes first: the turn of the deleted tenant, or that of the list once the last that needed it let go of it.
#[tokio::test]
async fn a_deleted_tenants_list_takes_along_what_only_it_needed() {
    let b = Bucket::new(2, Faults::default());
    let log = start(&b).await;
    let keys = async |of: &str| b.objects().list(of).await.unwrap().into_iter().map(|o| o.0).collect::<Vec<_>>();
    log.create("kv/a", state(0, &[]), LONG).await.unwrap();
    // (Three pieces: too few for a list of its own.)
    wakes(&log, "kv/a", 3).await;
    log.branch("kv/a", "kv/b", At::Now, LONG).await.unwrap();
    wakes(&log, "kv/b", 12).await;
    log.branch("kv/b", "kv/c", At::Now, LONG).await.unwrap();
    lets_go(&log, "kv/a", 3).await;
    for _ in 0..4 {
        later(QUARANTINE);
        assert_eq!(log.collect_garbage().await.unwrap().held, Vec::<String>::new());
    }
    assert!(!keys("dblog/t/kv/a/h/").await.is_empty(), "the branches need them");

    log.delete("kv/b").await.unwrap();
    later(QUARANTINE / 10);
    lets_go(&log, "kv/c", 15).await;
    later(QUARANTINE / 10);
    for _ in 0..30 {
        assert_eq!(log.collect_garbage().await.unwrap().held, Vec::<String>::new());
        later(QUARANTINE / 10);
    }
    assert_eq!(keys("dblog/t/kv/b/h/").await, Vec::<String>::new());
    assert_eq!(keys("dblog/t/kv/a/h/").await, Vec::<String>::new());
}
