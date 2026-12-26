//! What callers rely on, one by one. Time is virtual where object storage has a latency, so a
//! number of round trips is exact.

mod common;

use bytes::Bytes;
use common::{S3, node};
use sqlite_store::{Db, Error, MAX_PAGES, PAGE, Store, StoreConfig};
use std::sync::Arc;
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

/// Another node opens it: how long that took, from when.
async fn wake(s3: &Arc<S3>) -> (Arc<Store>, Db, Duration, tokio::time::Instant) {
    s3.take();
    let store = node(s3, "wake", StoreConfig::default()).await;
    let start = tokio::time::Instant::now();
    let db = store.open("sqlite/a").await.unwrap();
    (store, db, start.elapsed(), start)
}

/// Waking a small database takes its manifest and nothing else, and a larger one three round trips
/// to any page, two for what was read first the last time.
#[tokio::test(start_paused = true)]
async fn a_wake_up_reads_what_it_needs() {
    let s3 = S3::new(TRIP);
    let (store, db) = fresh(&s3, "wake", StoreConfig::default()).await;
    commit(&db, [(1, image(1)), (2, image(2))], 2).await;
    db.close().await.unwrap();
    let (_node, db, open, start) = wake(&s3).await;
    db.snapshot().unwrap().read(&[1, 2]).await.unwrap();
    assert!(start.elapsed() - open < TRIP / 2, "both pages came with the manifest");
    commit(&db, (1..=5000).map(|p| (p, image(p as u8))), 5000).await;
    db.close().await.unwrap();
    drop(db);

    let (_node, db, open, start) = wake(&s3).await;
    let snap = db.snapshot().unwrap();
    snap.read(&[1]).await.unwrap();
    snap.read(&[4321]).await.unwrap();
    let took = start.elapsed() - open;
    assert!(took >= TRIP && took < TRIP * 3, "an index with page 1, and a block: {took:?}");
    let [gets, got, ..] = s3.take();
    assert!(gets <= 8 && got < 1 << 20, "{gets} requests for {got} bytes");
    // Closing writes down what was read first.
    snap.read(&[77]).await.unwrap();
    db.close().await.unwrap();
    drop(store);

    let (_node, db, open, start) = wake(&s3).await;
    let snap = db.snapshot().unwrap();
    for p in [1, 4321, 77] {
        assert_eq!(snap.read(&[p]).await.unwrap()[0], image(p as u8));
    }
    let took = start.elapsed() - open;
    assert!(took < TRIP * 2, "all of it with the indexes: {took:?}");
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
    assert!(took < TRIP * 45, "{took:?} for 375 blocks");
    assert!(gets < 60, "{gets} requests");
}

/// Four thousand small commits: the objects stay few and the storage near the database's size.
#[tokio::test]
async fn merging_keeps_the_layers_few() {
    let s3 = S3::new(Duration::ZERO);
    let cfg = StoreConfig { flush_commits: 20, disk: None, ..Default::default() };
    let (store, db) = fresh(&s3, "merge", cfg.clone()).await;
    commit(&db, (1..=3000).map(|p| (p, image(p as u8))), 3000).await;
    db.close().await.unwrap();
    let db = store.open("sqlite/a").await.unwrap();
    for i in 0..4000u32 {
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
    for i in 3990..4000u32 {
        let p = i.wrapping_mul(2_654_435_761) % 3000 + 1;
        assert_eq!(images[p as usize - 1], image(i as u8));
    }
    let [gets, ..] = s3.take();
    assert!(gets <= 40, "{gets} requests for all of it");
}
