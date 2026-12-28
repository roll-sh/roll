//! Review rv-log (5c16afa95c): a machine is suspended for some days once a layer is stored and before a state names it.
//! Its clocks are right when it wakes up. The collector, once a day, has found that layer named by nobody, and deleted it a
//! day later. A state that names it now loses what was acknowledged. (Objects that nobody names are only looked for after a
//! database was taken over from a node that hadn't closed it. The clock is the process's: one test a file.)

mod common;

use bytes::Bytes;
use common::S3;
use pg_storage::Objects;
use rand::{Rng, SeedableRng, rngs::StdRng};
use sqlite_store::{Db, PAGE, Store, StoreConfig};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering::SeqCst};
use std::time::Duration;
use tenant_log::{Log, LogConfig, Tuning};

const SOON: Duration = Duration::from_secs(20);
const DAY: Duration = Duration::from_secs(86_400);
const PAGES: u32 = 200;
const OBJECTS: &str = "dblog/t/sqlite/a/o/";

static AHEAD: AtomicI64 = AtomicI64::new(0);

fn now() -> i64 {
    (Tuning::DEFAULT.clock)() + AHEAD.load(SeqCst)
}

async fn node(name: &str, objects: Objects, flush_commits: u64) -> Arc<Store> {
    let log = Log::start(name, objects, LogConfig { min_gap: Duration::ZERO, quarantine: DAY, answer: Duration::from_secs(10), ..Default::default() }).await.unwrap();
    Store::start(log, StoreConfig { flush_commits: flush_commits.try_into().unwrap(), ..Default::default() }).unwrap()
}

fn noise(round: u64, p: u32) -> Bytes {
    let mut b = vec![0; PAGE];
    StdRng::seed_from_u64(round << 32 | u64::from(p)).fill(&mut b[..]);
    b[0] = 13;
    b.into()
}

async fn commit(db: &Db, round: u64, pages: std::ops::RangeInclusive<u32>) {
    let mut w = db.write(None, SOON).await.unwrap();
    w.put(pages.map(|p| (p, noise(round, p))).collect()).await.unwrap();
    let v = w.commit(vec![], PAGES).await.unwrap().version;
    db.durable(v).await.unwrap();
}

/// How many of the pages are wrong after it.
async fn wrong(hours: i64, crashed: bool) -> usize {
    let s3 = S3::new(Duration::ZERO);
    let plain = Objects::over(s3.clone(), "suspended");
    let (one, collector) = (node("one", plain.clone(), 5).await, node("collector", plain.clone(), 5).await);
    one.create("sqlite/a", Duration::ZERO).await.unwrap();
    if crashed {
        let zero = node("zero", plain.clone(), 1000).await;
        let db = zero.open("sqlite/a").await.unwrap();
        for i in 0..6 {
            commit(&db, 100 + i, 1..=1).await;
        }
    }
    let db = one.open_claiming("sqlite/a", true).await.unwrap();
    // The commits are stored, and nothing is on its way to the log any more: only a layer, whose answer comes late. It's stored
    // then, and nothing names it yet.
    let layers = async || plain.list(OBJECTS).await.unwrap().len();
    let had = layers().await;
    s3.stuck.lock().push(("sqlite/a/o/", u64::MAX));
    commit(&db, 1, 1..=PAGES).await;
    for i in 0..4 {
        commit(&db, 2 + i, 1..=1).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    *s3.answers.lock() = Duration::from_millis(1500);
    s3.stuck.lock().clear();
    for _ in 0..1000 {
        if layers().await > had {
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let before = layers().await;
    // The other nodes go on, and collect once a day.
    let (mut gone, mut left) = (0, hours);
    while left > 0 {
        AHEAD.fetch_add(left.min(25) * 3_600_000, SeqCst);
        left -= 25;
        gone += collector.log().collect_garbage().await.unwrap().gone;
    }
    let after = layers().await;
    *s3.answers.lock() = Duration::ZERO;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let names = String::from_utf8(plain.get("dblog/t/sqlite/a/manifest.json").await.unwrap().unwrap().to_vec()).unwrap();
    drop(db);
    let two = node("two", plain.clone(), 5).await;
    let opened = two.open_claiming("sqlite/a", true).await;
    let mut wrong = 0;
    let mut why = None;
    match opened {
        Ok(db) => {
            for p in 1..=PAGES {
                let round = match p {
                    1 => 5,
                    _ => 1,
                };
                match db.snapshot().unwrap().read(&[p]).await {
                    Ok(r) if r[0] == noise(round, p) => {}
                    Ok(_) => wrong += 1,
                    Err(e) => {
                        wrong += 1;
                        why.get_or_insert(e.to_string());
                    }
                }
            }
        }
        Err(e) => {
            wrong = PAGES as usize;
            why = Some(e.to_string());
        }
    }
    println!("taken over {crashed}, suspended for {hours} hours: {had} objects at first, {before} before it, {after} after a collection of {gone}; the state is {} bytes; {wrong} of {PAGES} pages are wrong: {why:?}", names.len());
    wrong
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_machine_that_was_suspended_names_no_layer_that_is_gone() {
    Tuning { clock: now, ..Tuning::DEFAULT }.set();
    let mut all = 0;
    for (hours, crashed) in [(0, true), (11, true), (25, true), (50, true), (75, true), (75, false)] {
        all += wrong(hours, crashed).await;
    }
    assert_eq!(all, 0, "acknowledged pages are lost");
}
