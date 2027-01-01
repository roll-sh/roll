//! What callers rely on, one by one. Time is virtual where object storage has a latency, so a
//! number of round trips is exact.

mod common;

use bytes::Bytes;
use common::{Parts, S3, node};
use pg_storage::Objects;
use rand::{Rng, SeedableRng, rngs::StdRng};
use sqlite_store::{Db, Error, MAX_PAGES, PAGE, Store, StoreConfig};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

const SOON: Duration = Duration::from_secs(20);
const DAY: Duration = Duration::from_secs(86_400);
const TRIP: Duration = Duration::from_millis(25);

fn image(v: u8) -> Bytes {
    // Noise, or nothing would be left of it once compressed.
    let mut b: Vec<u8> = (0..PAGE).map(|i| (i as u32).wrapping_mul(0x9e37_79b1).rotate_left(u32::from(v) % 31) as u8).collect();
    b[0] = 13;
    b[1] = v;
    b.into()
}

async fn fresh(s3: &Arc<S3>, bucket: &str, cfg: StoreConfig) -> (Arc<Store>, Db) {
    let store = node(s3, bucket, cfg).await;
    store.create("sqlite/a", DAY).await.unwrap();
    let db = store.open("sqlite/a").await.unwrap();
    (store, db)
}

async fn commit(db: &Db, pages: impl IntoIterator<Item = (u32, Bytes)>, count: u32) -> u64 {
    let mut w = db.write(None, SOON).await.unwrap();
    w.put(pages.into_iter().collect()).await.unwrap();
    let v = w.commit(vec![], count).await.unwrap().version;
    db.durable(v).await.unwrap();
    v
}

#[tokio::test]
async fn one_writer_at_a_time_and_readers_never_wait() {
    let (_store, db) = fresh(&S3::new(Duration::ZERO), "writers", StoreConfig::default()).await;
    commit(&db, [(1, image(1))], 1).await;
    let before = db.snapshot().unwrap();
    let mut w = db.write(Some(1), SOON).await.unwrap();
    assert!(matches!(db.write(None, Duration::from_millis(20)).await, Err(Error::Busy)));
    w.put(vec![(1, image(2))]).await.unwrap();
    assert_eq!(db.snapshot().unwrap().read(&[1]).await.unwrap()[0], image(1), "not before the commit");

    // The next in the queue starts from the commit, though it isn't durable.
    let waiting = tokio::spawn({
        let db = db.clone();
        async move { db.write(None, SOON).await.unwrap() }
    });
    let v = w.commit(vec![], 1).await.unwrap().version;
    let next = waiting.await.unwrap();
    assert_eq!((next.snapshot().version(), next.read(&[1]).await.unwrap()[0].clone()), (v, image(2)));
    assert_eq!(db.snapshot().unwrap().version(), 1, "readers see what is durable");
    drop(next);
    db.durable(v).await.unwrap();
    assert_eq!(db.snapshot().unwrap().version(), v);
    assert_eq!(before.read(&[1]).await.unwrap()[0], image(1));
    assert!(matches!(db.write(Some(1), SOON).await, Err(Error::Stale)));
}

#[tokio::test]
async fn what_makes_no_sense_is_an_error() {
    let (_store, db) = fresh(&S3::new(Duration::ZERO), "nonsense", StoreConfig::default()).await;
    commit(&db, [(1, image(1))], 1).await;
    let snap = db.snapshot().unwrap();
    assert!(matches!(snap.read(&[0]).await, Err(Error::Invalid(_))));
    assert!(matches!(snap.read(&[2]).await, Err(Error::Invalid(_))));
    assert!(matches!(db.durable(9).await, Err(Error::Invalid(_))));
    let mut w = db.write(None, SOON).await.unwrap();
    assert!(matches!(w.put(vec![(0, image(1))]).await, Err(Error::Invalid(_))));
    assert!(matches!(w.put(vec![(1, Bytes::from_static(b"short"))]).await, Err(Error::Invalid(_))));
    assert!(matches!(w.put(vec![(MAX_PAGES + 1, image(1))]).await, Err(Error::TooBig)));
    assert!(matches!(w.commit(vec![(3, image(1))], 2).await, Err(Error::Invalid(_))));
    let w = db.write(None, SOON).await.unwrap();
    assert!(matches!(w.commit(vec![], MAX_PAGES + 1).await, Err(Error::TooBig)));
    db.close().await.unwrap();
    assert!(matches!(db.snapshot(), Err(Error::Closed)));
    assert!(matches!(db.write(None, SOON).await, Err(Error::Closed)));
    assert_eq!(snap.read(&[1]).await.unwrap()[0], image(1), "a snapshot outlives the close");
}

/// A transaction of eight times what it may hold in memory.
#[tokio::test]
async fn a_transaction_may_be_larger_than_memory() {
    let s3 = S3::new(Duration::ZERO);
    let cfg = StoreConfig { spill_bytes: 64 * PAGE, ..Default::default() };
    let (store, db) = fresh(&s3, "spill", cfg).await;
    commit(&db, (1..=9).map(|p| (p, image(p as u8))), 9).await;
    let mut w = db.write(None, SOON).await.unwrap();
    for p in 1..=4000u32 {
        w.put(vec![(p, image(p as u8 ^ 7))]).await.unwrap();
    }
    w.put(vec![(5, image(200))]).await.unwrap();
    assert_eq!(w.read(&[3999, 5, 6]).await.unwrap(), [image(3999u32 as u8 ^ 7), image(200), image(6 ^ 7)]);
    drop(w);
    assert_eq!(db.snapshot().unwrap().read(&[5]).await.unwrap()[0], image(5), "rolled back");

    let mut w = db.write(None, SOON).await.unwrap();
    for p in 1..=4000u32 {
        w.put(vec![(p, image(p as u8 ^ 7))]).await.unwrap();
    }
    let done = w.commit(vec![(5, image(200))], 4000).await.unwrap();
    assert!(done.bytes < 10_000, "the log names the layers only");
    db.durable(done.version).await.unwrap();
    // A crash right after: all of it is there.
    drop(db);
    let db = store.open("sqlite/a").await.unwrap();
    let snap = db.snapshot().unwrap();
    assert_eq!(snap.read(&[5, 4000, 6]).await.unwrap(), [image(200), image(4000u32 as u8 ^ 7), image(6 ^ 7)]);
}

/// Another node opens it and reads the pages, one after the other: how long that took.
async fn wake(s3: &Arc<S3>, pages: &[u32]) -> (Db, Duration) {
    s3.take();
    let store = node(s3, "wake", StoreConfig::default()).await;
    let start = tokio::time::Instant::now();
    let db = store.open("sqlite/a").await.unwrap();
    let snap = db.snapshot().unwrap();
    for p in pages {
        assert_eq!(snap.read(&[*p]).await.unwrap()[0], image(*p as u8), "page {p}");
    }
    (db, start.elapsed())
}

/// Reading the manifest is a round trip. A small database has all its pages by then; for a larger
/// one what was read first in the last session that wrote comes with the next, and any other page of
/// it is one more.
#[tokio::test(start_paused = true)]
async fn a_wake_up_reads_what_it_needs() {
    let s3 = S3::new(TRIP);
    let (_store, db) = fresh(&s3, "wake", StoreConfig::default()).await;
    commit(&db, [(1, image(1)), (2, image(2))], 2).await;
    db.close().await.unwrap();
    let (db, took) = wake(&s3, &[1, 2]).await;
    assert!(took < TRIP * 5 / 2, "{took:?}");
    assert_eq!(s3.take()[0], 1, "the manifest alone");
    commit(&db, (1..=5000).map(|p| (p, image(p as u8))), 5000).await;
    db.settled().await;
    db.close().await.unwrap();

    let (db, took) = wake(&s3, &[1, 4321]).await;
    assert!(took < TRIP * 7 / 2, "{took:?}");
    let [gets, got, ..] = s3.take();
    assert!(gets <= 4 && got < 1 << 20, "{gets} requests for {got} bytes");
    db.snapshot().unwrap().read(&[77]).await.unwrap();
    s3.take();
    db.close().await.unwrap();
    assert_eq!(s3.take()[2], 0, "a session that only read writes nothing");

    let (db, took) = wake(&s3, &[1, 4321, 77]).await;
    assert!(took < TRIP * 9 / 2, "{took:?}");
    db.close().await.unwrap();
}

/// What most databases do most of the time.
#[tokio::test(start_paused = true)]
async fn a_wake_writes_once_for_a_commit_and_never_for_reads() {
    let s3 = S3::new(TRIP);
    let (store, db) = fresh(&s3, "rest", StoreConfig::default()).await;
    db.close().await.unwrap();
    for i in 1..=5u32 {
        s3.take();
        let db = store.open("sqlite/a").await.unwrap();
        commit(&db, [(i, image(i as u8))], i).await;
        db.close().await.unwrap();
        let [gets, _, puts, _] = s3.take();
        assert_eq!((gets, puts), (1, 1), "wake {i}");
    }
    let db = store.open("sqlite/a").await.unwrap();
    assert_eq!(db.snapshot().unwrap().read(&[3]).await.unwrap()[0], image(3));
    db.close().await.unwrap();
    let [gets, _, puts, _] = s3.take();
    assert_eq!((gets, puts), (1, 0));
}

/// A scan doesn't pay a round trip for each block.
#[tokio::test(start_paused = true)]
async fn a_scan_is_read_ahead() {
    let s3 = S3::new(TRIP);
    let (_store, db) = fresh(&s3, "scan", StoreConfig::default()).await;
    commit(&db, (1..=6000).map(|p| (p, image(p as u8))), 6000).await;
    db.close().await.unwrap();
    let store = node(&s3, "scan", StoreConfig::default()).await;
    let db = store.open("sqlite/a").await.unwrap();
    let snap = db.snapshot().unwrap();
    s3.take();
    let start = tokio::time::Instant::now();
    for p in 1..=6000 {
        assert_eq!(snap.read(&[p]).await.unwrap()[0], image(p as u8), "page {p}");
    }
    let (took, [gets, ..]) = (start.elapsed(), s3.take());
    assert!(took < TRIP * 15, "{took:?} for 375 blocks");
    assert!(gets < 25, "{gets} requests");
}

/// An inner page of a table's b-tree.
fn inner(children: &[u32]) -> Bytes {
    let mut b = vec![0; PAGE];
    b[0] = 5;
    let (last, cells) = children.split_last().unwrap();
    b[3..5].copy_from_slice(&(cells.len() as u16).to_be_bytes());
    b[8..12].copy_from_slice(&last.to_be_bytes());
    for (i, child) in cells.iter().enumerate() {
        let at = PAGE - 5 * (i + 1);
        b[at..at + 4].copy_from_slice(&child.to_be_bytes());
        b[12 + 2 * i..14 + 2 * i].copy_from_slice(&(at as u16).to_be_bytes());
    }
    b.into()
}

/// A table's leaves lie between an index's, and sqlite-worker asks for some pages at a time, the next
/// one and guesses, and keeps what it got: the scan still has several requests on their way, and a
/// read of one row fetches one leaf.
#[tokio::test(start_paused = true)]
async fn a_scan_through_a_tree_is_read_ahead_and_a_point_read_is_not() {
    let s3 = S3::new(TRIP);
    let (_store, db) = fresh(&s3, "tree", StoreConfig::default()).await;
    const COUNT: u32 = 4000;
    // Pages 3 to 8 lead to the table's leaves: two pages of three from 9 on.
    let leaves: Vec<u32> = (9..=COUNT).filter(|p| p % 3 > 0).collect();
    let parts: Vec<&[u32]> = leaves.chunks(leaves.len().div_ceil(6)).collect();
    let mut pages: Vec<(u32, Bytes)> = (3..).zip(&parts).map(|(p, of)| (p, inner(of))).collect();
    pages.extend([(1, image(1)), (2, inner(&[3, 4, 5, 6, 7, 8]))]);
    pages.extend((9..=COUNT).map(|p| (p, image(p as u8))));
    commit(&db, pages, COUNT).await;
    db.settled().await;
    db.close().await.unwrap();

    let store = node(&s3, "tree", StoreConfig::default()).await;
    let db = store.open("sqlite/a").await.unwrap();
    let snap = db.snapshot().unwrap();
    for p in [1, 2, 5] {
        snap.read(&[p]).await.unwrap();
    }
    s3.take();
    snap.read(&[leaves[1500]]).await.unwrap();
    tokio::time::sleep(TRIP * 3).await;
    assert_eq!(s3.take()[0], 1, "one leaf, one request");

    let start = tokio::time::Instant::now();
    let (mut has, mut expected, mut window) = (std::collections::HashSet::new(), 0, 1);
    let order = (3..).zip(&parts).flat_map(|(p, of)| [p].into_iter().chain(of.iter().copied()));
    for p in [2].into_iter().chain(order) {
        if has.contains(&p) {
            continue;
        }
        window = if p == expected { (window * 2).min(64) } else { (window / 2).max(1) };
        let want: Vec<u32> = (p..=COUNT).take(window).take_while(|p| !has.contains(p)).collect();
        expected = p + want.len() as u32;
        let got = snap.read(&want).await.unwrap();
        assert!(p < 9 || got[0] == image(p as u8), "page {p}");
        has.extend(want);
    }
    let (took, [gets, ..]) = (start.elapsed(), s3.take());
    assert!(took < TRIP * 12, "{took:?}");
    assert!(gets < 25, "{gets} requests");
}

/// Two thousand small commits: the objects stay few and the storage near the database's size.
#[tokio::test]
async fn merging_keeps_the_layers_few() {
    let s3 = S3::new(Duration::ZERO);
    let cfg = StoreConfig { flush_commits: 20, disk: None, ..Default::default() };
    let (store, db) = fresh(&s3, "merge", cfg.clone()).await;
    commit(&db, (1..=3000).map(|p| (p, image(p as u8))), 3000).await;
    db.close().await.unwrap();
    let db = store.open("sqlite/a").await.unwrap();
    for i in 0..2000u32 {
        let p = i.wrapping_mul(2_654_435_761) % 3000 + 1;
        let w = db.write(None, SOON).await.unwrap();
        w.commit(vec![(p, image(i as u8))], 3000).await.unwrap();
    }
    db.close().await.unwrap();
    s3.take();
    let store = node(&s3, "merge", cfg).await;
    let db = store.open("sqlite/a").await.unwrap();
    let snap = db.snapshot().unwrap();
    let all: Vec<u32> = (1..=3000).collect();
    let images = snap.read(&all).await.unwrap();
    for i in 1990..2000u32 {
        let p = i.wrapping_mul(2_654_435_761) % 3000 + 1;
        assert_eq!(images[p as usize - 1], image(i as u8));
    }
    let [gets, ..] = s3.take();
    assert!(gets <= 40, "{gets} requests for all of it");
}

/// Every commit stamps the same pages: a reader that sees two stamps has mixed two versions.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn readers_see_one_version_while_the_writer_goes_on() {
    let cfg = StoreConfig { memory_bytes: 1 << 20, flush_commits: 30, ..Default::default() };
    let (_store, db) = fresh(&S3::new(Duration::ZERO), "race", cfg).await;
    const COUNT: u32 = 400;
    let stamped = |v: u64| {
        let mut b = image(v as u8).to_vec();
        b[8..16].copy_from_slice(&v.to_be_bytes());
        Bytes::from(b)
    };
    commit(&db, (1..=COUNT).map(|p| (p, stamped(1))), COUNT).await;
    let readers: Vec<_> = (0..4u32)
        .map(|r| {
            let db = db.clone();
            tokio::spawn(async move {
                let (mut last, mut i) = (0, r);
                while last < 600 {
                    // All of it may be in memory: the log's tasks need a turn too.
                    tokio::task::yield_now().await;
                    let snap = db.snapshot().unwrap();
                    assert!(snap.version() >= last);
                    last = snap.version();
                    for _ in 0..4 {
                        i = i.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        // One of the stamped, and one that is only read, so that the cache is full.
                        let p = (i >> 8) % 20 + 1;
                        let got = snap.read(&[p, (i >> 16) % COUNT + 1]).await.unwrap();
                        assert_eq!(got[0], stamped(last), "page {p} of version {last}");
                    }
                }
            })
        })
        .collect();
    for v in 2..=600 {
        let w = db.write(None, SOON).await.unwrap();
        let done = w.commit((1..=20).map(|p| (p, stamped(v))).collect(), COUNT).await.unwrap();
        assert_eq!(done.version, v);
        db.durable(v).await.unwrap();
    }
    for r in readers {
        r.await.unwrap();
    }
    db.close().await.unwrap();
}

/// Object storage that fails now and then costs an error or a delay, never a page.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failing_requests_lose_nothing() {
    let s3 = S3::new(Duration::ZERO);
    let cfg = StoreConfig { memory_bytes: 1 << 18, flush_commits: 5, spill_bytes: 40 * PAGE, ..Default::default() };
    let (store, mut db) = fresh(&s3, "failing", cfg).await;
    commit(&db, (1..=600).map(|p| (p, image(p as u8))), 600).await;
    let mut now: Vec<Bytes> = (1..=600).map(|p| image(p as u8)).collect();
    s3.failing.store(200, Relaxed);
    let (mut failed, mut lost) = (0, 0);
    for i in 0..400u32 {
        let n = if i % 20 == 0 { 60 } else { 2 };
        let pages: Vec<_> = (0..n).map(|k| ((i * 131 + k * 7) % 600 + 1, image((i + k) as u8))).collect();
        // A transaction either is there as a whole or was refused.
        let done = async {
            let mut w = db.write(None, SOON).await?;
            w.put(pages.clone()).await?;
            db.durable(w.commit(vec![], 600).await?.version).await
        };
        match done.await {
            Ok(()) => pages.into_iter().for_each(|(p, image)| now[p as usize - 1] = image),
            Err(Error::Storage(_)) => failed += 1,
            Err(e) => panic!("{e}"),
        }
        let p = i * 37 % 600 + 1;
        match db.snapshot().unwrap().read(&[p]).await {
            Ok(got) => assert_eq!(got[0], now[p as usize - 1]),
            Err(Error::Storage(_)) => failed += 1,
            Err(e) => panic!("{e}"),
        }
        if i % 50 == 49 {
            // A close that fails is a crash: the log has it all.
            lost += u32::from(db.close().await.is_err());
            drop(db);
            db = store.open("sqlite/a").await.unwrap();
        }
    }
    s3.failing.store(0, Relaxed);
    let all: Vec<u32> = (1..=600).collect();
    assert!(db.snapshot().unwrap().read(&all).await.unwrap() == now);
    db.close().await.unwrap();
    assert!(failed > 10, "{failed} refused, {lost} closes failed");
}

/// The manifest can't be written for minutes, while the log can. The open database ends with the first state that isn't stored
/// (`tests/back.rs` has why). Nobody is told that a commit failed that may be stored, and nothing is asked of storage but by whoever opens it.
#[tokio::test(start_paused = true)]
async fn a_state_that_isnt_stored_ends_the_open_database_and_costs_no_commit() {
    let s3 = S3::new(TRIP);
    let cfg = StoreConfig { flush_commits: 5, spill_bytes: 40 * PAGE, ..Default::default() };
    let (store, mut db) = fresh(&s3, "away", cfg).await;
    // (Its first commits go into the manifest, then it writes to the log.)
    for v in 1..=4 {
        commit(&db, [(1, image(v)), (2, image(100))], 2).await;
    }
    *s3.away.lock() = Some("manifest.json");
    let began = tokio::time::Instant::now();
    commit(&db, [(1, image(5))], 2).await;
    // The flush is at its state now.
    tokio::time::sleep(4 * TRIP).await;
    let mut w = db.write(None, SOON).await.unwrap();
    w.put(vec![(1, image(6))]).await.unwrap();
    let sixth = w.commit(vec![], 2).await.unwrap().version;
    let waits = tokio::spawn({
        let db = db.clone();
        async move { db.durable(sixth).await }
    });
    assert_eq!(db.snapshot().unwrap().read(&[1]).await.unwrap()[0], image(5), "it's read meanwhile");
    tokio::time::timeout(DAY, db.lost()).await.expect("it goes on with a stack that may not be the stored one");
    println!("given up {:.1?} after the last commit, {} requests refused", began.elapsed(), s3.refused.swap(0, Relaxed));
    assert!(matches!(db.snapshot(), Err(Error::Storage(_))));
    assert!(matches!(db.write(None, SOON).await, Err(Error::Storage(_))));
    assert!(!waits.is_finished(), "the log says what became of a commit, not the state");
    drop(db);
    for _ in 0..10 {
        assert!(matches!(store.open("sqlite/a").await, Err(Error::Storage(_))));
    }
    let heard = waits.await.unwrap();
    assert!(matches!(heard, Ok(()) | Err(Error::Unknown)), "{heard:?}");
    let asked = s3.refused.swap(0, Relaxed);
    println!("{asked} requests for 10 opens, and the sixth commit heard {heard:?}");
    tokio::time::sleep(Duration::from_secs(600)).await;
    assert!(asked <= 20 && s3.refused.load(Relaxed) == 0, "{asked}, then {}", s3.refused.load(Relaxed));

    *s3.away.lock() = None;
    db = store.open("sqlite/a").await.unwrap();
    let read = db.snapshot().unwrap().read(&[1, 2]).await.unwrap();
    assert!(read[0] == image(6) || read[0] == image(5) && heard.is_err(), "an acknowledged commit is gone");
    assert_eq!(read[1], image(100));

    // One that brings its own layers names them first. It isn't in the log yet, so that it failed is the truth.
    for v in 11..=13 {
        commit(&db, [(1, image(v))], 2).await;
    }
    *s3.away.lock() = Some("manifest.json");
    let mut w = db.write(None, SOON).await.unwrap();
    w.put((1..=100).map(|p| (p, image(200))).collect()).await.unwrap();
    assert!(matches!(w.commit(vec![], 100).await, Err(Error::Storage(_))));
    db.lost().await;
    drop(db);
    *s3.away.lock() = None;
    db = store.open("sqlite/a").await.unwrap();
    let now = db.snapshot().unwrap();
    assert_eq!((now.pages(), now.read(&[1, 2]).await.unwrap()), (2, vec![image(13), image(100)]));
}

/// A large commit names its layers in the manifest before it's in the log. If its client goes away then, at whatever moment, or its
/// node dies, the database rests afterwards as if nobody had come: its state names them no longer, and a close or a wake-up has nothing to write.
/// (Only the last state in its history does, for as long as that goes back: nobody knows there that the commit never came.)
#[tokio::test(start_paused = true)]
async fn a_large_commit_that_never_came_leaves_nothing() {
    let s3 = S3::new(TRIP);
    let cfg = StoreConfig { spill_bytes: 40 * PAGE, ..Default::default() };
    let (mut store, mut db) = fresh(&s3, "gone", cfg.clone()).await;
    commit(&db, (1..=30).map(|p| (p, image(p as u8))), 30).await;
    db.close().await.unwrap();
    db = store.open("sqlite/a").await.unwrap();
    let objects = Objects::over(s3.clone(), "gone");
    *s3.answers.lock() = TRIP;
    let mut halfway = 0;
    for died in [false, true] {
        for step in 0..40 {
            let mut w = db.write(None, SOON).await.unwrap();
            w.put((1..=100).map(|p| (p, image(200))).collect()).await.unwrap();
            // (It has two or three layers by now.)
            let done = tokio::time::timeout(TRIP / 4 * step, w.commit(vec![], 100)).await.is_ok();
            assert!(!done || step > 4, "it takes some requests");
            if done {
                break;
            }
            let layers = async || objects.list("dblog/t/sqlite/a/o/").await.unwrap().into_iter().map(|o| o.0).collect::<Vec<_>>();
            let text = async || String::from_utf8(objects.get("dblog/t/sqlite/a/manifest.json").await.unwrap().unwrap().to_vec()).unwrap();
            if died {
                drop(db);
                let (named, there) = (text().await, layers().await);
                halfway += u32::from(there.iter().any(|k| named.contains(k.as_str())));
                store = node(&s3, "gone", cfg.clone()).await;
                db = store.open("sqlite/a").await.unwrap();
            } else {
                // (The node goes on; the first write may still have to be known of.)
                halfway += u32::from({
                    let named = text().await;
                    layers().await.iter().any(|k| named.contains(k.as_str()))
                });
                db.settled().await;
                s3.take();
            }
            assert_eq!(db.snapshot().unwrap().pages(), 30);
            db.close().await.unwrap();
            assert!(died || s3.take()[2] == 0, "step {step}: it didn't rest");
            let mut named: serde_json::Value = serde_json::from_str(&text().await).unwrap();
            assert!(named.as_object_mut().unwrap().remove("bases").is_some(), "it has a history");
            let named = named.to_string();
            assert!(layers().await.iter().all(|k| !named.contains(k.as_str())), "died: {died}, step {step}: layers that nobody needs are named");
            // (What wakes up next writes nothing.)
            db = store.open("sqlite/a").await.unwrap();
            db.snapshot().unwrap().read(&[1]).await.unwrap();
            db.close().await.unwrap();
            let before = text().await;
            db = store.open("sqlite/a").await.unwrap();
            db.snapshot().unwrap().read(&[1]).await.unwrap();
            db.close().await.unwrap();
            assert!(text().await == before, "died: {died}, step {step}: a wake-up wrote something");
            db = store.open("sqlite/a").await.unwrap();
        }
        assert!(std::mem::take(&mut halfway) > 0, "died: {died}: nobody went away while they were named");
        // The last one was through.
        db.close().await.unwrap();
        db = store.open("sqlite/a").await.unwrap();
        assert_eq!(db.snapshot().unwrap().pages(), 100);
        let v = db.write(None, SOON).await.unwrap().commit(vec![(1, image(1))], 30).await.unwrap().version;
        db.durable(v).await.unwrap();
        db.settled().await;
        db.close().await.unwrap();
        db = store.open("sqlite/a").await.unwrap();
    }
}

/// A layer over 8 MB is uploaded in parts. However such an upload fails, no page is lost, no manifest names
/// the layer, it isn't tried again with each commit, and a later merge succeeds under another key.
#[tokio::test(start_paused = true)]
async fn uploads_in_parts_that_fail_lose_nothing() {
    const COUNT: u32 = 3000;
    // Pages that don't compress: 12 MB.
    let noise = |round: u64, p: u32| {
        let mut b = vec![0; PAGE];
        StdRng::seed_from_u64(round << 32 | u64::from(p)).fill(&mut b[..]);
        b[0] = 13;
        Bytes::from(b)
    };
    let s3 = S3::new(Duration::ZERO);
    let cfg = StoreConfig { spill_bytes: 1 << 20, ..Default::default() };
    let (mut store, mut db) = fresh(&s3, "parts", cfg.clone()).await;
    for (round, how) in [Parts::PartFails, Parts::CompleteFails, Parts::Ended].into_iter().enumerate() {
        let round = round as u64;
        *s3.parts.lock() = how;
        let (begun, completed) = (s3.begun.lock().len(), s3.completed.load(Relaxed));
        // Its own layers are smaller; the merge after it makes the large one.
        commit(&db, (1..=COUNT).map(|p| (p, noise(round, p))), COUNT).await;
        db.settled().await;
        assert!(s3.begun.lock().len() > begun, "{how:?}: nothing was uploaded in parts");
        for i in 0..50 {
            commit(&db, [(1, noise(round, 1)), (2, noise(100 + i, 2))], COUNT).await;
            db.settled().await;
        }
        assert!(s3.begun.lock().len() - begun <= 3, "{how:?}: {} uploads for 50 commits", s3.begun.lock().len() - begun);
        assert_eq!(s3.completed.load(Relaxed), completed);
        // All of it is there, for this node and for one that has only what is stored.
        let all: Vec<u32> = (1..=COUNT).collect();
        let right = async |db: &Db| {
            let images = db.snapshot().unwrap().read(&all).await.unwrap();
            assert!(all.iter().zip(images).all(|(p, i)| i == if *p == 2 { noise(149, 2) } else { noise(round, *p) }), "{how:?}");
        };
        right(&db).await;
        db.close().await.unwrap();
        store = node(&s3, "parts", cfg.clone()).await;
        db = store.open("sqlite/a").await.unwrap();
        right(&db).await;
        *s3.parts.lock() = Parts::Stored;
        commit(&db, [(2, noise(149, 2))], COUNT).await;
        db.settled().await;
        assert!(s3.completed.load(Relaxed) > completed, "{how:?}: a later merge succeeds");
        right(&db).await;
    }
    let mut keys = s3.begun.lock().clone();
    let n = keys.len();
    keys.sort();
    keys.dedup();
    assert_eq!(keys.len(), n, "a key was used twice");
    drop(store);
}

/// Nothing that a compressor makes small: what's small is kept in the manifest, and is no object of its own.
fn noise() -> Bytes {
    let mut b: Vec<u8> = (0..PAGE).map(|_| rand::random()).collect();
    b[0] = 13;
    b.into()
}

/// A layer that storage doesn't take for a long while: writers go on up to a point, then wait, and hear that it's busy. Whoever reads
/// notices nothing, and once the layer is stored all goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn writers_wait_for_a_layer_that_takes_very_long() {
    const FLUSH: usize = 32 << 10;
    let s3 = S3::new(Duration::ZERO);
    let (_store, db) = fresh(&s3, "long", StoreConfig { flush_bytes: FLUSH, ..Default::default() }).await;
    s3.stuck.lock().push(("sqlite/a/o/", u64::MAX));
    let mut count = 0;
    let most = 40 * FLUSH / PAGE;
    while count < most as u32 {
        match db.write(None, Duration::from_millis(200)).await {
            Ok(w) => drop(w),
            Err(Error::Busy) => break,
            Err(e) => panic!("{e}"),
        }
        commit(&db, [(count + 1, noise()), (count + 2, noise())], count + 2).await;
        count += 2;
    }
    let times = count as usize * PAGE / FLUSH;
    // (Sixteen at most, and a commit. Already from four on if the flush that hangs took that much by itself.)
    assert!((4..=17).contains(&times), "{times} times what a layer takes is in memory");
    let all: Vec<u32> = (1..=count).collect();
    assert_eq!(db.snapshot().unwrap().read(&all).await.unwrap().len(), all.len());
    // One who waits when it's stored goes on then.
    let waits = tokio::spawn({
        let db = db.clone();
        async move { db.write(None, SOON).await.map(drop) }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!waits.is_finished());
    s3.stuck.lock().clear();
    waits.await.unwrap().unwrap();
    commit(&db, [(1, image(200))], count).await;
    db.settled().await;
    assert_eq!(db.snapshot().unwrap().read(&[1]).await.unwrap()[0], image(200));
    db.close().await.unwrap();
}

/// Storage that refuses layers isn't asked again and again by writers that wait for one. And a close waits for no pause.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_layer_that_is_refused_is_tried_again_after_a_while() {
    const FLUSH: usize = 32 << 10;
    let s3 = S3::new(Duration::ZERO);
    let (_store, db) = fresh(&s3, "refused", StoreConfig { flush_bytes: FLUSH, ..Default::default() }).await;
    *s3.away.lock() = Some("sqlite/a/o/");
    let mut count = 0;
    while let Ok(w) = db.write(None, Duration::from_millis(50)).await {
        drop(w);
        commit(&db, [(count + 1, noise()), (count + 2, noise())], count + 2).await;
        count += 2;
        assert!(count < 400, "writers wait at some point");
    }
    let before = s3.refused.load(std::sync::atomic::Ordering::Relaxed);
    let waits = (0..8).map(|_| {
        let db = db.clone();
        tokio::spawn(async move { db.write(None, Duration::from_secs(2)).await.map(drop) })
    });
    for w in waits.collect::<Vec<_>>() {
        assert!(matches!(w.await.unwrap(), Err(Error::Busy)));
    }
    let asked = s3.refused.load(std::sync::atomic::Ordering::Relaxed) - before;
    assert!(asked <= 30, "asked {asked} times in two seconds");
    *s3.away.lock() = None;
    commit(&db, [(1, image(200))], count).await;
    db.settled().await;
    db.close().await.unwrap();
}
