//! Reproductions of a review's fourth look: each says what should hold.

mod common;
use common::*;
use kv_store::*;
use std::time::Duration;
use tokio::time::{sleep, timeout};

const MS: Duration = Duration::from_millis(1);

fn begin(db: &Db) -> Tx {
    db.begin(TxOptions::default()).unwrap()
}

fn noise(seed: u32, n: usize) -> bytes::Bytes {
    let mut x = u64::from(seed) + 1;
    (0..n)
        .map(|_| {
            x = x.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
            (x >> 56) as u8
        })
        .collect::<Vec<_>>()
        .into()
}

fn in_table(table: u8, n: u32) -> bytes::Bytes {
    [&[table][..], &n.to_be_bytes()].concat().into()
}

async fn load(db: &Db, table: u8, rows: std::ops::Range<u32>, size: usize) -> Result<Version> {
    let tx = begin(db);
    for n in rows {
        tx.load(in_table(table, n), Some(noise(n, size))).await?;
    }
    tx.commit().await
}

/// TRUNCATE TABLE while a flush is under way, and then a restore to just before it: the one that whoever
/// truncated the wrong table asks for.
#[tokio::test(start_paused = true)]
async fn a_restore_to_just_before_a_drop_has_the_rows() {
    let dir = tempfile::tempdir().unwrap();
    let bucket = Bucket::new(1, Faults::default());
    let options = StoreOptions { tx_memory: 8 << 10, spill_dir: Some(dir.path().into()), ..Default::default() };
    let (log, store) = node(&bucket, options).await;
    store.create("mysql/a", DAY).await.unwrap();
    let db = store.open("mysql/a").await.unwrap();
    // What the flush has to write first: 200 KB, at 100 KB a second.
    for n in 0..40 {
        load(&db, 1, n * 5..n * 5 + 5, 1000).await.unwrap();
    }
    bucket.faults.lock().speed = 100_000;
    // A transaction that went to disk is written as tables: what is in memory is to be flushed at once.
    load(&db, 3, 0..12, 1000).await.unwrap();
    // The table, in memory; and another such transaction.
    load(&db, 2, 0..5, 100).await.unwrap();
    let before = load(&db, 4, 0..12, 1000).await.unwrap();
    let tx = begin(&db);
    tx.drop_range(&Span::prefix(vec![2])).unwrap();
    let drop = tx.commit().await.unwrap();
    assert_eq!(drop, before + 1);
    // Now, and once everything is written.
    let mut found = Vec::new();
    for (n, wait) in [(0, 0), (1, 3_000), (2, 60_000)] {
        sleep(MS * wait).await;
        let id = format!("mysql/then{n}");
        log.branch("mysql/a", &id, tenant_log::At::Lsn(before), DAY).await.unwrap();
        let then = store.open(&id).await.unwrap();
        found.push(rows(&begin(&then), Span::prefix(vec![2]).into(), ScanOptions::default()).await.len());
    }
    assert_eq!(found, [5, 5, 5], "rows of the table just before it was truncated: at once, 3 s and a minute later");
}

/// A large transaction that drops a table (ALTER TABLE that copies it) can't be stored: nothing was
/// committed, so the table's AUTO_INCREMENT goes on where it was.
#[tokio::test]
async fn a_drop_that_fails_keeps_the_counter() {
    let dir = tempfile::tempdir().unwrap();
    let (bucket, _store, db) = database(StoreOptions { tx_memory: 8 << 10, spill_dir: Some(dir.path().into()), ..Default::default() }).await;
    let mine = db.counter(7).await.unwrap();
    assert_eq!(mine.take(10, 1, 1, u64::MAX), Some(1));
    load(&db, 1, 0..1, 10).await.unwrap();
    assert_eq!(mine.take(5, 1, 1, u64::MAX), Some(11));
    let tx = begin(&db);
    for n in 0..200 {
        tx.load(in_table(2, n), Some(noise(n, 1000))).await.unwrap();
    }
    tx.drop_counter(7).await.unwrap();
    bucket.faults.lock().refused = 1.0;
    let r = tx.commit().await;
    bucket.faults.lock().refused = 0.0;
    assert!(matches!(r, Err(Error::Storage(_))), "{r:?}");
    let theirs = db.counter(7).await.unwrap();
    let given = (mine.take(1, 1, 1, u64::MAX), theirs.take(1, 1, 1, u64::MAX));
    assert_eq!(given, (Some(16), Some(17)), "two sessions' next values, after 15 were given");
}

/// As on a node of 8 GB, sixteen times smaller: what rolld gives (`databases.rs`, `Room::of`).
fn small_node(spill: &std::path::Path) -> StoreOptions {
    StoreOptions { memtable_bytes: 1 << 20, memtables_bytes: 5 << 20, work_bytes: 16 << 20, table_bytes: 2 << 20, tx_memory: 512 << 10, spill_dir: Some(spill.into()), ..Default::default() }
}

/// One database's large transaction is being stored, and its uploads hang (for three minutes, by the
/// storage client's timeout).
#[tokio::test(start_paused = true)]
async fn a_hung_large_commit_keeps_nobody_elses_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let bucket = Bucket::new(1, Faults::default());
    let (_, store) = node(&bucket, small_node(dir.path())).await;
    for id in ["mysql/stuck", "mysql/well"] {
        store.create(id, DAY).await.unwrap();
    }
    let (stuck, well) = (store.open("mysql/stuck").await.unwrap(), store.open("mysql/well").await.unwrap());
    bucket.hold(Some("mysql/stuck"));
    tokio::spawn(async move { load(&stuck, 1, 0..1000, 1000).await });
    sleep(MS * 1000).await;
    let r = timeout(MS * 60_000, load(&well, 1, 0..1000, 1000)).await;
    assert!(r.is_ok(), "a neighbour's transaction of 1 MB waits for a minute, with its locks");
}

/// The same for flushes: four databases' uploads hang, and a fifth's writes have to be written out.
#[tokio::test(start_paused = true)]
async fn hung_flushes_keep_nobody_elses_commits() {
    let dir = tempfile::tempdir().unwrap();
    let bucket = Bucket::new(1, Faults::default());
    let (_, store) = node(&bucket, small_node(dir.path())).await;
    let mut dbs = Vec::new();
    for id in ["mysql/stuck0", "mysql/stuck1", "mysql/stuck2", "mysql/stuck3", "mysql/well"] {
        store.create(id, DAY).await.unwrap();
        let db = store.open(id).await.unwrap();
        // Past the first commits, which go into the manifest.
        for n in 0..5 {
            load(&db, 9, n..n + 1, 10).await.unwrap();
        }
        dbs.push(db);
    }
    let well = dbs.pop().unwrap();
    bucket.hold(Some("mysql/stuck"));
    for db in dbs {
        tokio::spawn(async move {
            for n in 0..14 {
                load(&db, 1, n * 100..n * 100 + 100, 1000).await.unwrap();
            }
        });
    }
    sleep(MS * 5000).await;
    for n in 0..120 {
        let r = timeout(MS * 60_000, load(&well, 1, n * 100..n * 100 + 100, 1000)).await;
        assert!(r.is_ok(), "commit {n} of the database whose uploads go through waits for a minute: {:?}", store.stats());
        r.unwrap().unwrap();
    }
}
