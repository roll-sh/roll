//! Opening a branch of a moment long after the last state in the history: all of the log between has to be replayed.

mod common;

use bytes::Bytes;
use common::{Bucket, DAY, Faults, all, insert, key, merged, node};
use kv_store::*;
use std::sync::Arc;
use std::time::Duration;
use tenant_log::At;

const MEMTABLE: usize = 64 << 10;
const ROUNDS: u32 = 100;

fn options(dir: &std::path::Path) -> StoreOptions {
    StoreOptions { memtable_bytes: MEMTABLE, table_bytes: 64 << 10, block_bytes: 4 << 10, inline_bytes: 1 << 10, tx_memory: 32 << 10, spill_dir: Some(dir.into()), ..Default::default() }
}

/// What `mysql/a` has been through: rows, changes of them, deletions, and a transaction too large for memory in the middle. And a branch `mysql/b` of
/// it as it was before the last of that, with the rows there were. Large ones come before round `large_until`.
async fn branched(bucket: &Arc<Bucket>, dir: &std::path::Path, large_until: u32) -> Vec<(Bytes, Bytes)> {
    let (log, store) = node(bucket, options(dir)).await;
    store.create("mysql/a", DAY).await.unwrap();
    let db = store.open("mysql/a").await.unwrap();
    let value = |n: u32, round: u32| Bytes::from(format!("{round}-{n}-").repeat(40));
    let begin = || db.begin(TxOptions::default()).unwrap();
    for round in 0..ROUNDS {
        let tx = begin();
        for n in round * 50..(round + 1) * 50 {
            insert(&tx, n, value(n, round)).await.unwrap();
        }
        if round > 0 {
            tx.update(key(round * 50 - 1), value(0, round)).await.unwrap();
            tx.delete(key(round * 50 - 7)).await.unwrap();
        }
        tx.commit().await.unwrap();
        // Too large for memory, and then small ones on the same rows, and all rows of an index gone at once in between.
        let tx = begin();
        match round % 8 {
            3 if round < large_until => {
                for n in 10_000..10_400 {
                    tx.load(key(n), Some(value(n, round))).await.unwrap();
                }
            }
            6 => tx.drop_range(&Span { start: key(10_100), end: key(10_300) }).unwrap(),
            _ => {
                for n in (10_000 + round..10_400).step_by(37) {
                    tx.load(key(n), Some(value(n, 1000 + round))).await.unwrap();
                }
            }
        }
        tx.commit().await.unwrap();
    }
    let then = all(&begin()).await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    let moment = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    tokio::time::sleep(Duration::from_millis(5)).await;
    for n in 0..1000 {
        let tx = begin();
        tx.delete(key(10_000 + n % 400)).await.unwrap();
        insert(&tx, 20_000 + n, value(n, 99)).await.unwrap();
        tx.commit().await.unwrap();
    }
    db.flush().await.unwrap();
    log.branch("mysql/a", "mysql/b", At::Ms(moment), DAY).await.unwrap();
    db.close().await.unwrap();
    then
}

/// It isn't all in memory at once, and what was written on the way is in the manifest when the database is open: the next open writes nothing.
#[tokio::test]
async fn an_open_writes_out_what_it_replays_as_it_goes() {
    let dir = tempfile::tempdir().unwrap();
    let bucket = Bucket::new(1, Faults::default());
    let then = branched(&bucket, dir.path(), ROUNDS).await;
    let first = bucket.another();
    let (_, store) = node(&first, options(dir.path())).await;
    let db = store.open("mysql/b").await.unwrap();
    // (At once: nothing it would still do in the background counts.)
    first.die();
    let held = store.stats().unflushed_bytes;
    let tables = bucket.objects().list("dblog/t/mysql/b/o/").await.unwrap().len();
    assert!(tables >= 3, "{tables} tables were written on the way");
    // (Four memtables are a database's part of them, and a commit comes on top.)
    assert!(held < 5 * MEMTABLE, "{held} bytes in memory");
    drop(db);
    let other = bucket.another();
    other.hold(Some("/b/o/"));
    let (_, second) = node(&other, options(dir.path())).await;
    let db = tokio::time::timeout(Duration::from_secs(20), second.open_claiming("mysql/b", true)).await.expect("it waits for no table").unwrap();
    assert!(all(&db.begin(TxOptions::default()).unwrap()).await == then);
}

/// Who goes back to look at something only reads. What the open wrote is merged all the same. (A branch leaves tables of its parent's, which
/// large commits brought, until it has written as much: so none come late here.)
#[tokio::test]
async fn what_an_open_wrote_is_merged_though_nobody_writes() {
    let dir = tempfile::tempdir().unwrap();
    let bucket = Bucket::new(4, Faults::default());
    let then = branched(&bucket, dir.path(), 30).await;
    let (_, store) = node(&bucket.another(), options(dir.path())).await;
    let db = store.open("mysql/b").await.unwrap();
    assert_eq!(db.shape(), None, "nothing is being merged");
    merged(&db).await.expect("merging ends");
    assert!(all(&db.begin(TxOptions::default()).unwrap()).await == then);
}

/// One that ends on the way left the database as it was.
#[tokio::test]
async fn an_open_that_ends_halfway_lost_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let bucket = Bucket::new(2, Faults::default());
    let then = branched(&bucket, dir.path(), ROUNDS).await;
    for written in 0..4 {
        let dying = bucket.another();
        let (_, store) = node(&dying, options(dir.path())).await;
        let opening = tokio::spawn(async move { store.open_claiming("mysql/b", true).await.map(drop) });
        let tables = async || bucket.objects().list("dblog/t/mysql/b/o/").await.unwrap().len();
        let before = tables().await;
        while tables().await < before + written && !opening.is_finished() {
            tokio::task::yield_now().await;
        }
        dying.die();
        opening.abort();
        let _ = opening.await;
    }
    let (_, store) = node(&bucket.another(), options(dir.path())).await;
    let db = store.open_claiming("mysql/b", true).await.unwrap();
    assert!(all(&db.begin(TxOptions::default()).unwrap()).await == then);
}

/// Whoever takes over from an owner that died waits for no table, and storage that takes none doesn't keep it from that.
#[tokio::test]
async fn a_takeover_writes_nothing_before_it_is_open() {
    let dir = tempfile::tempdir().unwrap();
    let bucket = Bucket::new(3, Faults::default());
    let (first, second) = (bucket.another(), bucket.another());
    for of in [&first, &second] {
        of.hold(Some("/o/table"));
    }
    let (_, store) = node(&first, options(dir.path())).await;
    store.create("mysql/a", DAY).await.unwrap();
    let db = store.open("mysql/a").await.unwrap();
    let mut n = 0;
    // As much as it takes while none of it gets into tables.
    while db.unflushed() < 3 * MEMTABLE {
        let tx = db.begin(TxOptions::default()).unwrap();
        insert(&tx, n, vec![7; 1000]).await.unwrap();
        tx.commit().await.unwrap();
        n += 1;
    }
    first.die();
    let (_, store) = node(&second, options(dir.path())).await;
    let db = tokio::time::timeout(Duration::from_secs(20), store.open_claiming("mysql/a", true)).await.expect("it waits for no table").unwrap();
    assert_eq!(all(&db.begin(TxOptions::default()).unwrap()).await.len(), n as usize);
}
