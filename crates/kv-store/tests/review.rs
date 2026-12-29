//! Reproductions of a review's findings: each says what should hold, and fails while it doesn't.

mod common;
use bytes::Bytes;
use common::*;
use kv_store::*;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{sleep, timeout};

const MS: Duration = Duration::from_millis(1);

fn begin(db: &Db) -> Tx {
    db.begin(TxOptions::default()).unwrap()
}

fn begin_at(db: &Db, isolation: Isolation) -> Tx {
    db.begin(TxOptions { isolation, ..Default::default() }).unwrap()
}

fn noise(seed: u32, n: usize) -> Bytes {
    let mut x = u64::from(seed) + 1;
    (0..n)
        .map(|_| {
            x = x.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
            (x >> 56) as u8
        })
        .collect::<Vec<_>>()
        .into()
}

fn in_table(table: u8, n: u32) -> Bytes {
    [&[table][..], &n.to_be_bytes()].concat().into()
}

async fn load(db: &Db, table: u8, rows: std::ops::Range<u32>) {
    let tx = begin(db);
    for n in rows {
        tx.load(in_table(table, n), Some(noise(n, 100))).await.unwrap();
    }
    tx.commit().await.unwrap();
}

/// A row as a mutex: whoever gets its lock sees what the one before did under it. The log's upload
/// is held to make the moment between "in the queue" and "stored" long; it is 25 to 75 ms on S3.
async fn a_lock_shows_what_was_done_under_it(isolation: Isolation) {
    let (bucket, _store, db) = database(StoreOptions::default()).await;
    let tx = begin(&db);
    insert(&tx, 1, "mutex").await.unwrap();
    tx.commit().await.unwrap();
    let one = begin_at(&db, isolation);
    one.get_locked(&index(), &key(1), LockMode::Exclusive, OnLocked::Wait).await.unwrap().unwrap();
    insert(&one, 2, "done under the lock").await.unwrap();
    bucket.hold(Some("dblog/"));
    let stores = tokio::spawn(one.commit());
    let two = begin_at(&db, isolation);
    two.statement();
    two.get_locked(&index(), &key(1), LockMode::Exclusive, OnLocked::Wait).await.unwrap().unwrap();
    two.statement();
    let b = bucket.clone();
    tokio::spawn(async move {
        sleep(MS * 50).await;
        b.hold(None);
    });
    let seen = two.get(&key(2)).await.unwrap();
    stores.await.unwrap().unwrap();
    assert_eq!(seen, Some("done under the lock".into()));
}

#[tokio::test]
async fn a_lock_shows_what_was_done_under_it_read_committed() {
    a_lock_shows_what_was_done_under_it(Isolation::ReadCommitted).await;
}

#[tokio::test]
async fn a_lock_shows_what_was_done_under_it_repeatable_read() {
    a_lock_shows_what_was_done_under_it(Isolation::RepeatableRead).await;
}

/// UPDATE t …; INSERT INTO s SELECT … FROM t: the changes spill while `t` is read.
#[tokio::test]
async fn a_cursor_sees_its_own_changes_after_a_spill() {
    let dir = tempfile::tempdir().unwrap();
    let (_b, _s, db) = database(StoreOptions { tx_memory: 2 << 20, spill_dir: Some(dir.path().into()), ..Default::default() }).await;
    let n = 5000;
    let tx = begin(&db);
    for i in 0..n {
        tx.load(key(i), Some("old".into())).await.unwrap();
    }
    tx.commit().await.unwrap();
    let tx = begin(&db);
    for i in 0..n {
        tx.update(key(i), "new".into()).await.unwrap();
    }
    let mut cursor = tx.scan(index().into(), ScanOptions::default()).unwrap();
    let (mut old, mut rows) = (0, 0);
    loop {
        let b = cursor.next_batch().await.unwrap();
        if b.is_empty() {
            break;
        }
        for (k, v) in b.iter() {
            rows += 1;
            old += u32::from(v == "old");
            tx.load([&[2u8][..], k].concat().into(), Some(noise(rows, 1000))).await.unwrap();
        }
    }
    assert_eq!((rows, old), (n, 0), "rows read, and rows as they were before this transaction's UPDATE");
}

/// A flush takes small runs along and drops the deletion, as nothing lies below; a merge that had
/// waited for its turn moves the same runs down, with the deleted row.
#[tokio::test(start_paused = true)]
async fn a_deleted_row_stays_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let bucket = Bucket::new(1, Faults::default());
    let options = StoreOptions { tx_memory: 8 << 10, spill_dir: Some(dir.path().into()), ..Default::default() };
    let (_, store) = node(&bucket, options.clone()).await;
    // Two other databases are merging, which takes them two seconds: the node's two turns are taken.
    let mut others = Vec::new();
    for id in ["mysql/x", "mysql/y"] {
        store.create(id, DAY).await.unwrap();
        let db = store.open(id).await.unwrap();
        for _ in 0..4 {
            // Not a large transaction each.
            for from in (0..200).step_by(5) {
                load(&db, 1, from..from + 5).await;
            }
            db.flush().await.unwrap();
        }
        bucket.faults.lock().speed = 10_000;
        sleep(MS * 10).await;
        bucket.faults.lock().speed = 0;
        others.push(db);
    }
    store.create("mysql/a", DAY).await.unwrap();
    let db = store.open("mysql/a").await.unwrap();
    // Four large transactions whose tables are small (a value changed over and over, or a BLOB).
    for t in 0..4 {
        let tx = begin(&db);
        for i in 0..40 {
            tx.savepoint();
            tx.load(key(t), Some(noise(i, 100))).await.unwrap();
        }
        tx.commit().await.unwrap();
        db.flush().await.unwrap();
    }
    let tx = begin(&db);
    tx.delete(key(0)).await.unwrap();
    tx.commit().await.unwrap();
    for from in (0..500).step_by(5) {
        let tx = begin(&db);
        for n in from..from + 5 {
            tx.load(in_table(2, n), Some(noise(n, 1000))).await.unwrap();
        }
        tx.commit().await.unwrap();
    }
    assert_eq!(begin(&db).get(&key(0)).await.unwrap(), None);
    // The flush's upload takes five seconds or so; in the middle of it the turn comes.
    bucket.faults.lock().speed = 100_000;
    let flush = tokio::spawn({
        let db = db.clone();
        async move { db.flush().await }
    });
    flush.await.unwrap().unwrap();
    bucket.faults.lock().speed = 0;
    sleep(MS * 5000).await;
    let here = begin(&db).get(&key(0)).await.unwrap().is_some();
    db.close().await.unwrap();
    let there = begin(&store.open("mysql/a").await.unwrap()).get(&key(0)).await.unwrap().is_some();
    assert_eq!((here, there), (false, false), "the deleted row is back (now, after opening it again)");
}

/// DROP TABLE while a merge of its rows is under way.
#[tokio::test(start_paused = true)]
async fn a_dropped_table_stays_dropped() {
    let (bucket, _store, db) = database(StoreOptions::default()).await;
    for _ in 0..4 {
        load(&db, 1, 0..1000).await;
        db.flush().await.unwrap();
    }
    // The merge that begins now uploads for a second.
    bucket.faults.lock().speed = 100_000;
    sleep(MS * 10).await;
    bucket.faults.lock().speed = 0;
    let tx = begin(&db);
    tx.drop_range(&index()).unwrap();
    tx.commit().await.unwrap();
    db.flush().await.unwrap();
    assert_eq!(all(&begin(&db)).await.len(), 0);
    sleep(MS * 3000).await;
    db.flush().await.unwrap();
    sleep(MS * 1000).await;
    assert_eq!((all(&begin(&db)).await.len(), db.estimate(&index().into()).await.unwrap().rows), (0, 0));
}

/// The lock on a row whose change was undone goes once the files of the transaction are merged.
#[tokio::test]
async fn an_undone_change_keeps_its_lock() {
    let dir = tempfile::tempdir().unwrap();
    let (_b, _s, db) = database(StoreOptions { tx_memory: 4 << 10, spill_dir: Some(dir.path().into()), ..Default::default() }).await;
    load(&db, 1, 0..3).await;
    let tx = begin(&db);
    tx.get_locked(&index(), &key(1), LockMode::Exclusive, OnLocked::Wait).await.unwrap().unwrap();
    let save = tx.savepoint();
    tx.update(key(1), "undone".into()).await.unwrap();
    let mut n = 0;
    let mut write = async |rows: u32| {
        for _ in 0..rows {
            n += 1;
            tx.load(in_table(2, n), Some(noise(n, 100))).await.unwrap();
        }
    };
    write(20).await;
    tx.rollback_to(save).unwrap();
    let other = begin(&db);
    write(400).await;
    let r = other.get_locked(&index(), &key(1), LockMode::Exclusive, OnLocked::NoWait).await;
    assert!(matches!(r, Err(Error::NoWait)), "SELECT … FOR UPDATE's lock is gone");
}

/// READ COMMITTED: FOR SHARE, then an UPDATE that passes over the row.
#[tokio::test]
async fn a_shared_lock_outlives_a_stronger_one_let_go() {
    let (_b, _s, db) = database(StoreOptions::default()).await;
    load(&db, 1, 0..3).await;
    let tx = begin_at(&db, Isolation::ReadCommitted);
    tx.get_locked(&index(), &key(1), LockMode::Shared, OnLocked::Wait).await.unwrap().unwrap();
    let scan = LockScan { index: index(), range: KeyRange::point(key(1)), direction: Direction::Forward, mode: LockMode::Exclusive, on_locked: OnLocked::Wait, semi_consistent: true };
    let mut c = tx.scan_locked(scan).unwrap();
    c.next().await.unwrap().unwrap();
    c.release_current();
    let r = begin(&db).get_locked(&index(), &key(1), LockMode::Exclusive, OnLocked::NoWait).await;
    assert!(matches!(r, Err(Error::NoWait)), "FOR SHARE's lock is gone: {r:?}");
}

/// Who waits behind another waits, once that one has its lock, for it and for all others that have one.
#[tokio::test(start_paused = true)]
async fn whoever_has_a_row_knows_who_waits_for_it() {
    let (_b, _s, db) = database(StoreOptions::default()).await;
    load(&db, 1, 0..3).await;
    let waits = |mode, wait| {
        let tx = begin(&db);
        tx.set_lock_wait(wait);
        tokio::spawn(async move {
            let r = tx.get_locked(&index(), &key(1), mode, OnLocked::Wait).await;
            (tx, r)
        })
    };
    let first = begin(&db);
    first.get_locked(&index(), &key(1), LockMode::Shared, OnLocked::Wait).await.unwrap().unwrap();
    assert!(!first.is_wanted());
    let gives_up = waits(LockMode::Exclusive, MS * 1000);
    sleep(MS * 10).await;
    let reads = waits(LockMode::Shared, MS * 50_000);
    sleep(MS * 10).await;
    let writes = waits(LockMode::Exclusive, MS * 50_000);
    sleep(MS * 10).await;
    assert!(first.is_wanted());
    let (gave_up, r) = gives_up.await.unwrap();
    assert!(matches!(r, Err(Error::LockWaitTimeout)), "{r:?}");
    let (second, r) = reads.await.unwrap();
    r.unwrap().unwrap();
    assert!(second.is_wanted() && !gave_up.is_wanted());
    assert!(first.is_wanted(), "both have the row that the other wants to change");
    writes.abort();
    sleep(MS * 10).await;
    assert!(!first.is_wanted() && !second.is_wanted());
}

/// The same for tables' locks.
#[tokio::test(start_paused = true)]
async fn whoever_has_a_table_knows_who_waits_for_it() {
    let (_b, _s, db) = database(StoreOptions::default()).await;
    let waits = |mode, wait| {
        let tx = begin(&db);
        tx.set_lock_wait(wait);
        tokio::spawn(async move {
            let r = tx.lock_table(1, mode, OnLocked::Wait).await;
            (tx, r)
        })
    };
    let first = begin(&db);
    first.lock_table(1, TableLock::Shared, OnLocked::Wait).await.unwrap();
    let gives_up = waits(TableLock::Exclusive, MS * 1000);
    sleep(MS * 10).await;
    let reads = waits(TableLock::Shared, MS * 50_000);
    sleep(MS * 10).await;
    let writes = waits(TableLock::IntentionExclusive, MS * 50_000);
    let (_gave_up, r) = gives_up.await.unwrap();
    assert!(matches!(r, Err(Error::LockWaitTimeout)), "{r:?}");
    let (second, r) = reads.await.unwrap();
    r.unwrap();
    assert!(second.is_wanted() && first.is_wanted(), "both have the table shared: {} {}", second.is_wanted(), first.is_wanted());
    writes.abort();
    sleep(MS * 10).await;
    assert!(!first.is_wanted() && !second.is_wanted());
}

/// And for an insert into a gap: behind who waits for the row after it and the gap, which another has, too.
#[tokio::test(start_paused = true)]
async fn whoever_has_a_gap_knows_who_waits_to_insert() {
    let (_b, _s, db) = database(StoreOptions::default()).await;
    let tx = begin(&db);
    for n in [1, 5] {
        insert(&tx, n, "a row").await.unwrap();
    }
    tx.commit().await.unwrap();
    // The gap between the two, without a row; and the row after it, without the gap.
    let (gap, row) = (begin(&db), begin(&db));
    assert!(gap.get_locked(&index(), &key(3), LockMode::Shared, OnLocked::Wait).await.unwrap().is_none());
    row.get_locked(&index(), &key(5), LockMode::Exclusive, OnLocked::Wait).await.unwrap().unwrap();
    let both = begin(&db);
    let both = tokio::spawn(async move {
        let scan = LockScan { index: index(), range: KeyRange::new(key(2), key(6)), direction: Direction::Forward, mode: LockMode::Exclusive, on_locked: OnLocked::Wait, semi_consistent: false };
        let r = both.scan_locked(scan).unwrap().next().await.map(|r| r.is_some());
        (both, r)
    });
    sleep(MS * 10).await;
    assert!(row.is_wanted() && !gap.is_wanted());
    let inserts = begin(&db);
    let inserts = tokio::spawn(async move { insert(&inserts, 3, "new").await.map(drop) });
    sleep(MS * 10).await;
    assert!(!inserts.is_finished());
    drop(row);
    let (both, r) = both.await.unwrap();
    assert!(r.unwrap());
    sleep(MS * 10).await;
    assert!(!inserts.is_finished());
    assert!(both.is_wanted() && gap.is_wanted(), "both have the gap: {} {}", both.is_wanted(), gap.is_wanted());
    inserts.abort();
    sleep(MS * 10).await;
    assert!(!both.is_wanted() && !gap.is_wanted());
}

/// The gap before a range is looked up in object storage; an insert into the range comes meanwhile.
#[tokio::test(start_paused = true)]
async fn a_locked_range_has_no_phantoms() {
    let options = StoreOptions { block_bytes: 512, ..Default::default() };
    let (bucket, store, db) = database(options.clone()).await;
    let tx = begin(&db);
    for n in 0..400 {
        tx.load(key(n * 2), Some(noise(n, 100))).await.unwrap();
    }
    tx.commit().await.unwrap();
    // (Closing alone leaves so little in the log, and nothing would be read from storage.)
    db.flush().await.unwrap();
    db.close().await.unwrap();
    drop((db, store));
    let mut phantoms = Vec::new();
    for n in (101..141).step_by(2) {
        let id = format!("mysql/b{n}");
        let (log, store) = node(&bucket, options.clone()).await;
        log.branch("mysql/a", &id, tenant_log::At::Now, DAY).await.unwrap();
        let db = store.open(&id).await.unwrap();
        // The rows from there on are in memory, those before it aren't.
        begin(&db).get(&key(n + 1)).await.unwrap().unwrap();
        bucket.faults.lock().latency = MS * 100;
        let (one, two) = (begin(&db), begin(&db));
        let reads = async {
            let first = one.get_locked(&index(), &key(n), LockMode::Exclusive, OnLocked::Wait).await.unwrap();
            sleep(MS * 1000).await;
            let second = one.get_locked(&index(), &key(n), LockMode::Exclusive, OnLocked::Wait).await.unwrap();
            if first != second {
                phantoms.push(n);
            }
            drop(one);
        };
        let writes = async {
            sleep(MS * 50).await;
            insert(&two, n, "phantom").await.unwrap();
            sleep(MS * 200).await;
            two.commit().await.unwrap();
        };
        tokio::join!(reads, writes);
        bucket.faults.lock().latency = Duration::ZERO;
    }
    assert!(phantoms.is_empty(), "not there, locked, and there: {phantoms:?}");
}

/// Both wait for one lock and get it; one of them then closes a circle with who waits behind.
#[tokio::test]
async fn a_circle_through_a_lock_granted_meanwhile_is_found() {
    let (_b, _s, db) = database(StoreOptions::default()).await;
    load(&db, 1, 0..5).await;
    let lock = async |tx: &Tx, n: u32, mode| tx.get_locked(&index(), &key(n), mode, OnLocked::Wait).await;
    let holder = begin(&db);
    lock(&holder, 1, LockMode::Exclusive).await.unwrap();
    let (a, b, t) = (Arc::new(begin(&db)), Arc::new(begin(&db)), Arc::new(begin(&db)));
    lock(&t, 2, LockMode::Exclusive).await.unwrap();
    let mut waits = Vec::new();
    for (tx, mode) in [(&a, LockMode::Shared), (&b, LockMode::Shared), (&t, LockMode::Exclusive)] {
        let tx = tx.clone();
        waits.push(tokio::spawn(async move { tx.get_locked(&index(), &key(1), mode, OnLocked::Wait).await.map(drop) }));
        sleep(MS * 20).await;
    }
    holder.commit().await.unwrap();
    let t_waits = waits.pop().unwrap();
    for w in waits {
        w.await.unwrap().unwrap();
    }
    // `a` waits for `t`, and `t` for `a` and `b`.
    let a_waits = tokio::spawn(async move { a.get_locked(&index(), &key(2), LockMode::Exclusive, OnLocked::Wait).await.map(drop) });
    let one_loses = async {
        tokio::select! {
            r = a_waits => r.unwrap(),
            r = t_waits => r.unwrap(),
        }
    };
    let r = timeout(Duration::from_secs(2), one_loses).await;
    assert!(matches!(r, Ok(Err(Error::Deadlock))), "nobody was told of the deadlock: {r:?}");
}

/// SELECT … FOR UPDATE finds nothing, another inserts and waits, and the first one inserts.
#[tokio::test]
async fn an_insert_into_the_own_gap_is_no_deadlock() {
    let (_b, _s, db) = database(StoreOptions::default()).await;
    let one = begin(&db);
    assert_eq!(one.get_locked(&index(), &key(5), LockMode::Exclusive, OnLocked::Wait).await.unwrap(), None);
    let two = begin(&db);
    let waits = tokio::spawn(async move { insert(&two, 5, "two").await });
    sleep(MS * 20).await;
    let r = insert(&one, 5, "one").await;
    assert!(matches!(r, Ok(Inserted::Yes)), "{r:?}");
    one.commit().await.unwrap();
    assert_eq!(waits.await.unwrap().unwrap(), Inserted::Duplicate("one".into()));
}

#[tokio::test]
async fn gap_locks_count_too() {
    let (_b, _s, db) = database(StoreOptions { lock_bytes: 20_000, ..Default::default() }).await;
    let tx = begin(&db);
    for n in 0..5000 {
        tx.load(key(n * 2), Some("row".into())).await.unwrap();
    }
    tx.commit().await.unwrap();
    let tx = begin(&db);
    let mut refused = false;
    for n in 0..5000 {
        refused |= tx.get_locked(&index(), &key(n * 2 + 1), LockMode::Exclusive, OnLocked::Wait).await.is_err();
    }
    assert!(refused, "5,000 gaps are locked in 20 KB");
}

#[tokio::test]
async fn a_database_somebody_watches_closes() {
    let (_b, _s, db) = database(StoreOptions::default()).await;
    let watched = db.clone();
    let watch = tokio::spawn(async move { watched.gone().await });
    sleep(MS * 20).await;
    let r = timeout(Duration::from_secs(3), db.close()).await;
    assert!(r.is_ok(), "close waits for gone(), which waits for close");
    timeout(Duration::from_secs(3), watch).await.unwrap().unwrap();
}

/// An old handle that is closed late takes the new one off the store's list.
#[tokio::test]
async fn an_old_handle_does_not_hide_the_new_one() {
    let (_b, store, old) = database(StoreOptions { tx_idle: MS * 100, ..Default::default() }).await;
    load(&old, 1, 0..3).await;
    let new = store.open("mysql/a").await.unwrap();
    assert!(old.close().await.is_err());
    assert_eq!(store.stats().open_databases, 1);
    let tx = begin(&new);
    tx.update(key(1), "forgotten".into()).await.unwrap();
    sleep(MS * 1000).await;
    assert!(matches!(tx.get(&key(1)).await, Err(Error::Ended(_))), "an idle transaction holds its locks for ever");
}

/// "What it answered may come from a commit that isn't stored yet": also when it was "nothing".
#[tokio::test]
async fn a_locking_read_that_found_nothing_waits_for_the_deletion() {
    let (bucket, _s, db) = database(StoreOptions::default()).await;
    load(&db, 1, 0..3).await;
    let one = begin(&db);
    one.delete(key(1)).await.unwrap();
    bucket.hold(Some("dblog/"));
    let stores = tokio::spawn(one.commit());
    sleep(MS * 20).await;
    let two = begin(&db);
    assert_eq!(two.get_locked(&index(), &key(1), LockMode::Shared, OnLocked::Wait).await.unwrap(), None);
    let r = timeout(MS * 200, two.commit()).await;
    bucket.hold(None);
    stores.await.unwrap().unwrap();
    assert!(r.is_err(), "it was told the row is gone before that was stored");
}

/// This one holds: a damaged or shortened object is an error, never another answer or a panic.
#[tokio::test]
async fn a_damaged_object_is_an_error() {
    let options = StoreOptions { block_bytes: 1024, large_value: 500, ..Default::default() };
    let (bucket, store, db) = database(options.clone()).await;
    let tx = begin(&db);
    for n in 0..600 {
        tx.load(key(n), Some(noise(n, if n % 50 == 0 { 900 } else { 60 }))).await.unwrap();
    }
    tx.commit().await.unwrap();
    let want = all(&begin(&db)).await;
    db.flush().await.unwrap();
    db.close().await.unwrap();
    drop((db, store));
    let objects = bucket.objects();
    let keys: Vec<String> = objects.list("dblog/t/mysql/a/o/").await.unwrap().into_iter().map(|o| o.0).collect();
    assert!(keys.len() >= 2, "a table and its large values: {keys:?}");
    let (_, store) = node(&bucket, StoreOptions { cache_bytes: 0, ..options }).await;
    let db = store.open("mysql/a").await.unwrap();
    let (mut errors, mut same) = (0, 0);
    for k in &keys {
        let good = objects.get(k).await.unwrap().unwrap();
        for i in 0..200usize {
            let at = i * good.len() / 200;
            let mut bad = good.to_vec();
            if i % 4 == 0 { bad.truncate(at) } else { bad[at] ^= 1 << (i % 8) }
            objects.put(k, bad.into()).await.unwrap();
            match try_rows(&begin(&db), index().into(), ScanOptions::default()).await {
                Ok(got) => {
                    assert_eq!(got, want);
                    same += 1;
                }
                Err(_) => errors += 1,
            }
        }
        objects.put(k, good).await.unwrap();
    }
    assert!(errors > 200, "{errors} errors, {same} answers");
    eprintln!("{errors} errors, {same} right answers");
}
