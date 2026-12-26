//! Reproductions of a review's second look: each says what should hold, and fails while it doesn't.

mod common;
use common::*;
use kv_store::*;
use std::time::Duration;
use tokio::time::{sleep, timeout};

const MS: Duration = Duration::from_millis(1);

fn begin(db: &Db) -> Tx {
    db.begin(TxOptions::default()).unwrap()
}

/// INSERT fails on a row whose commit is on its way; before it's stored another node takes the
/// database over, and the row is lost. The engine rolls back, and answers 1062.
#[tokio::test]
async fn nobody_is_told_of_a_row_that_was_lost() {
    let (bucket, _store, db) = database(StoreOptions::default()).await;
    let tx = begin(&db);
    insert(&tx, 1, "stays").await.unwrap();
    tx.commit().await.unwrap();
    bucket.hold(Some("dblog/"));
    let one = begin(&db);
    insert(&one, 2, "lost").await.unwrap();
    let stores = tokio::spawn(one.commit());
    sleep(MS * 20).await;
    let two = begin(&db);
    assert_eq!(insert(&two, 2, "again").await.unwrap(), Inserted::Duplicate("lost".into()));
    let (log, there) = node(&bucket.another(), StoreOptions::default()).await;
    log.fence("mysql/a").await.unwrap();
    let new = there.open("mysql/a").await.unwrap();
    bucket.hold(None);
    assert!(matches!(timeout(MS * 5000, stores).await.unwrap().unwrap(), Err(Error::Gone(_))));
    let told = timeout(MS * 5000, two.rollback()).await.unwrap();
    assert_eq!(begin(&new).get(&key(1)).await.unwrap(), Some("stays".into()));
    assert_eq!(begin(&new).get(&key(2)).await.unwrap(), None);
    assert!(matches!(told, Err(Error::Gone(_))), "rollback() returned as if what the transaction saw were stored");
}

/// The same for the error of a deadlock.
#[tokio::test]
async fn a_deadlock_on_a_lost_commit_says_gone() {
    let (bucket, _store, db) = database(StoreOptions::default()).await;
    let tx = begin(&db);
    insert(&tx, 1, "one").await.unwrap();
    tx.commit().await.unwrap();
    bucket.hold(Some("dblog/"));
    let first = begin(&db);
    insert(&first, 2, "lost").await.unwrap();
    let stores = tokio::spawn(first.commit());
    sleep(MS * 20).await;
    let (a, b) = (begin(&db), begin(&db));
    let lock = async |tx: &Tx, n: u32| tx.get_locked(&index(), &key(n), LockMode::Exclusive, OnLocked::Wait).await.map(drop);
    lock(&a, 2).await.unwrap();
    lock(&b, 1).await.unwrap();
    let (log, there) = node(&bucket.another(), StoreOptions::default()).await;
    let both = async { tokio::join!(lock(&a, 1), async { sleep(MS * 20).await; lock(&b, 2).await }) };
    let fence = async {
        sleep(MS * 60).await;
        log.fence("mysql/a").await.unwrap();
        let new = there.open("mysql/a").await.unwrap();
        bucket.hold(None);
        new
    };
    let ((x, y), _new) = timeout(MS * 5000, async { tokio::join!(both, fence) }).await.unwrap();
    assert!(matches!(stores.await.unwrap(), Err(Error::Gone(_))));
    assert!(!matches!((&x, &y), (Err(Error::Deadlock), _) | (_, Err(Error::Deadlock))), "{x:?}, {y:?}");
}

/// One database's open transactions take all the node has for spilling.
#[tokio::test]
async fn one_database_leaves_others_room_to_spill() {
    let dir = tempfile::tempdir().unwrap();
    // As the defaults, in proportion: four transactions' worth for the node.
    let options = StoreOptions { tx_memory: 10 << 10, spill_dir: Some(dir.path().into()), spill_bytes: 100 << 10, spill_bytes_all: 400 << 10, ..Default::default() };
    let (_b, store, db) = database(options).await;
    store.create("mysql/b", DAY).await.unwrap();
    let other = store.open("mysql/b").await.unwrap();
    let noise = |n: u32| (0..500u32).map(|i| (n.wrapping_mul(2_654_435_761).wrapping_add(i.wrapping_mul(40_503).wrapping_mul(n + 7)) >> 13) as u8).collect::<Vec<u8>>();
    let mut open = Vec::new();
    for t in 0..12 {
        let tx = begin(&db);
        for n in 0..1000 {
            if tx.load(key(t * 1000 + n), Some(noise(n).into())).await.is_err() {
                break;
            }
        }
        open.push(tx);
    }
    let tx = begin(&other);
    for n in 0..60 {
        let r = tx.load(key(n), Some(noise(n).into())).await;
        assert!(r.is_ok(), "row {n} of a neighbour's 30 KB: {}", r.unwrap_err());
    }
}
