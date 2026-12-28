//! A large commit writes its layers before it, and is acknowledged from the log. However its database goes to sleep then, at whatever
//! moment, and whoever holds its flush or its merge back, those layers are named until nobody needs them.
//! (The clock is the process's: one test a file. rv-kv found the like lost in kv-store.)

mod common;

use bytes::Bytes;
use parking_lot::Mutex;
use common::S3;
use pg_storage::Objects;
use rand::{Rng, SeedableRng, rngs::StdRng};
use sqlite_store::{At, Db, PAGE, Store, StoreConfig};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering::SeqCst};
use std::time::Duration;
use tenant_log::{Log, LogConfig, Tuning};
use tokio::time::sleep;

const SOON: Duration = Duration::from_secs(20);
const DAY: Duration = Duration::from_secs(86_400);
const TRIP: Duration = Duration::from_millis(25);
const PAGES: u32 = 120;

static AHEAD: AtomicI64 = AtomicI64::new(0);

fn now() -> i64 {
    (Tuning::DEFAULT.clock)() + AHEAD.load(SeqCst)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    Close,
    /// The node goes down.
    CloseSoon,
    /// Whoever closes it gives up in the middle: the hard bound of a stop.
    CutOff,
    Crash,
    /// Another node takes it over while it's open here.
    Moved,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Held {
    Nothing,
    /// From some moment on what gathers its small commits can't be stored for a while.
    Flush,
    /// A neighbour's merge has the only place there is, and hangs.
    Merge,
}

async fn node(name: &str, objects: Objects) -> Arc<Store> {
    let log = Log::start(name, objects, LogConfig { min_gap: Duration::ZERO, quarantine: DAY, answer: Duration::from_secs(10), ..Default::default() }).await.unwrap();
    Store::start(log, StoreConfig { memory_bytes: 1 << 20, flush_commits: 5, spill_bytes: 40 * PAGE, merges: 1, ..Default::default() }).unwrap()
}

fn noise(round: u64, p: u32) -> Bytes {
    static MADE: Mutex<BTreeMap<(u64, u32), Bytes>> = Mutex::new(BTreeMap::new());
    let make = || {
        let mut b = vec![0; PAGE];
        StdRng::seed_from_u64(round << 32 | u64::from(p)).fill(&mut b[..]);
        b[0] = 13;
        b.into()
    };
    MADE.lock().entry((round, p)).or_insert_with(make).clone()
}

/// What was acknowledged: which round's each page is, after each version.
#[derive(Default)]
struct Told {
    round: u64,
    pages: BTreeMap<u32, u64>,
    versions: Vec<(u64, BTreeMap<u32, u64>)>,
}

impl Told {
    async fn commit(&mut self, db: &Db, pages: std::ops::RangeInclusive<u32>) {
        self.round += 1;
        let mut w = db.write(None, SOON).await.unwrap();
        w.put(pages.clone().map(|p| (p, noise(self.round, p))).collect()).await.unwrap();
        let v = w.commit(vec![], PAGES).await.unwrap().version;
        db.durable(v).await.unwrap();
        self.pages.extend(pages.map(|p| (p, self.round)));
        self.versions.push((v, self.pages.clone()));
    }
}

/// The pages that aren't what they were.
async fn wrong(db: &Db, pages: &BTreeMap<u32, u64>) -> Vec<String> {
    let mut out = Vec::new();
    let now = db.snapshot().unwrap();
    let all: Vec<u32> = pages.keys().copied().collect();
    if now.read(&all).await.is_ok_and(|r| r.iter().zip(pages).all(|(image, (p, round))| *image == noise(*round, *p))) {
        return out;
    }
    for (p, round) in pages {
        match now.read(&[*p]).await {
            Ok(r) if r[0] == noise(*round, *p) => {}
            Ok(_) => out.push(format!("page {p} is another")),
            Err(e) => out.push(format!("page {p}: {e}")),
        }
    }
    out
}

/// What is lost, and whether a large commit was only in the log when the end began.
async fn play(end: End, held: Held, history: Duration, wait: Duration) -> (Vec<String>, bool) {
    let s3 = S3::new(TRIP);
    let objects = Objects::over(s3.clone(), "asleep");
    let (one, two) = (node("one", objects.clone()).await, node("two", objects.clone()).await);
    for id in ["sqlite/a", "sqlite/busy"] {
        one.create(id, history).await.unwrap();
    }
    let db = one.open("sqlite/a").await.unwrap();
    let mut told = Told::default();
    told.commit(&db, 1..=PAGES).await;
    db.settled().await;
    // (These go into the manifest, then it writes to the log. A few are only there, below what comes.)
    for _ in 0..8 {
        told.commit(&db, 1..=2).await;
    }
    db.settled().await;
    // (More than goes into the manifest.)
    told.commit(&db, 3..=22).await;
    let neighbour = if held == Held::Merge {
        let other = one.open("sqlite/busy").await.unwrap();
        Told::default().commit(&other, 1..=PAGES).await;
        s3.stuck.lock().push(("sqlite/busy/o/", u64::MAX));
        Some(other)
    } else {
        None
    };
    // Large, small, and large again: with some of the log between them.
    told.commit(&db, 1..=80).await;
    if held == Held::Flush {
        sleep(wait).await;
        s3.stuck.lock().push(("sqlite/a/o/", 100 << 10));
    }
    told.commit(&db, 5..=24).await;
    told.commit(&db, 81..=PAGES).await;
    let head = told.versions.last().unwrap().0;
    let covered = async || {
        let m = objects.get("dblog/t/sqlite/a/manifest.json").await.unwrap().unwrap();
        serde_json::from_slice::<serde_json::Value>(&m).unwrap()["state"]["covered"].as_u64().unwrap()
    };
    sleep(if held == Held::Flush { Duration::from_secs(1) } else { wait }).await;
    let only_log = covered().await < head;
    let free = tokio::spawn({
        let s3 = s3.clone();
        async move {
            sleep(Duration::from_secs(2)).await;
            s3.stuck.lock().clear();
        }
    });
    match end {
        End::Close => db.close().await.unwrap(),
        End::CloseSoon => db.close_soon().await.unwrap(),
        End::CutOff => _ = tokio::time::timeout(wait * 2 + TRIP, db.close_soon()).await,
        End::Crash => {}
        End::Moved => {
            let there = two.open_claiming("sqlite/a", true).await.unwrap();
            assert_eq!(wrong(&there, &told.pages).await, Vec::<String>::new());
            there.close().await.unwrap();
            _ = db.close().await;
        }
    }
    drop(db);
    free.await.unwrap();
    drop(neighbour);
    // Days later, and after it woke up in between: once only read, once written.
    let mut lost = Vec::new();
    for wakes in 0..3 {
        for _ in 0..2 {
            sleep(SOON).await;
            one.log().flush().await.unwrap();
            two.log().flush().await.unwrap();
            AHEAD.fetch_add(DAY.as_millis() as i64 + 60_000, SeqCst);
            let c = one.log().collect_garbage().await.unwrap();
            lost.extend(c.held);
        }
        let db = two.open("sqlite/a").await.unwrap();
        lost.extend(wrong(&db, &told.pages).await.into_iter().map(|w| format!("after {} days: {w}", wakes * 2 + 2)));
        if wakes == 1 && lost.is_empty() {
            told.commit(&db, 7..=7).await;
        }
        if wakes == 0 && !history.is_zero() {
            for (v, pages) in told.versions.iter().rev().take(4) {
                let id = format!("sqlite/v{v}");
                two.branch("sqlite/a", &id, At::Lsn(*v), Duration::ZERO).await.unwrap();
                let then = two.open(&id).await.unwrap();
                lost.extend(wrong(&then, pages).await.into_iter().map(|w| format!("restored to {v}: {w}")));
            }
        }
        db.close().await.unwrap();
    }
    (lost, only_log)
}

#[tokio::test(start_paused = true)]
async fn what_a_large_commit_wrote_ahead_is_named_however_it_goes_to_sleep() {
    Tuning { clock: now, ..Tuning::DEFAULT }.set();
    let (mut bad, mut only_log, mut played) = (Vec::new(), BTreeMap::new(), 0);
    for end in [End::Close, End::CloseSoon, End::CutOff, End::Crash, End::Moved] {
        for held in [Held::Nothing, Held::Flush, Held::Merge] {
            for history in [Duration::ZERO, DAY * 7] {
                for step in 0..8 {
                    let (lost, log) = play(end, held, history, TRIP * step).await;
                    played += 1;
                    *only_log.entry(format!("{end:?} {held:?}")).or_insert(0) += u32::from(log);
                    if !lost.is_empty() {
                        bad.push(format!("{end:?}, {held:?} held back, {} days of history, step {step}: {} lost, first {}", history.as_secs() / 86_400, lost.len(), lost[0]));
                    }
                }
            }
        }
    }
    println!("{played} played; with a large commit only in the log at the end: {only_log:?}");
    assert!(bad.is_empty(), "{} of {played} lost something:\n{}", bad.len(), bad.join("\n"));
    assert!(only_log.values().all(|n| *n > 0), "{only_log:?}");
}
