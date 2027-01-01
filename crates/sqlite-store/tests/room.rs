//! What commits take in memory until they are in layers, of all the node's databases together (`src/room.rs`).

mod common;

use bytes::Bytes;
use common::{S3, node};
use sqlite_store::{Db, Error, PAGE, Store, StoreConfig, Who};
use std::sync::Arc;
use std::time::{Duration, Instant};

const DAY: Duration = Duration::from_secs(86_400);
const SOON: Duration = Duration::from_secs(20);
/// What the node may hold.
const NODE: usize = 4 << 20;

fn noise() -> Bytes {
    let mut b: Vec<u8> = (0..PAGE).map(|_| rand::random()).collect();
    b[0] = 13;
    b.into()
}

async fn open(store: &Arc<Store>, n: usize, owner: &str) -> Db {
    let id = format!("sqlite/{n}");
    store.create(&id, DAY).await.unwrap();
    let db = store.open(&id).await.unwrap();
    db.counts_for(Who::new(owner, &id));
    db
}

/// So many new pages in one commit.
async fn commit(db: &Db, pages: u32, wait: Duration) -> Result<(), Error> {
    let w = db.write(None, wait).await?;
    let count = w.snapshot().pages();
    let v = w.commit((count + 1..=count + pages).map(|p| (p, noise())).collect(), count + pages).await?.version;
    db.durable(v).await
}

/// None of them has enough for a layer by itself. Whoever needs room when they fill the node gets it, as those that hold most are written
/// out then.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_that_hold_a_little_make_room_for_each_other() {
    let s3 = S3::new(Duration::ZERO);
    let store = node(&s3, "many", StoreConfig { flush_bytes: 1 << 20, unflushed_bytes: NODE, ..Default::default() }).await;
    let mut dbs = Vec::new();
    for n in 0..12 {
        dbs.push(open(&store, n, &format!("owner {n}")).await);
    }
    let began = Instant::now();
    for round in 0..3 {
        for (n, db) in dbs.iter().enumerate() {
            commit(db, 50, SOON).await.unwrap_or_else(|e| panic!("round {round}, {n}: {e}"));
            let (held, most) = store.unflushed();
            assert!(held <= most, "{held} of {most}");
        }
    }
    assert!(began.elapsed() < Duration::from_secs(15), "{:?}", began.elapsed());
    for db in &dbs {
        assert_eq!(db.snapshot().unwrap().read(&(1..=150).collect::<Vec<_>>()).await.unwrap().len(), 150);
        db.close().await.unwrap();
    }
    assert_eq!(store.unflushed().0, 0, "all is given back");
}

/// Before anybody has to wait: from half of what the node may hold on, those that hold most are written out after a commit. Also when the
/// last ones come right after each other, and none after them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_that_is_half_full_writes_out_by_itself() {
    let s3 = S3::new(Duration::ZERO);
    let store = node(&s3, "half", StoreConfig { flush_bytes: 1 << 20, unflushed_bytes: NODE, ..Default::default() }).await;
    // (So little each that nobody waits for it.)
    let count = (NODE / 40 / PAGE) as u32;
    let pages: Vec<(u32, Bytes)> = (1..=count).map(|p| (p, noise())).collect();
    let mut dbs = Vec::new();
    for n in 0..26 {
        dbs.push(open(&store, n, &format!("owner {n}")).await);
    }
    for db in &dbs {
        let w = db.write(None, Duration::ZERO).await.expect("there's room");
        let v = w.commit(pages.clone().into_iter().collect(), count).await.expect("there's room").version;
        db.durable(v).await.unwrap();
    }
    let began = Instant::now();
    while store.unflushed().0 > NODE / 2 {
        assert!(began.elapsed() < SOON, "{} of {NODE} after {:?}", store.unflushed().0, began.elapsed());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// All of them are at a flush that hangs, and get more meanwhile, each too little for a layer. Nobody commits after that: once storage
/// takes the layers the rest is written out too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_came_during_a_flush_is_written_out_after_it() {
    let s3 = S3::new(Duration::ZERO);
    let store = node(&s3, "during", StoreConfig { flush_bytes: 1 << 20, flush_commits: 4, unflushed_bytes: NODE, ..Default::default() }).await;
    let mut dbs = Vec::new();
    for n in 0..24 {
        dbs.push(open(&store, n, &format!("owner {n}")).await);
    }
    s3.stuck.lock().push(("/o/", u64::MAX));
    for db in &dbs {
        // (Together more than what a manifest takes in: an object of its own.)
        for pages in [6, 1, 1, 1] {
            commit(db, pages, SOON).await.unwrap();
        }
    }
    let began = Instant::now();
    let flushing = || s3.waited.lock().iter().collect::<std::collections::HashSet<_>>().len();
    while flushing() < dbs.len() {
        assert!(began.elapsed() < SOON, "{} are at a flush", flushing());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    for db in &dbs {
        commit(db, 22, Duration::ZERO).await.expect("there's room");
    }
    // (Whoever looks finds only such as are at it.)
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(store.unflushed().0 > dbs.len() * 31 * PAGE, "{:?}", store.unflushed());
    s3.stuck.lock().clear();
    let began = Instant::now();
    while store.unflushed().0 > NODE / 2 {
        assert!(began.elapsed() < SOON, "{} of {NODE} after {:?}", store.unflushed().0, began.elapsed());
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Storage takes no layer. One owner's databases fill what they may have, and hear that it's busy; others still write a little, and an
/// open is refused nothing. (Not of so much that it writes layers itself.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_owner_leaves_room_for_others_and_an_open_is_never_refused() {
    let s3 = S3::new(Duration::ZERO);
    let cfg = StoreConfig { flush_bytes: 512 << 10, unflushed_bytes: NODE, ..Default::default() };
    let store = node(&s3, "fair", cfg.clone()).await;
    let (a, b, small) = (open(&store, 1, "much").await, open(&store, 2, "much").await, open(&store, 3, "little").await);
    s3.stuck.lock().push(("/o/", u64::MAX));
    let wait = Duration::from_millis(150);
    let mut held = Vec::new();
    for db in [&a, &b] {
        let before = store.unflushed().0;
        let end = loop {
            // (So large that the last one may begin, and there isn't room for all of it.)
            if let Err(e) = commit(db, 120, wait).await {
                break e;
            }
        };
        assert!(matches!(end, Error::Busy), "{end}");
        held.push(store.unflushed().0 - before);
    }
    let all = store.unflushed().0;
    assert!(all <= NODE / 2 && all > NODE / 4, "{held:?} of {NODE}");
    assert!(NODE / 2 - all > 64 << 10, "one could begin: {held:?}");
    for _ in 0..5 {
        commit(&small, 1, wait).await.expect("somebody else's small one");
    }
    // Its room goes along to another owner.
    a.counts_for(Who::new("another", "sqlite/1"));
    assert_eq!(store.unflushed().0, all + 5 * (PAGE + 64));
    // One commit that isn't made leaves nothing.
    drop(b.write(None, wait).await);
    assert_eq!(store.unflushed().0, all + 5 * (PAGE + 64));
    drop(a);
    let again = store.open("sqlite/1").await.expect("an open is not refused");
    assert!(again.snapshot().unwrap().pages() > 0);
    s3.stuck.lock().clear();
    for db in [&again, &b, &small] {
        commit(db, 8, SOON).await.unwrap();
        db.close().await.unwrap();
    }
    // (One that has next to nothing closes without a layer, and keeps it until nobody has the database any more.)
    drop((again, b, small));
    assert_eq!(store.unflushed().0, 0, "all is given back");
}

/// The stored state of a database.
async fn stored(s3: &Arc<S3>, bucket: &str, id: &str) -> serde_json::Value {
    let raw = pg_storage::Objects::over(s3.clone(), bucket).get(&format!("dblog/t/{id}/manifest.json")).await.unwrap().unwrap();
    serde_json::from_slice::<serde_json::Value>(&raw).unwrap()["state"].take()
}

/// What it names besides what it's made of.
async fn names(s3: &Arc<S3>, bucket: &str, id: &str) -> Vec<String> {
    stored(s3, bucket, id).await["refs"].as_array().unwrap().iter().map(|k| k.as_str().unwrap().to_string()).collect()
}

/// A database is opened whose log has small commits, and behind them a large one that brought a layer of its own. In the middle of that
/// others need room, and it holds most. It's let through first: the large one's layer is known only then, and is named all the time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nobody_writes_out_what_is_still_being_opened() {
    const LARGE: u32 = 80;
    let s3 = S3::new(Duration::ZERO);
    let cfg = StoreConfig { flush_bytes: 16 << 10, spill_bytes: LARGE as usize * PAGE, unflushed_bytes: 1 << 20, ..Default::default() };
    let id = "sqlite/0";
    // (The first node gets no further than the log with the small ones, which it would write out behind the large one.)
    s3.stuck.lock().push(("/sqlite/0/o/", 300 << 10));
    {
        let store = node(&s3, "opening", StoreConfig { flush_bytes: 1 << 30, unflushed_bytes: 1 << 40, ..cfg.clone() }).await;
        let db = open(&store, 0, "opened").await;
        for _ in 0..30 {
            commit(&db, 2, SOON).await.unwrap();
        }
        commit(&db, LARGE, SOON).await.unwrap();
        commit(&db, 1, SOON).await.unwrap();
        // (Or that write would begin while the node goes, and be taken for the next one's.)
        let began = Instant::now();
        while s3.waited.lock().is_empty() {
            assert!(began.elapsed() < SOON);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    let layer = names(&s3, "opening", id).await;
    assert_eq!(layer.len(), 1, "the large one's: {layer:?}");

    let store = node(&s3, "opening", cfg.clone()).await;
    // It has so much to lay in memory that it writes a layer on the way. That one hangs, and nothing else.
    *s3.stuck.lock() = vec![("/sqlite/0/o/", u64::MAX)];
    s3.waited.lock().clear();
    let opening = tokio::spawn({
        let store = store.clone();
        async move { store.open(id).await }
    });
    let began = Instant::now();
    while s3.waited.lock().is_empty() {
        assert!(began.elapsed() < SOON);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    *s3.stuck.lock() = vec![(Box::leak(s3.waited.lock()[0].clone().into_boxed_str()), u64::MAX)];
    let mut others = Vec::new();
    // (None of them has enough for a layer. Together they fill more than half of the node with it.)
    for n in 1..=60 {
        let db = open(&store, n, &format!("owner {n}")).await;
        commit(&db, 2, SOON).await.expect("there's room");
        others.push(db);
    }
    // So some are written out.
    let out = async || {
        for n in 1..=60 {
            if stored(&s3, "opening", &format!("sqlite/{n}")).await["covered"] != 0 {
                return true;
            }
        }
        false
    };
    let until = Instant::now() + SOON;
    while !out().await {
        assert_eq!(names(&s3, "opening", id).await, layer, "the large commit's layer is named all the time");
        assert!(Instant::now() < until, "{:?}", store.unflushed());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!opening.is_finished());
    assert_eq!(names(&s3, "opening", id).await, layer, "the large commit's layer is named all the time");
    s3.stuck.lock().clear();
    let db = opening.await.unwrap().unwrap();
    assert!(names(&s3, "opening", id).await.contains(&layer[0]));
    let pages: Vec<u32> = (1..=61 + LARGE).collect();
    let here = db.snapshot().unwrap().read(&pages).await.unwrap();
    // And the same on another node, after this one is gone.
    drop((db, others, store));
    let there = node(&s3, "opening", cfg).await.open(id).await.unwrap();
    assert!(there.snapshot().unwrap().read(&pages).await.unwrap() == here);
    assert!(here.iter().all(|p| p[0] == 13), "every page is there");
}
