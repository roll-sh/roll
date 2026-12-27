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

/// A parent is deleted, and a little later its branch lets go of a list that names one of the parent's. The
/// parent's goes first. Nobody needs either, so nothing is wrong when the branch's turn comes.
#[tokio::test]
async fn a_list_may_name_one_that_went_before_it() {
    Tuning { clock: || (Tuning::DEFAULT.clock)() + AHEAD.get(), fold: 4, inline: 4, ..Tuning::DEFAULT }.set();
    let later = |by: Duration| AHEAD.set(AHEAD.get() + by.as_millis() as i64);
    let b = Bucket::new(1, Faults::default());
    let log = Log::start("n", b.objects(), LogConfig { quarantine: QUARANTINE, ..quick() }).await.unwrap();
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
