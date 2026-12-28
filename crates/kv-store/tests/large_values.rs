//! A transaction's large values, which are in files of their own on this machine until it commits.

mod common;
use bytes::Bytes;
use common::*;
use kv_store::*;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;
use tokio::time::{sleep, timeout};

const KB: usize = 1 << 10;
const MB: usize = 1 << 20;

/// `n` says which it is. Every other one packs.
fn value(n: u64, size: usize) -> Bytes {
    let mut x = (n + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut v = vec![b'x'; size];
    let noise = if n.is_multiple_of(2) { size } else { size.min(64) };
    v[..noise].chunks_mut(8).for_each(|c| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        c.copy_from_slice(&x.to_le_bytes()[..c.len()]);
    });
    v.into()
}

/// Files that hold everything over so many bytes.
fn options(dir: &Path, tx_memory: usize) -> StoreOptions {
    StoreOptions { tx_memory, spill_dir: Some(dir.into()), ..Default::default() }
}

fn files(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

fn begin(db: &Db) -> Tx {
    db.begin(TxOptions::default()).unwrap()
}

/// All that `tx` reads, by a scan and one by one, forward and backward, is `want`.
async fn is(tx: &Tx, want: &BTreeMap<u32, Bytes>, what: &str) {
    let expected: Vec<(Bytes, Bytes)> = want.iter().map(|(n, v)| (key(*n), v.clone())).collect();
    assert!(all(tx).await == expected, "{what}: a scan");
    let back = rows(tx, index().into(), ScanOptions { direction: Direction::Backward, ..Default::default() }).await;
    assert!(back.into_iter().rev().eq(expected.iter().cloned()), "{what}: a scan backward");
    for n in 0..40 {
        assert!(tx.get(&key(n)).await.unwrap() == want.get(&n).cloned(), "{what}: row {n}");
    }
}

/// Around each size at which something else is done with a value; in its transaction, after its commit, and opened again.
#[tokio::test]
async fn every_size_comes_back() {
    let dir = tempfile::tempdir().unwrap();
    let bucket = Bucket::new(1, Faults::default());
    let (_, store) = node(&bucket, options(dir.path(), 64 * KB)).await;
    store.create("mysql/a", DAY).await.unwrap();
    let db = store.open("mysql/a").await.unwrap();
    let mut want = BTreeMap::new();
    let tx = begin(&db);
    for size in [0, 1, 32 * KB, 64 * KB, MB, 3 * MB] {
        for size in [size.saturating_sub(1), size, size + 1] {
            for _ in 0..2 {
                let n = want.len() as u32;
                let v = value(n.into(), size);
                // (A row comes whole, or in pieces that aren't as long as each other.)
                if size > 100 && n.is_multiple_of(3) {
                    let pieces = Pieces(vec![v.slice(..7), v.slice(7..size - 50), v.slice(size - 50..)]);
                    tx.insert_pieces(&index(), key(n), pieces, ROW).await.unwrap();
                } else {
                    insert(&tx, n, v.clone()).await.unwrap();
                }
                want.insert(n, v);
            }
        }
    }
    is(&tx, &want, "its own").await;
    assert!(files(dir.path()) > 2);
    tx.commit().await.unwrap();
    assert_eq!((files(dir.path()), store.stats().spilled_bytes), (0, 0));
    is(&begin(&db), &want, "committed").await;
    db.flush().await.unwrap();
    db.close().await.unwrap();
    is(&begin(&store.open("mysql/a").await.unwrap()), &want, "opened again").await;
}

/// The same rows changed over and over, with savepoints that some of it goes back to, until files are merged: what is there
/// is what a map says, at each step.
#[tokio::test]
async fn versions_and_savepoints() {
    for commits in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let bucket = Bucket::new(1, Faults::default());
        let (_, store) = node(&bucket, options(dir.path(), 100 * KB)).await;
        store.create("mysql/a", DAY).await.unwrap();
        let db = store.open("mysql/a").await.unwrap();
        let tx = begin(&db);
        let (mut want, mut n) = (BTreeMap::new(), 0u64);
        let mut change = async |want: &mut BTreeMap<u32, Bytes>, row: u32| {
            n += 1;
            let v = value(n, [100, 40 * KB, 200 * KB, 2 * MB][(n % 4) as usize]);
            match n % 7 {
                0 if want.contains_key(&row) => {
                    tx.delete(key(row)).await.unwrap();
                    want.remove(&row);
                }
                _ => {
                    let halves = Pieces(vec![v.slice(..v.len() / 2), v.slice(v.len() / 2..)]);
                    match (want.insert(row, v.clone()).is_some(), n % 2) {
                        (true, 0) => tx.update(key(row), v).await.unwrap(),
                        (true, _) => tx.update_pieces(key(row), halves).await.unwrap(),
                        (false, _) => _ = insert(&tx, row, v).await.unwrap(),
                    }
                }
            }
        };
        for round in 0..24u32 {
            for row in 0..4 {
                change(&mut want, row).await;
            }
            let (to, before) = (tx.savepoint(), want.clone());
            for row in 2..6 {
                change(&mut want, row).await;
            }
            if round % 3 != 0 {
                tx.rollback_to(to).unwrap();
                want = before;
            }
            is(&tx, &want, &format!("round {round}")).await;
        }
        let on_disk: u64 = std::fs::read_dir(dir.path()).unwrap().map(|f| f.unwrap().metadata().unwrap().len()).sum();
        assert_eq!(store.stats().spilled_bytes, on_disk, "what is counted is what is there");
        if commits {
            tx.commit().await.unwrap();
        } else {
            tx.rollback().await.unwrap();
            want.clear();
        }
        assert_eq!((files(dir.path()), store.stats().spilled_bytes), (0, 0));
        is(&begin(&db), &want, "at the end").await;
    }
}

/// Files go with their transaction, however that ends; and what a process left that was killed, when the next one starts.
#[tokio::test]
async fn nothing_is_left_on_the_disk() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let bucket = Bucket::new(1, Faults::default());
    let limits = StoreOptions { tx_idle: Duration::from_secs(3), spill_bytes: 9 * MB as u64, spill_bytes_all: 13 * MB as u64, ..options(dir.path(), 64 * KB) };
    let (_, store) = node(&bucket, limits.clone()).await;
    for id in ["mysql/a", "mysql/b"] {
        store.create(id, DAY).await.unwrap();
    }
    let (db, other) = (store.open("mysql/a").await.unwrap(), store.open("mysql/b").await.unwrap());
    let large = async |db: &Db, rows: u32| {
        let tx = begin(db);
        for n in 0..rows {
            insert(&tx, n, value(0, 2 * MB)).await?;
        }
        Ok::<_, Error>(tx)
    };
    // Dropped, as when its connection is gone; and forgotten by its client.
    let tx = large(&db, 2).await.unwrap();
    for f in std::fs::read_dir(dir.path()).unwrap() {
        assert_eq!(f.unwrap().metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
    drop(tx);
    assert_eq!(files(dir.path()), 0);
    let tx = large(&db, 2).await.unwrap();
    let ended = async { while !tx.is_ended() || files(dir.path()) > 0 { sleep(Duration::from_millis(50)).await } };
    timeout(Duration::from_secs(20), ended).await.expect("a transaction nobody goes on with");
    // In the middle of a write, whose thread goes on for a moment.
    for ms in [0, 1, 2, 4, 8, 16] {
        let (db, v) = (db.clone(), value(0, 8 * MB));
        let write = tokio::spawn(async move { _ = insert(&begin(&db), 0, v).await });
        sleep(Duration::from_millis(ms)).await;
        write.abort();
        _ = write.await;
    }
    // (Its thread may only begin now: nothing is there for half a second.)
    let gone = async {
        let mut quiet = 0;
        while quiet < 50 {
            quiet = if (files(dir.path()), store.stats().spilled_bytes) == (0, 0) { quiet + 1 } else { 0 };
            sleep(Duration::from_millis(10)).await;
        }
    };
    timeout(Duration::from_secs(20), gone).await.expect("files of a write that nobody waits for");
    // Too much for the database, and for the node beside another's: refused, and before it's written.
    let e = large(&db, 5).await.map(drop).unwrap_err();
    assert!(matches!(e, Error::TooLarge(_)), "{e}");
    assert_eq!((files(dir.path()), store.stats().spilled_bytes), (0, 0));
    let first = large(&db, 4).await.unwrap();
    assert!(matches!(large(&other, 3).await.map(drop).unwrap_err(), Error::NoRoom));
    assert!(store.stats().spilled_bytes <= 13 * MB as u64);
    // The process is killed.
    std::mem::forget(first);
    assert!(files(dir.path()) > 0);
    std::fs::write(dir.path().join("somebody's"), "else").unwrap();
    node(&bucket.another(), limits).await;
    assert_eq!(files(dir.path()), 1);
}

/// Somebody reads what isn't committed yet, as its transaction ends. They see it or not, and nothing fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_reads_uncommitted_values_never_misses_their_file() {
    let dir = tempfile::tempdir().unwrap();
    let bucket = Bucket::new(1, Faults::default());
    let (_, store) = node(&bucket, options(dir.path(), 16 * KB)).await;
    store.create("mysql/a", DAY).await.unwrap();
    let db = store.open("mysql/a").await.unwrap();
    let reads: Vec<_> = (0..3)
        .map(|_| {
            let db = db.clone();
            tokio::spawn(async move {
                let mut seen = 0;
                while seen < 100 {
                    let tx = db.begin(TxOptions { isolation: Isolation::ReadUncommitted, ..Default::default() }).unwrap();
                    seen += usize::from(tx.get(&key(0)).await.unwrap().is_some_and(|v| v == value(0, 100 * KB)));
                    seen += all(&tx).await.len();
                }
            })
        })
        .collect();
    let end = tokio::time::Instant::now() + Duration::from_secs(60);
    while !reads.iter().all(|r| r.is_finished()) {
        assert!(tokio::time::Instant::now() < end, "nobody sees the values");
        let tx = begin(&db);
        insert(&tx, 0, value(0, 100 * KB)).await.unwrap();
        tx.rollback().await.unwrap();
    }
    for r in reads {
        r.await.unwrap();
    }
}

/// Transactions of nothing but large rows, and another node takes the database over at any moment of them. Each is there
/// whole or not at all, and whoever was told that it's stored finds it.
#[tokio::test(start_paused = true)]
async fn a_takeover_in_the_middle_of_large_commits() {
    let (mut stored, mut lost) = (0, 0);
    for ms in (0..1500).step_by(50) {
        let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
        let bucket = Bucket::new(ms, Faults { latency: Duration::from_millis(30), jitter: Duration::from_millis(20), speed: 20 * MB, ..Default::default() });
        let (_, one) = node(&bucket, options(dirs[0].path(), 100 * KB)).await;
        let (log, two) = node(&bucket.another(), options(dirs[1].path(), 100 * KB)).await;
        one.create("mysql/a", DAY).await.unwrap();
        let db = one.open("mysql/a").await.unwrap();
        let takes = tokio::spawn(async move {
            sleep(Duration::from_millis(ms)).await;
            log.fence("mysql/a").await.unwrap();
        });
        let mut told = Vec::new();
        for t in 0..4u32 {
            let one = async {
                let tx = db.begin(TxOptions::default())?;
                for n in t * 5..t * 5 + 5 {
                    tx.load(key(n), Some(value(n.into(), 700 * KB))).await?;
                }
                tx.commit().await
            };
            told.push(one.await);
        }
        takes.await.unwrap();
        drop(db);
        let db = two.open("mysql/a").await.unwrap();
        let tx = begin(&db);
        for (t, told) in told.into_iter().enumerate() {
            let mut there = 0;
            for n in t as u32 * 5..t as u32 * 5 + 5 {
                let v = tx.get(&key(n)).await.unwrap();
                assert!(v.is_none() || v == Some(value(n.into(), 700 * KB)), "{ms} ms: row {n} is another");
                there += usize::from(v.is_some());
            }
            assert!(there == 0 || there == 5, "{ms} ms: {there} of 5 rows of transaction {t}");
            match told {
                Ok(_) => assert_eq!(there, 5, "{ms} ms: transaction {t} was acknowledged, and is lost"),
                Err(e) => assert!(matches!(e, Error::Gone(_)), "{ms} ms: {e}"),
            }
            if there == 5 { stored += 1 } else { lost += 1 }
        }
        let gone = async { while files(dirs[0].path()) > 0 { sleep(Duration::from_millis(5)).await } };
        timeout(Duration::from_secs(60), gone).await.expect("its files stay");
    }
    println!("{stored} stored, {lost} not");
    assert!(stored > 10 && lost > 10);
}

/// The disk is full: an error that says so, nothing left of it, and it goes again once there is room. Needs a small disk:
/// `unshare -Urm sh -c 'mount -t tmpfs -o size=20m none <dir>; SMALL_DISK=<dir> <binary> --ignored a_full_disk'`.
#[tokio::test]
#[ignore]
async fn a_full_disk_is_said() {
    let dir = std::path::PathBuf::from(std::env::var("SMALL_DISK").unwrap());
    let bucket = Bucket::new(1, Faults::default());
    let (_, store) = node(&bucket, options(&dir, 64 * KB)).await;
    store.create("mysql/a", DAY).await.unwrap();
    let db = store.open("mysql/a").await.unwrap();
    for size in [40 * KB, 5 * MB, 30 * MB] {
        let tx = begin(&db);
        let e = async {
            for n in 0..1000 {
                // (Rows that aren't large values fill it too.)
                insert(&tx, n, value(0, if n % 3 == 0 { 30 * KB } else { size })).await?;
            }
            Ok::<_, Error>(())
        };
        let e = timeout(Duration::from_secs(20), e).await.expect("it hangs").unwrap_err();
        println!("{size}: {e}");
        assert!(matches!(e, Error::NoRoom), "{e:?}");
        tx.rollback().await.unwrap();
        assert_eq!((files(&dir), store.stats().spilled_bytes), (0, 0));
    }
    let tx = begin(&db);
    insert(&tx, 0, value(0, 5 * MB)).await.unwrap();
    tx.commit().await.unwrap();
}
