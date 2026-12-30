//! What a database costs awake and asleep, and what survives.

mod common;
use budget::{Budget, Share, Who};
use common::*;
use kv_store::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::{Relaxed, SeqCst}};
use std::time::Duration;
use tenant_log::{Log, LogConfig};
use tokio::time::Instant;

fn begin(db: &Db) -> Tx {
    db.begin(TxOptions::default()).unwrap()
}

/// `n` rows of about 100 bytes that don't pack well, in transactions of 1,000.
async fn fill(db: &Db, n: u32) {
    for from in (0..n).step_by(1000) {
        let tx = begin(db);
        for i in from..(from + 1000).min(n) {
            tx.load(key(i), Some(noise(i, 100))).await.unwrap();
        }
        tx.commit().await.unwrap();
    }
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

/// The clock only moves by the requests to storage that wait for each other.
#[tokio::test(start_paused = true)]
async fn a_sleeping_database_answers_after_three_round_trips() {
    let trip = Duration::from_millis(100);
    for (rows, options) in [(10, StoreOptions::default()), (60_000, StoreOptions { table_bytes: 1 << 20, ..Default::default() })] {
        let (bucket, store, db) = database(options.clone()).await;
        fill(&db, rows).await;
        db.close().await.unwrap();
        drop((db, store));
        let (_, store) = node(&bucket, options).await;
        bucket.faults.lock().latency = trip;
        let began = Instant::now();
        let db = store.open("mysql/a").await.unwrap();
        assert_eq!(begin(&db).get(&key(7)).await.unwrap(), Some(noise(7, 100)));
        let trips = began.elapsed().as_millis() / trip.as_millis();
        assert!(trips <= 3, "{trips} round trips with {rows} rows");
        // A second row, and a row that isn't there, are one more at most.
        let began = Instant::now();
        begin(&db).get(&key(rows / 2)).await.unwrap().unwrap();
        begin(&db).get(&key(rows + 1)).await.unwrap();
        assert!(began.elapsed() <= trip, "{:?}", began.elapsed());
    }
}

#[tokio::test]
async fn an_idle_node_has_nothing_and_asks_for_nothing() {
    let bucket = Bucket::new(1, Faults::default());
    let (log, store) = node(&bucket, StoreOptions::default()).await;
    for n in 0..300 {
        let id = format!("mysql/{n}");
        store.create(&id, DAY).await.unwrap();
        let db = store.open(&id).await.unwrap();
        let tx = begin(&db);
        insert(&tx, 1, "a").await.unwrap();
        tx.commit().await.unwrap();
        assert!(matches!(db.close().await, Ok(())));
    }
    let s = store.stats();
    assert_eq!((s.open_databases, s.unflushed_bytes, s.cache.memory_bytes), (0, 0, 0));
    let before = log.stats();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(log.stats(), before);
}

#[tokio::test]
async fn an_awake_database_that_does_nothing_asks_for_nothing() {
    let bucket = Bucket::new(1, Faults::default());
    let (log, store) = node(&bucket, StoreOptions::default()).await;
    store.create("mysql/a", DAY).await.unwrap();
    let db = store.open("mysql/a").await.unwrap();
    fill(&db, 100).await;
    let before = log.stats();
    let tx = begin(&db);
    tx.get(&key(1)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(log.stats(), before);
}

#[tokio::test]
async fn counters_are_never_rolled_back() {
    let (bucket, store, db) = database(StoreOptions::default()).await;
    let c = db.counter(7).await.unwrap();
    assert_eq!(c.next(), 1);
    assert_eq!(c.take(3, 1, 1, u64::MAX), Some(1));
    let tx = begin(&db);
    insert(&tx, 1, "a").await.unwrap();
    tx.rollback().await.unwrap();
    c.at_least(9);
    assert_eq!(c.take(1, 1, 1, u64::MAX), Some(10));
    // Only up to what the column holds.
    assert_eq!(c.take(2, 1, 1, 11), None);
    assert_eq!(c.take(1, 1, 1, 11), Some(11));
    // Every tenth, from the third.
    assert_eq!(c.take(2, 10, 3, u64::MAX), Some(13));
    assert_eq!(c.next(), 33);
    // Any commit keeps them; then a crash.
    let tx = begin(&db);
    insert(&tx, 1, "a").await.unwrap();
    tx.commit().await.unwrap();
    drop((c, db, store));
    let (_, store) = node(&bucket, StoreOptions::default()).await;
    let db = store.open("mysql/a").await.unwrap();
    let c = db.counter(7).await.unwrap();
    assert_eq!(c.next(), 33);
    // Without a commit, closing does.
    c.take(1, 1, 1, u64::MAX);
    db.close().await.unwrap();
    let db = store.open("mysql/a").await.unwrap();
    assert_eq!(db.counter(7).await.unwrap().next(), 34);
}

#[tokio::test]
async fn a_transaction_nobody_uses_ends() {
    let (_b, _s, db) = database(StoreOptions { tx_idle: Duration::from_millis(100), ..Default::default() }).await;
    let tx = begin(&db);
    insert(&tx, 1, "a").await.unwrap();
    assert!(matches!(db.close().await, Err(Error::Busy(1))));
    // Another waits for it, which isn't being idle.
    let other = begin(&db);
    assert_eq!(insert(&other, 1, "b").await.unwrap(), Inserted::Yes);
    assert!(matches!(tx.get(&key(1)).await, Err(Error::Ended(_))));
    assert!(matches!(tx.commit().await, Err(Error::Ended(_))));
    other.commit().await.unwrap();
    assert_eq!(all(&begin(&db)).await, [(key(1), "b".into())]);
}

/// A statement may take longer than the limit without asking the store anything (SLEEP, a client that
/// reads slowly), or wait for a lock: the time starts when it's over.
#[tokio::test(start_paused = true)]
async fn a_transaction_in_use_is_not_idle() {
    let (_b, _s, db) = database(StoreOptions::default()).await;
    let pass = async |minutes: u64| tokio::time::sleep(Duration::from_secs(minutes * 60)).await;
    let tx = begin(&db);
    insert(&tx, 1, "a").await.unwrap();
    let (statement, nested) = (tx.in_use().unwrap(), tx.in_use().unwrap());
    pass(30).await;
    drop(nested);
    pass(30).await;
    // A wait for a lock is use too.
    let other = db.begin(TxOptions { lock_wait: Duration::from_secs(86_400), ..Default::default() }).unwrap();
    let waits = tokio::spawn(async move { insert(&other, 1, "b").await.map(|_| other) });
    pass(30).await;
    assert!(!waits.is_finished());
    drop(statement);
    // It has only just ended.
    pass(5).await;
    assert_eq!(tx.get(&key(1)).await.unwrap(), Some("a".into()));
    pass(30).await;
    assert!(matches!(tx.in_use(), Err(Error::Ended(_))));
    waits.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_database_taken_over_is_gone_here() {
    let (bucket, _store, db) = database(StoreOptions::default()).await;
    fill(&db, 10).await;
    let (_, there) = node(&bucket, StoreOptions::default()).await;
    let new = there.open("mysql/a").await.unwrap();
    // Whoever writes first has it.
    fill(&new, 11).await;
    let tx = begin(&db);
    insert(&tx, 100, "lost").await.unwrap();
    assert!(matches!(tx.commit().await, Err(Error::Gone(_))));
    tokio::time::timeout(Duration::from_secs(5), db.gone()).await.unwrap();
    assert!(matches!(db.begin(TxOptions::default()), Err(Error::Gone(_))));
    assert_eq!(all(&begin(&new)).await.len(), 11);
}

/// What most databases do most of the time.
#[tokio::test]
async fn a_wake_writes_once_for_a_commit_and_never_for_reads() {
    let (bucket, _store, db) = database(StoreOptions::default()).await;
    db.close().await.unwrap();
    let (log, store) = node(&bucket, StoreOptions::default()).await;
    for i in 1..=5u32 {
        let before = log.stats();
        let db = store.open("mysql/a").await.unwrap();
        assert_eq!(all(&begin(&db)).await.len(), i as usize - 1);
        let tx = begin(&db);
        insert(&tx, i, "a").await.unwrap();
        tx.commit().await.unwrap();
        db.close().await.unwrap();
        let now = log.stats();
        assert_eq!((now.puts - before.puts, now.gets - before.gets), (1, 1), "wake {i}");
    }
    let before = log.stats();
    let db = store.open("mysql/a").await.unwrap();
    assert_eq!(all(&begin(&db)).await.len(), 5);
    db.close().await.unwrap();
    let now = log.stats();
    assert_eq!((now.puts - before.puts, now.gets - before.gets), (0, 1));
}

/// 5 MB of changes with 256 KB of memory: undone in part, seen by itself, locked for others, and
/// there after a crash.
#[tokio::test(flavor = "multi_thread")]
async fn a_transaction_larger_than_memory() {
    let dir = tempfile::tempdir().unwrap();
    let options = StoreOptions { tx_memory: 256 << 10, spill_dir: Some(dir.path().into()), ..Default::default() };
    let (bucket, store, db) = database(options.clone()).await;
    fill(&db, 1000).await;
    let tx = begin(&db);
    let n = 40_000;
    for i in 0..n / 2 {
        if i < 1000 { tx.update(key(i), noise(i + 1, 100)).await.unwrap() } else { drop(insert(&tx, i, noise(i + 1, 100)).await.unwrap()) }
    }
    let half = tx.savepoint();
    for i in n / 2..n {
        insert(&tx, i, noise(i, 100)).await.unwrap();
    }
    tx.update(key(5), "undone".into()).await.unwrap();
    assert_eq!(all(&tx).await.len(), n as usize);
    tx.rollback_to(half).unwrap();
    assert_eq!(tx.get(&key(5)).await.unwrap(), Some(noise(6, 100)));
    assert_eq!(all(&tx).await.len(), n as usize / 2);
    // Others wait for its rows, on disk or not, and see nothing of it.
    let other = db.begin(TxOptions { lock_wait: Duration::from_millis(20), ..Default::default() }).unwrap();
    for i in [3, 1500, n / 2 - 1] {
        assert!(matches!(other.get_locked(&index(), &key(i), LockMode::Shared, OnLocked::NoWait).await, Err(Error::NoWait)), "{i}");
        assert!(matches!(insert(&other, i, "x").await, Err(Error::LockWaitTimeout)), "{i}");
    }
    let mut scan = other
        .scan_locked(LockScan { index: index(), range: KeyRange::new(key(990), key(5000)), direction: Direction::Forward, mode: LockMode::Shared, on_locked: OnLocked::SkipLocked, semi_consistent: false })
        .unwrap();
    assert_eq!(scan.next().await.unwrap(), None);
    drop(scan);
    assert_eq!(all(&other).await.len(), 1000);
    other.rollback().await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "files are left");
    drop((db, store));
    let (_, store) = node(&bucket, options).await;
    let rows = all(&begin(&store.open("mysql/a").await.unwrap())).await;
    assert_eq!(rows.len(), n as usize / 2);
    assert!(rows.iter().enumerate().all(|(i, r)| *r == (key(i as u32), noise(i as u32 + 1, 100))));
}

/// Its commit in the log only names its tables: they stay as long as a restore may need them, also
/// when they were merged into others long ago and the garbage was collected.
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_to_just_after_a_large_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let bucket = Bucket::new(1, Faults::default());
    let log = Log::start("n", bucket.objects(), LogConfig { quarantine: Duration::ZERO, ..common::bucket::quick() }).await.unwrap();
    let options = StoreOptions { tx_memory: 64 << 10, spill_dir: Some(dir.path().into()), table_bytes: 64 << 10, memtable_bytes: 128 << 10, large_value: 2000, ..Default::default() };
    let store = Store::new(log.clone(), options).unwrap();
    store.create("mysql/a", DAY).await.unwrap();
    let db = store.open("mysql/a").await.unwrap();
    fill(&db, 100).await;
    db.flush().await.unwrap();
    let small = begin(&db);
    small.load(key(1), Some("small".into())).await.unwrap();
    small.commit().await.unwrap();
    let large = begin(&db);
    for i in 0..3000 {
        large.load(key(i), Some(noise(i + 7, if i % 500 == 0 { 3000 } else { 150 }))).await.unwrap();
    }
    let version = large.commit().await.unwrap();
    let then = all(&begin(&db)).await;
    assert_eq!(then.len(), 3000);
    // Everything is written again, several times.
    for _ in 0..6 {
        fill(&db, 3000).await;
        db.flush().await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    db.close().await.unwrap();
    let mut gone = 0;
    for _ in 0..3 {
        gone += log.collect_garbage().await.unwrap().gone;
    }
    assert!(gone > 0, "nothing was garbage");
    log.branch("mysql/a", "mysql/then", tenant_log::At::Lsn(version), DAY).await.unwrap();
    let was = store.open("mysql/then").await.unwrap();
    assert_eq!(all(&begin(&was)).await, then);
    // The branch goes on, and doesn't need the log's commit any more after its own flush.
    fill(&was, 10).await;
    was.close().await.unwrap();
    assert_eq!(all(&begin(&store.open("mysql/then").await.unwrap())).await.len(), 3000);
}

#[tokio::test]
async fn a_transaction_that_may_not_spill_is_refused() {
    let (_b, _s, db) = database(StoreOptions { tx_memory: 10 << 10, ..Default::default() }).await;
    let tx = begin(&db);
    let mut n = 0;
    let e = loop {
        match insert(&tx, n, noise(n, 1000)).await {
            Ok(_) => n += 1,
            Err(e) => break e,
        }
    };
    assert!(matches!(e, Error::TooLarge(_)), "{e}");
    tx.rollback().await.unwrap();
    assert_eq!(all(&begin(&db)).await, []);
}

#[tokio::test]
async fn what_a_transaction_did_is_told_once_as_it_ends() {
    let (_b, _s, db) = database(StoreOptions::default()).await;
    let told = std::sync::Arc::new(std::sync::Mutex::new(Used::default()));
    let to = told.clone();
    db.meter(move |u| {
        let mut t = to.lock().unwrap();
        *t = Used { rows_read: t.rows_read + u.rows_read, rows_written: t.rows_written + u.rows_written, commits: t.commits + u.commits };
    });
    let so_far = || std::mem::take(&mut *told.lock().unwrap());
    let tx = begin(&db);
    for n in 0..5 {
        insert(&tx, n, noise(n, 10)).await.unwrap();
    }
    assert_eq!(so_far(), Used::default(), "it goes on");
    tx.commit().await.unwrap();
    assert_eq!(so_far(), Used { rows_read: 0, rows_written: 5, commits: 1 });
    let tx = begin(&db);
    assert_eq!(all(&tx).await.len(), 5);
    drop(tx);
    assert_eq!(so_far(), Used { rows_read: 5, ..Default::default() });
    let tx = begin(&db);
    insert(&tx, 9, noise(9, 10)).await.unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(so_far(), Used { rows_written: 1, ..Default::default() }, "work that is taken back was done");
}

#[tokio::test]
async fn large_values_are_read_only_when_asked_for() {
    let (bucket, store, db) = database(StoreOptions::default()).await;
    let tx = begin(&db);
    for i in 0..20 {
        insert(&tx, i, noise(i, 200_000)).await.unwrap();
    }
    tx.commit().await.unwrap();
    db.close().await.unwrap();
    drop((db, store));
    let (log, store) = node(&bucket, StoreOptions::default()).await;
    let db = store.open("mysql/a").await.unwrap();
    let tx = begin(&db);
    assert_eq!(rows(&tx, index().into(), ScanOptions { keys_only: true, ..Default::default() }).await.len(), 20);
    assert!(log.stats().bytes_got < 50_000, "{:?}", log.stats());
    assert_eq!(tx.get(&key(3)).await.unwrap(), Some(noise(3, 200_000)));
    assert_eq!(all(&tx).await[19].1, noise(19, 200_000));
}

#[tokio::test]
async fn an_estimate_is_near_the_truth_and_reads_no_rows() {
    let options = StoreOptions { table_bytes: 1 << 20, ..Default::default() };
    let (bucket, store, db) = database(options.clone()).await;
    fill(&db, 50_000).await;
    db.close().await.unwrap();
    drop((db, store));
    let (log, store) = node(&bucket, options).await;
    let db = store.open("mysql/a").await.unwrap();
    for (from, to) in [(0, 50_000), (10_000, 20_000), (49_000, 60_000)] {
        let e = db.estimate(&KeyRange::new(key(from), key(to))).await.unwrap();
        let truth = f64::from(to.min(50_000) - from);
        assert!((e.rows as f64 / truth - 1.0).abs() < 0.3, "{from}..{to}: {e:?}");
    }
    assert!(log.stats().bytes_got < 1 << 20, "{:?}", log.stats());
}

/// Old versions, deleted rows and dropped tables don't stay.
#[tokio::test(flavor = "multi_thread")]
async fn what_nobody_can_see_goes() {
    let options = StoreOptions { memtable_bytes: 256 << 10, table_bytes: 128 << 10, ..Default::default() };
    let (_b, _s, db) = database(options).await;
    // A reader keeps what it began with.
    fill(&db, 2000).await;
    let old = begin(&db);
    let before = all(&old).await;
    for _ in 0..10 {
        fill(&db, 2000).await;
    }
    let tx = begin(&db);
    for i in 0..2000 {
        tx.delete(key(i)).await.unwrap();
    }
    tx.commit().await.unwrap();
    db.flush().await.unwrap();
    assert_eq!(all(&old).await, before);
    assert_eq!(all(&begin(&db)).await, []);
    drop(old);
    let tx = begin(&db);
    tx.drop_range(&index()).unwrap();
    tx.load(vec![2, 1].into(), Some("next".into())).await.unwrap();
    tx.commit().await.unwrap();
    db.flush().await.unwrap();
    // Merging goes on in the background.
    let gone = async {
        while db.estimate(&KeyRange::new(vec![1], vec![2])).await.unwrap().rows > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), gone).await.unwrap();
    assert_eq!(begin(&db).get(&[2, 1]).await.unwrap(), Some("next".into()));
}

/// A dropped table's rows lie in one table with its neighbours'.
#[tokio::test]
async fn a_drop_between_neighbours_is_carried_out_once() {
    let bucket = Bucket::new(1, Faults::default());
    let (log, store) = node(&bucket, StoreOptions::default()).await;
    store.create("mysql/a", DAY).await.unwrap();
    let db = store.open("mysql/a").await.unwrap();
    let tx = begin(&db);
    for index in 1..=3u8 {
        for i in 0..1000u32 {
            tx.load([&[index][..], &i.to_be_bytes()].concat().into(), Some(noise(i, 100))).await.unwrap();
        }
    }
    tx.commit().await.unwrap();
    db.flush().await.unwrap();
    let tx = begin(&db);
    tx.drop_range(&Span::prefix(vec![2])).unwrap();
    tx.commit().await.unwrap();
    db.flush().await.unwrap();
    let quiet = async {
        loop {
            let before = log.stats();
            tokio::time::sleep(Duration::from_millis(500)).await;
            if log.stats() == before {
                return before;
            }
        }
    };
    let used = tokio::time::timeout(Duration::from_secs(20), quiet).await.expect("it goes on and on");
    assert!(used.puts < 20, "{used:?}");
    let left = rows(&begin(&db), KeyRange::new(vec![1], vec![4]), ScanOptions::default()).await;
    assert_eq!((left.len(), left.iter().any(|r| r.0[0] == 2)), (2000, false));
}

/// A dropped table goes from storage also if nothing is ever written after it: while the database is
/// awake, or at its next wake. Then waking writes nothing again.
#[tokio::test]
async fn what_was_dropped_goes_though_nothing_follows() {
    // (rows of a neighbour in the same table, somebody still reads from before the drop, closed at once)
    for (neighbours, reads, hurry) in [(0u32, false, true), (0, false, false), (0, true, false), (10, false, true), (10, false, false), (10, true, false)] {
        let what = format!("neighbours {neighbours}, reads {reads}, hurry {hurry}");
        let bucket = Bucket::new(1, Faults::default());
        let (log, store) = node(&bucket, StoreOptions::default()).await;
        store.create("mysql/a", Duration::ZERO).await.unwrap();
        let mut db = store.open("mysql/a").await.unwrap();
        let tx = begin(&db);
        for (index, n) in [(1u8, neighbours), (2, 5000)] {
            for i in 0..n {
                tx.load([&[index][..], &i.to_be_bytes()].concat().into(), Some(noise(i, 100))).await.unwrap();
            }
        }
        tx.commit().await.unwrap();
        db.flush().await.unwrap();
        let reader = begin(&db);
        let mut c = reads.then(|| reader.scan(Span::prefix(vec![2]).into(), ScanOptions::default()).unwrap());
        let tx = begin(&db);
        tx.drop_range(&Span::prefix(vec![2])).unwrap();
        tx.commit().await.unwrap();
        if let Some(c) = &mut c {
            // Longer than any flush: what it reads stays.
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert!(!c.next_batch().await.unwrap().is_empty(), "{what}");
        }
        drop(c);
        reader.rollback().await.unwrap();
        if !hurry {
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        for wake in 0..5 {
            db.close().await.unwrap();
            if wake > 1 {
                let before = log.stats().puts;
                store.open("mysql/a").await.unwrap().close().await.unwrap();
                assert_eq!(log.stats().puts, before, "it writes at every wake: {what}");
            }
            db = store.open("mysql/a").await.unwrap();
            assert_eq!(all(&begin(&db)).await.len(), neighbours as usize, "{what}");
        }
        for _ in 0..3 {
            log.collect_garbage().await.unwrap();
        }
        let stored = log.stored_bytes("mysql/a").await.unwrap().0;
        assert!(stored < 20_000, "{stored} bytes are left of 500,000: {what}");
    }
}

/// A neighbour's hung upload has all the memory to write tables with, just when a database has to go to another
/// node. It goes without writing them: nothing is lost, the next wake writes them once, and after that waking
/// to read writes nothing.
#[tokio::test(start_paused = true)]
async fn a_close_doesnt_wait_for_a_neighbours_upload() {
    let bucket = Bucket::new(1, Faults::default());
    // (Any flush takes all of its part.)
    let (log, store) = node(&bucket, StoreOptions { work_bytes: 64 << 10, ..Default::default() }).await;
    let mut dbs = Vec::new();
    for id in ["mysql/stuck", "mysql/well"] {
        store.create(id, DAY).await.unwrap();
        let db = store.open(id).await.unwrap();
        fill(&db, 3000).await;
        dbs.push(db);
    }
    let (well, stuck) = (dbs.pop().unwrap(), dbs.pop().unwrap());
    bucket.hold(Some("mysql/stuck"));
    tokio::spawn(async move { stuck.flush().await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let began = Instant::now();
    well.close().await.unwrap();
    assert!(began.elapsed() < Duration::from_secs(4), "{:?}", began.elapsed());
    bucket.hold(None);
    tokio::time::sleep(Duration::from_secs(60)).await;
    let mut puts = Vec::new();
    for _ in 0..3 {
        let before = log.stats().puts;
        let db = store.open("mysql/well").await.unwrap();
        assert_eq!(all(&begin(&db)).await.len(), 3000);
        db.close().await.unwrap();
        puts.push(log.stats().puts - before);
    }
    assert!(puts[0] > 0 && puts[1..] == [0, 0], "writes of three wakes that only read: {puts:?}");
}

/// How large an open database is: right after a commit, once it's in tables, and after a drop, near what is stored
/// in the end; and nobody has to be asked.
#[tokio::test]
async fn an_open_database_knows_its_size() {
    let bucket = Bucket::new(1, Faults::default());
    let (log, store) = node(&bucket, StoreOptions::default()).await;
    store.create("mysql/a", Duration::ZERO).await.unwrap();
    let db = store.open("mysql/a").await.unwrap();
    assert_eq!(db.size_now(), 0);
    // 500 KB in small rows, and 400 KB in large values.
    fill(&db, 5000).await;
    let tx = begin(&db);
    for n in 0..4 {
        tx.load(key(100_000 + n), Some(noise(n, 100_000))).await.unwrap();
    }
    tx.commit().await.unwrap();
    let gets = log.stats();
    let near = |n: u64| (850_000..1_050_000).contains(&n);
    assert!(near(db.size_now()), "in memory: {}", db.size_now());
    // Another table that is dropped before it was ever written out.
    let tx = begin(&db);
    for n in 0..1000u32 {
        tx.load([&[2u8][..], &n.to_be_bytes()].concat().into(), Some(noise(n, 1000))).await.unwrap();
    }
    tx.commit().await.unwrap();
    assert!(db.size_now() > 1_800_000, "with it: {}", db.size_now());
    let tx = begin(&db);
    tx.drop_range(&Span::prefix(vec![2])).unwrap();
    tx.commit().await.unwrap();
    assert!(near(db.size_now()), "without it: {}", db.size_now());
    db.flush().await.unwrap();
    assert!(near(db.size_now()), "in tables: {}", db.size_now());
    assert_eq!(log.stats().gets, gets.gets);
    db.close().await.unwrap();
    let stored = log.stored_bytes("mysql/a").await.unwrap().0;
    let db = store.open("mysql/a").await.unwrap();
    assert!(db.size_now().abs_diff(stored) < 50_000, "{} now, {stored} stored", db.size_now());
    let tx = begin(&db);
    tx.drop_range(&index()).unwrap();
    tx.commit().await.unwrap();
    assert!(db.size_now() < 20_000, "after a drop: {}", db.size_now());
}

/// A dropped table's counter goes with it, whoever still counts on; and it stays if that was undone.
#[tokio::test]
async fn a_dropped_tables_counter_goes() {
    let (_b, store, db) = database(StoreOptions::default()).await;
    let (a, b) = (db.counter(7).await.unwrap(), db.counter(8).await.unwrap());
    a.take(10, 1, 1, u64::MAX).unwrap();
    b.take(20, 1, 1, u64::MAX).unwrap();
    let tx = begin(&db);
    insert(&tx, 1, "x").await.unwrap();
    tx.commit().await.unwrap();
    let tx = begin(&db);
    let before = tx.savepoint();
    tx.drop_counter(8).await.unwrap();
    tx.rollback_to(before).unwrap();
    // Not stored yet when its table goes.
    a.take(1, 1, 1, u64::MAX).unwrap();
    tx.drop_counter(7).await.unwrap();
    tx.commit().await.unwrap();
    a.take(1, 1, 1, u64::MAX).unwrap();
    b.take(1, 1, 1, u64::MAX).unwrap();
    let tx = begin(&db);
    insert(&tx, 2, "y").await.unwrap();
    tx.commit().await.unwrap();
    db.close().await.unwrap();
    let db = store.open("mysql/a").await.unwrap();
    assert_eq!((db.counter(7).await.unwrap().next(), db.counter(8).await.unwrap().next()), (1, 22));
}

#[tokio::test]
async fn a_flush_that_fails_is_done_later() {
    let (bucket, store, db) = database(StoreOptions::default()).await;
    fill(&db, 2000).await;
    bucket.faults.lock().refused = 1.0;
    assert!(db.flush().await.is_err());
    assert_eq!(all(&begin(&db)).await.len(), 2000);
    bucket.faults.lock().refused = 0.0;
    fill(&db, 3000).await;
    db.close().await.unwrap();
    drop(db);
    assert_eq!(all(&begin(&store.open("mysql/a").await.unwrap())).await.len(), 3000);
}

#[tokio::test]
async fn table_locks_exclude_each_other_and_take_part_in_deadlocks() {
    use TableLock::*;
    let (_b, _s, db) = database(StoreOptions::default()).await;
    fill(&db, 3).await;
    // As in the manual's table: https://dev.mysql.com/doc/refman/8.4/en/innodb-locking.html
    let together = [(IntentionShared, IntentionShared), (IntentionShared, IntentionExclusive), (IntentionExclusive, IntentionExclusive), (IntentionShared, Shared), (Shared, Shared)];
    let modes = [IntentionShared, IntentionExclusive, Shared, Exclusive];
    for a in modes {
        for b in modes {
            let (one, two) = (begin(&db), begin(&db));
            one.lock_table(1, a, OnLocked::Wait).await.unwrap();
            let got = two.lock_table(1, b, OnLocked::NoWait).await.is_ok();
            assert_eq!(got, together.contains(&(a, b)) || together.contains(&(b, a)), "{a:?} and {b:?}");
            two.lock_table(2, b, OnLocked::NoWait).await.unwrap();
        }
    }
    let (one, two) = (begin(&db), begin(&db));
    one.lock_table(1, IntentionExclusive, OnLocked::Wait).await.unwrap();
    one.update(key(1), "one".into()).await.unwrap();
    two.lock_table(2, Exclusive, OnLocked::Wait).await.unwrap();
    let waits = async {
        // It has changed a row, the other one nothing: the other one loses.
        one.lock_table(2, IntentionExclusive, OnLocked::Wait).await.unwrap();
        one.commit().await.unwrap();
    };
    let closes = async {
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(matches!(two.update(key(1), "two".into()).await, Err(Error::Deadlock)));
        assert!(matches!(two.get(&key(1)).await, Err(Error::Deadlock)));
    };
    tokio::join!(waits, closes);
    assert_eq!(begin(&db).get(&key(1)).await.unwrap(), Some("one".into()));
}

/// INSERT says 1062, and the application looks for the row, maybe on another connection.
#[tokio::test]
async fn a_row_an_insert_failed_on_is_found() {
    let (bucket, _s, db) = database(StoreOptions::default()).await;
    bucket.hold(Some("dblog/"));
    let one = begin(&db);
    insert(&one, 1, "there").await.unwrap();
    let stores = tokio::spawn(one.commit());
    tokio::time::sleep(Duration::from_millis(20)).await;
    let two = begin(&db);
    assert_eq!(insert(&two, 1, "again").await.unwrap(), Inserted::Duplicate("there".into()));
    // It hears of it when it's sure.
    let told = tokio::spawn(two.rollback());
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!told.is_finished());
    // Meanwhile its lock is gone.
    let three = begin(&db);
    three.get_locked(&index(), &key(1), LockMode::Exclusive, OnLocked::NoWait).await.unwrap().unwrap();
    drop(three);
    bucket.hold(None);
    told.await.unwrap().unwrap();
    assert_eq!(begin(&db).get(&key(1)).await.unwrap(), Some("there".into()));
    stores.await.unwrap().unwrap();
}

/// ALTER TABLE that fails half way and starts over: what it wrote goes with the drop, in memory or
/// on disk, and what it writes after it stays.
#[tokio::test]
async fn a_drop_takes_the_transactions_own_rows_too() {
    let dir = tempfile::tempdir().unwrap();
    let (_b, _s, db) = database(StoreOptions { tx_memory: 20 << 10, spill_dir: Some(dir.path().into()), ..Default::default() }).await;
    for n in [10, 1000] {
        let tx = begin(&db);
        for i in 0..n {
            tx.load(key(i), Some(noise(i, 100))).await.unwrap();
        }
        tx.drop_range(&index()).unwrap();
        tx.load(key(5), Some("after".into())).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(all(&begin(&db)).await, [(key(5), "after".into())], "{n} rows");
    }
}

#[tokio::test]
async fn the_node_bounds_what_all_transactions_spill() {
    let dir = tempfile::tempdir().unwrap();
    let (_b, store, db) = database(StoreOptions { tx_memory: 20 << 10, spill_dir: Some(dir.path().into()), spill_bytes_all: 200 << 10, ..Default::default() }).await;
    let (one, two) = (begin(&db), begin(&db));
    let mut n = 0;
    let e = loop {
        let tx = if n % 2 == 0 { &one } else { &two };
        match tx.load(key(n), Some(noise(n, 500))).await {
            Ok(()) => n += 1,
            Err(e) => break e,
        }
        assert!(n < 2000);
    };
    assert!(matches!(e, Error::NoRoom), "{e}");
    assert!(store.stats().spilled_bytes < 300 << 10);
    drop((one, two));
    assert_eq!(store.stats().spilled_bytes, 0);
}

/// What was undone is no change, on disk or not: nothing is committed, and nothing written for it.
#[tokio::test]
async fn a_transaction_that_undid_everything_commits_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (_b, store, db) = database(StoreOptions { tx_memory: 20 << 10, spill_dir: Some(dir.path().into()), ..Default::default() }).await;
    let before = db.version();
    let tx = begin(&db);
    let start = tx.savepoint();
    for i in 0..200 {
        tx.load(key(i), Some(noise(i, 500))).await.unwrap();
    }
    assert!(tx.has_writes() && store.stats().spilled_bytes > 0);
    tx.rollback_to(start).unwrap();
    assert!(!tx.has_writes());
    assert_eq!(all(&tx).await, []);
    tx.commit().await.unwrap();
    assert_eq!((db.version(), store.stats().spilled_bytes), (before, 0));
    // One change after it is one.
    let tx = begin(&db);
    let start = tx.savepoint();
    tx.load(key(1), Some("undone".into())).await.unwrap();
    tx.rollback_to(start).unwrap();
    tx.load(key(2), Some("kept".into())).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(db.version(), before + 1);
    assert_eq!(all(&begin(&db)).await, [(key(2), "kept".into())]);
}

/// What open transactions keep is counted as they do it, their locks too: together they have what their
/// database may have. One that finds no room loses its statement and goes on.
#[tokio::test]
async fn open_transactions_share_their_databases_memory() {
    const MB: usize = 1 << 20;
    let dir = tempfile::tempdir().unwrap();
    for spills in [false, true] {
        let (_b, store, db) = database(StoreOptions { spill_dir: spills.then(|| dir.path().into()), ..Default::default() }).await;
        let all = Budget::new(Share { node: 64 * MB, owner: 8 * MB, database: 8 * MB });
        let of = all.clone();
        db.counts_in(move || of.nothing(&Who::new("a", "a")));
        let (mut open, mut refused) = (Vec::new(), 0);
        for t in 0..8 {
            let tx = begin(&db);
            for i in 0..30 {
                let before = tx.savepoint();
                match tx.insert(&index(), key(t * 100 + i), noise(i, 100_000), ROW).await {
                    Ok(_) => {}
                    Err(Error::NoMemory(_)) => {
                        refused += 1;
                        tx.rollback_to(before).unwrap();
                    }
                    Err(e) => panic!("{e}"),
                }
                assert!(all.held() <= 8 * MB);
            }
            open.push(tx);
        }
        // 24 MB of changes: without a disk most find no room, with one all do.
        assert_eq!((refused > 100, refused == 0, store.stats().spilled_bytes > 0), (!spills, spills, spills), "{refused} refused");
        assert!(all.held() > 0);
        let last = open.pop().unwrap();
        last.commit().await.unwrap();
        for tx in open {
            tx.rollback().await.unwrap();
        }
        assert_eq!(all.held(), 0);
        // Locks alone, of rows that are there. (Of others only the gap is locked, once.)
        let tx = begin(&db);
        for i in 0..2000 {
            tx.load(key(10_000 + i), Some(noise(i, 10))).await.unwrap();
        }
        tx.commit().await.unwrap();
        assert_eq!(all.held(), 0);
        let tx = begin(&db);
        for i in 0..2000 {
            tx.get_locked(&index(), &key(10_000 + i), LockMode::Exclusive, OnLocked::Wait).await.unwrap();
        }
        assert!((200_000..2 * MB).contains(&all.held()), "{}", all.held());
        drop(tx);
        assert_eq!(all.held(), 0);
    }
}

/// Storage takes tables slower than transactions come: they wait, and memory stays bounded.
#[tokio::test(start_paused = true)]
async fn writers_wait_when_the_node_is_behind() {
    let bucket = Bucket::new(1, Faults::default());
    let options = StoreOptions { memtable_bytes: 1 << 20, memtables_bytes: 300 << 10, ..Default::default() };
    let (_, store) = node(&bucket, options).await;
    bucket.faults.lock().speed = 400_000;
    let mut writers = Vec::new();
    for n in 0..6 {
        let id = format!("mysql/{n}");
        store.create(&id, DAY).await.unwrap();
        let db = store.open(&id).await.unwrap();
        writers.push(tokio::spawn(async move {
            for from in (0..3000).step_by(100) {
                let mut tx = begin(&db);
                for i in from..from + 100 {
                    tx.load(key(i), Some(noise(i, 100))).await.unwrap();
                }
                // (Refused after a while, it is made again: `unflushed.rs`.)
                while let Err(e) = tx.commit().await {
                    assert!(matches!(e, Error::NotCommitted(_)), "{e}");
                    tx = begin(&db);
                    for i in from..from + 100 {
                        tx.load(key(i), Some(noise(i, 100))).await.unwrap();
                    }
                }
            }
        }));
    }
    let mut most = 0;
    while writers.iter().any(|w| !w.is_finished()) {
        most = most.max(store.stats().unflushed_bytes);
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    for w in writers {
        w.await.unwrap();
    }
    // 4 MB were written.
    assert!(most <= 600 << 10, "{most} bytes");
}

/// The node merges one database at a time, and that one's upload hangs.
#[tokio::test(start_paused = true)]
async fn a_merge_that_hangs_gives_its_turn_away() {
    let bucket = Bucket::new(1, Faults::default());
    let (_, store) = node(&bucket, StoreOptions { merges: 1, ..Default::default() }).await;
    let mut dbs = Vec::new();
    for id in ["mysql/stuck", "mysql/well"] {
        store.create(id, DAY).await.unwrap();
        let db = store.open(id).await.unwrap();
        let tx = begin(&db);
        for index in 1..=3u8 {
            for i in 0..1000u32 {
                tx.load([&[index][..], &i.to_be_bytes()].concat().into(), Some(noise(i, 100))).await.unwrap();
            }
        }
        tx.commit().await.unwrap();
        db.flush().await.unwrap();
        dbs.push(db);
    }
    bucket.hold(Some("mysql/stuck/o/"));
    let dropped = Span::prefix(vec![2]);
    for db in &dbs {
        // The table has to be written again without the rows in its middle.
        let tx = begin(db);
        tx.drop_range(&dropped).unwrap();
        tx.commit().await.unwrap();
        db.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let rows = async |db: &Db| db.estimate(&dropped.clone().into()).await.unwrap().rows;
    tokio::time::sleep(Duration::from_secs(60)).await;
    // (At the edges of a range half a block is counted.)
    assert!(rows(&dbs[0]).await > 900, "its merge was to hang");
    assert!(rows(&dbs[1]).await < 200, "the other one waits for it");
    // It goes on when storage does.
    bucket.hold(None);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(rows(&dbs[0]).await < 200);
}

/// A scan reads for seconds; meanwhile a row is inserted into its range, committed, and moved out of
/// memory into a table. When it locks, it has to notice that commit all the same.
#[tokio::test(start_paused = true)]
async fn a_scan_notices_commits_that_are_in_tables_already() {
    let options = StoreOptions { block_bytes: 512, ..Default::default() };
    let (bucket, store, db) = database(options.clone()).await;
    let tx = begin(&db);
    for n in 0..400 {
        tx.load(key(n * 2), Some(noise(n, 100))).await.unwrap();
    }
    tx.commit().await.unwrap();
    // (Closing alone leaves so little in the log.)
    db.flush().await.unwrap();
    db.close().await.unwrap();
    drop((db, store));
    let mut waited = 0;
    for n in (101..141).step_by(2) {
        let id = format!("mysql/b{n}");
        let (log, store) = node(&bucket, options.clone()).await;
        log.branch("mysql/a", &id, tenant_log::At::Now, DAY).await.unwrap();
        let db = store.open(&id).await.unwrap();
        // The rows from there on are in memory; those before it, where the gap begins, may not be.
        begin(&db).get(&key(n + 1)).await.unwrap().unwrap();
        bucket.faults.lock().latency = Duration::from_secs(20);
        let one = std::sync::Arc::new(begin(&db));
        let reader = one.clone();
        let reads = tokio::spawn(async move { reader.get_locked(&index(), &key(n), LockMode::Exclusive, OnLocked::Wait).await.unwrap() });
        tokio::time::sleep(Duration::from_millis(10)).await;
        bucket.faults.lock().latency = Duration::ZERO;
        if reads.is_finished() {
            continue;
        }
        waited += 1;
        let two = begin(&db);
        insert(&two, n, "new").await.unwrap();
        two.commit().await.unwrap();
        db.flush().await.unwrap();
        assert!(!reads.is_finished());
        let first = reads.await.unwrap();
        let again = one.get_locked(&index(), &key(n), LockMode::Exclusive, OnLocked::Wait).await.unwrap();
        assert_eq!(first, again, "not there, locked, and there");
    }
    assert!(waited > 0, "nothing was read from storage");
}

/// Who waited for an insert that was undone holds the lock on a key without a row. Another one may
/// lock the gap that key is in, but not insert there before the first is through.
#[tokio::test]
async fn a_lock_on_a_row_that_never_was_keeps_others_out() {
    let (_b, _s, db) = database(StoreOptions::default()).await;
    fill(&db, 3).await;
    let undone = begin(&db);
    insert(&undone, 100, "undone").await.unwrap();
    let first = std::sync::Arc::new(begin(&db));
    let waits = tokio::spawn({
        let first = first.clone();
        async move { first.get_locked(&index(), &key(100), LockMode::Exclusive, OnLocked::Wait).await.unwrap() }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!waits.is_finished());
    undone.rollback().await.unwrap();
    assert_eq!(waits.await.unwrap(), None);
    let second = begin(&db);
    let scan = LockScan { index: index(), range: KeyRange::new(key(50), key(200)), direction: Direction::Forward, mode: LockMode::Exclusive, on_locked: OnLocked::Wait, semi_consistent: false };
    let mut c = second.scan_locked(scan).unwrap();
    assert!(c.next().await.unwrap().is_none());
    drop(c);
    let second = tokio::spawn(async move {
        insert(&second, 100, "second").await.unwrap();
        second.commit().await.unwrap();
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!second.is_finished(), "it inserted where another one has a lock");
    std::sync::Arc::into_inner(first).unwrap().rollback().await.unwrap();
    second.await.unwrap();
    assert!(begin(&db).get(&key(100)).await.unwrap().is_some());
}

#[tokio::test]
async fn long_keys_count_as_what_they_take() {
    let (_b, _s, db) = database(StoreOptions { lock_bytes: 1 << 20, ..Default::default() }).await;
    let tx = db.begin(TxOptions { isolation: Isolation::ReadCommitted, ..Default::default() }).unwrap();
    let long = |n: u32| [&key(n)[..], &[7; 3000]].concat().into();
    let mut n = 0;
    let e = loop {
        match tx.insert(&index(), long(n), "".into(), ROW).await {
            Ok(_) => n += 1,
            Err(e) => break e,
        }
    };
    assert!(matches!(e, Error::TooManyLocks), "{e}");
    assert!((250..400).contains(&n), "{n} locks of 3,000 bytes in a megabyte");
    // They are given back.
    tx.rollback().await.unwrap();
    let tx = begin(&db);
    assert_eq!(tx.insert(&index(), long(0), "".into(), ROW).await.unwrap(), Inserted::Yes);
}

/// KILL QUERY: a wait that is given up leaves the queue, and the transaction goes on.
#[tokio::test]
async fn a_statement_can_be_dropped_while_it_waits() {
    let (_b, _s, db) = database(StoreOptions::default()).await;
    fill(&db, 3).await;
    let (a, b, c) = (begin(&db), begin(&db), begin(&db));
    a.update(key(1), "a".into()).await.unwrap();
    b.update(key(2), "b".into()).await.unwrap();
    let start = b.statement();
    assert!(tokio::time::timeout(Duration::from_millis(20), b.update(key(1), "b".into())).await.is_err());
    b.rollback_to(start).unwrap();
    // `b` would be in `c`'s way otherwise.
    let done = AtomicBool::new(false);
    let waits = async {
        c.update(key(1), "c".into()).await.unwrap();
        done.store(true, Relaxed);
    };
    let ends = async {
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!done.load(Relaxed));
        a.commit().await.unwrap();
    };
    tokio::join!(waits, ends);
    b.commit().await.unwrap();
    c.commit().await.unwrap();
    assert_eq!(all(&begin(&db)).await.into_iter().map(|r| r.1).collect::<Vec<_>>(), [noise(0, 100), "c".into(), "b".into()]);
}

/// Damaged or missing files of the disk cache cost a request, not an answer.
#[tokio::test(flavor = "multi_thread")]
async fn the_disk_cache_saves_requests_and_is_not_trusted() {
    let dir = tempfile::tempdir().unwrap();
    let options = StoreOptions { cache_bytes: 0, disk_cache: Some((dir.path().into(), 64 << 20)), ..Default::default() };
    let (bucket, store, db) = database(options.clone()).await;
    fill(&db, 20_000).await;
    db.close().await.unwrap();
    drop((db, store));
    let read = async |bucket: &std::sync::Arc<Bucket>| {
        let (_, store) = node(bucket, options.clone()).await;
        let db = store.open("mysql/a").await.unwrap();
        assert_eq!(all(&begin(&db)).await.len(), 20_000);
        // Files are written behind the answer's back.
        tokio::time::sleep(Duration::from_millis(200)).await;
        store.stats().cache.gets
    };
    assert!(read(&bucket).await > 0);
    // Another process finds them.
    assert_eq!(read(&bucket).await, 0);
    let mut n = 0;
    for d in std::fs::read_dir(dir.path()).unwrap().flatten() {
        for f in std::fs::read_dir(d.path()).unwrap().flatten() {
            let mut b = std::fs::read(f.path()).unwrap();
            let middle = b.len() / 2;
            b[middle] ^= 1;
            std::fs::write(f.path(), b).unwrap();
            n += 1;
        }
    }
    assert!(n > 3);
    assert!(read(&bucket).await > 0);
}

#[test]
fn a_span_ends_where_the_next_prefix_begins() {
    assert_eq!(Span::prefix(vec![1, 0xff]).end, [2][..]);
    assert_eq!(Span::prefix(vec![1, 2]).end, [1, 3][..]);
}

/// Backwards a scan ends at the row below its range, which is somebody else's business: that one is neither locked nor
/// waited for. The gap down to it is locked, where gaps are.
#[tokio::test(start_paused = true)]
async fn backwards_nothing_below_the_range_is_locked() {
    let (_b, _s, db) = database(StoreOptions::default()).await;
    let tx = begin(&db);
    for n in [10, 20, 30] {
        insert(&tx, n, "row").await.unwrap();
    }
    tx.commit().await.unwrap();
    let begin_at = |isolation| db.begin(TxOptions { isolation, ..Default::default() }).unwrap();
    let range = |from, to| LockScan { index: index(), range: KeyRange::new(key(from), key(to)), direction: Direction::Backward, mode: LockMode::Exclusive, on_locked: OnLocked::NoWait, semi_consistent: false };
    for level in [Isolation::RepeatableRead, Isolation::ReadCommitted] {
        for (from, to, found) in [(12, 18, 0), (12, 25, 1), (20, 35, 2)] {
            let (one, two, low) = (begin_at(level), begin_at(level), begin(&db));
            // Somebody has the row below, and has written another there.
            low.get_locked(&index(), &key(10), LockMode::Exclusive, OnLocked::NoWait).await.unwrap().unwrap();
            insert(&low, 11, "new").await.unwrap();
            let mut c = one.scan_locked(range(from, to)).unwrap();
            let mut n = 0;
            while c.next().await.unwrap().is_some() {
                n += 1;
            }
            assert_eq!(n, found, "{level:?} {from}..{to}");
            if found == 0 {
                assert!(two.scan_locked(range(from, to)).unwrap().next().await.unwrap().is_none());
            }
            for (new, inside) in [(from.max(13), true), (to - 1, true), (9, false)] {
                // (Not a row that is there.)
                let new = if new == 20 { 21 } else { new };
                let kept = tokio::time::timeout(Duration::from_secs(1), insert(&two, new, "new")).await.is_err();
                assert_eq!(kept, inside && level == Isolation::RepeatableRead, "{level:?} {from}..{to}: {new}");
            }
        }
    }
}

const MANY: u32 = 8_000;

/// The commit of many rows is made on another thread. Until the end of that, who reads what isn't committed finds them where
/// they were, and from then on where they are.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_large_commit_is_seen_all_along() {
    let (_b, _s, db) = database(StoreOptions::default()).await;
    let over = Arc::new(AtomicBool::new(false));
    for how in ["commit", "rollback"] {
        let tx = db.begin(TxOptions::default()).unwrap();
        for n in 0..MANY {
            tx.update(key(n), how.into()).await.unwrap();
        }
        over.store(false, SeqCst);
        let readers: Vec<_> = (0..3).map(|i| {
            let (db, over) = (db.clone(), over.clone());
            tokio::spawn(async move {
                let mut seen = Vec::new();
                for n in (i..).step_by(7) {
                    let last = over.load(SeqCst);
                    let dirty = db.begin(TxOptions { isolation: Isolation::ReadUncommitted, ..TxOptions::default() }).unwrap();
                    seen.push(dirty.get(&key(n % MANY)).await.unwrap());
                    if last {
                        return seen;
                    }
                }
                unreachable!()
            })
        }).collect();
        tokio::time::sleep(Duration::from_millis(5)).await;
        match how {
            "commit" => assert!(tx.commit().await.unwrap() > 0),
            _ => tx.rollback().await.unwrap(),
        }
        over.store(true, SeqCst);
        for r in readers {
            let mut seen = r.await.unwrap();
            assert_eq!(seen.pop().unwrap().unwrap(), "commit", "after the {how}");
            // Before a commit and after it: the same. A rollback is seen once, and stays.
            seen.dedup();
            let seen: Vec<_> = seen.iter().map(|v| std::str::from_utf8(v.as_ref().expect("a row")).unwrap()).collect();
            let expected = if how == "commit" { vec!["commit"] } else { vec!["rollback", "commit"] };
            assert!(expected.starts_with(&seen) || expected.ends_with(&seen), "{how}: {:?}", &seen[..seen.len().min(9)]);
        }
    }
}

/// Whoever commits may be gone at any moment. Then all of it is stored and seen, or nothing, its locks go, and the database
/// closes as always.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_large_commit_nobody_waits_for() {
    let mut whole = 0;
    for wait in [0, 1_000, 5_000, 20_000, 100_000] {
        let (_b, store, db) = database(StoreOptions::default()).await;
        let tx = db.begin(TxOptions::default()).unwrap();
        for n in 0..MANY {
            tx.update(key(n), "new".into()).await.unwrap();
        }
        let done = tokio::time::timeout(Duration::from_micros(wait), tx.commit()).await;
        db.close().await.unwrap();
        let db = store.open("mysql/a").await.unwrap();
        let tx = db.begin(TxOptions::default()).unwrap();
        let rows = all(&tx).await.len();
        assert!(rows == MANY as usize || rows == 0 && done.is_err(), "{rows} rows, after {wait} us, {done:?}");
        whole += usize::from(rows > 0);
        assert!(tx.get_locked(&index(), &key(5), LockMode::Exclusive, OnLocked::NoWait).await.is_ok());
    }
    assert!(whole > 0);
}
