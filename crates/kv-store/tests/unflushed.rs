//! Commits that aren't in tables yet have their part of the node's memory, and take it before they are made.

mod common;
use budget::Who;
use common::*;
use kv_store::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout};

const KB: usize = 1 << 10;
const MB: usize = 1 << 20;
const MS: Duration = Duration::from_millis(1);
const SECOND: Duration = Duration::from_secs(1);

/// A node that has 16 MB for them, an owner of it 2 MB, and next to nothing is 128 KB.
fn options() -> StoreOptions {
    StoreOptions { memtable_bytes: MB, memtables_bytes: 8 * MB, large_value: 10 * MB, ..Default::default() }
}

async fn open(store: &Arc<Store>, id: &str, owner: &str) -> Db {
    store.create(id, DAY).await.unwrap();
    let db = store.open(id).await.unwrap();
    let who = Who::new(owner, id);
    db.owned_by(move || who.clone());
    // Past the first commits, which go into the manifest.
    for n in 0..5 {
        commit(&db, n, 10).await.unwrap();
    }
    db
}

async fn commit(db: &Db, row: u32, size: usize) -> Result<Version> {
    let tx = begin(db);
    tx.insert(&index(), key(1000 + row), value(row, size), ROW).await?;
    tx.commit().await
}

fn begin(db: &Db) -> Tx {
    db.begin(TxOptions::default()).unwrap()
}

fn value(n: u32, size: usize) -> bytes::Bytes {
    let mut x = u64::from(n) + 1;
    (0..size).map(|_| { x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407); (x >> 56) as u8 }).collect()
}

/// Commits until one is refused. How many there were, and how long that one took.
async fn fills(db: &Db, size: usize) -> (u32, Duration) {
    for n in 100.. {
        let began = Instant::now();
        match commit(db, n, size).await {
            Ok(_) => {}
            Err(Error::NotCommitted(_)) => return (n - 100, began.elapsed()),
            Err(e) => panic!("{e}"),
        }
    }
    unreachable!()
}

/// Many databases commit at the same moment, and storage is slow: what there is in memory never goes past the node's part.
#[tokio::test(start_paused = true)]
async fn many_at_once_stay_within_the_nodes_part() {
    let bucket = Bucket::new(1, Faults::default());
    let (_, store) = node(&bucket, options()).await;
    let mut all = Vec::new();
    for n in 0..40 {
        all.push(open(&store, &format!("mysql/{n}"), &format!("owner {n}")).await);
    }
    bucket.faults.lock().speed = 20 * MB;
    let writers: Vec<_> = all.iter().cloned().map(|db| tokio::spawn(async move {
        let (mut done, mut refused) = (0, 0);
        while done < 5 {
            match commit(&db, 100 + done, 700 * KB).await {
                Ok(_) => done += 1,
                Err(Error::NotCommitted(_)) => refused += 1,
                Err(e) => panic!("{e}"),
            }
        }
        refused
    })).collect();
    let mut most = 0;
    while writers.iter().any(|w| !w.is_finished()) {
        most = most.max(store.stats().unflushed_bytes);
        sleep(Duration::from_millis(1)).await;
    }
    let mut refused = 0;
    for w in writers {
        refused += w.await.unwrap();
    }
    println!("140 MB committed, {} KB in memory at most, {refused} refused", most / KB);
    assert!((4 * MB..=16 * MB).contains(&most), "{most}");
    for db in &all {
        for n in 100..105 {
            assert_eq!(begin(db).get(&key(1000 + n)).await.unwrap().unwrap().len(), 700 * KB);
        }
        db.close().await.unwrap();
    }
    drop(all);
    assert_eq!(store.stats().unflushed_bytes, 0);
}

/// Storage takes no tables of two owners, of whom one has three databases: they fill their own parts, are told so, and
/// nothing is left of what was refused. All others go on, with large commits too.
#[tokio::test(start_paused = true)]
async fn an_owner_whose_tables_storage_doesnt_take_holds_up_only_themselves() {
    let bucket = Bucket::new(1, Faults::default());
    let (_, store) = node(&bucket, options()).await;
    let mut stuck = Vec::new();
    for (n, owner) in ["a", "a", "a", "b"].into_iter().enumerate() {
        stuck.push(open(&store, &format!("mysql/stuck{n}"), owner).await);
    }
    let well = open(&store, "mysql/well", "c").await;
    bucket.hold(Some("mysql/stuck"));
    let filled = futures::future::join_all(stuck.iter().map(|db| fills(db, 300 * KB))).await;
    // Ten seconds before the transaction has a lock, and thirty at its commit.
    assert!(filled.iter().all(|f| f.1 >= SECOND * 30 && f.1 < SECOND * 41), "{filled:?}");
    let held = store.stats().unflushed_bytes;
    assert!((3 * MB..=4 * MB).contains(&held), "{held}");
    // The row that was refused isn't there, and nobody has its lock.
    let row = 100 + filled[0].0;
    let tx = begin(&stuck[0]);
    assert_eq!(tx.get(&key(1000 + row)).await.unwrap(), None);
    assert!(timeout(SECOND * 11, tx.get_locked(&index(), &key(1000 + row), LockMode::Exclusive, OnLocked::Wait)).await.is_ok());
    drop(tx);
    // KILL ends the wait before that lock, and the next statement of the transaction waits again.
    let killed = Ends(Arc::new(|| Box::pin(async {
        sleep(SECOND).await;
        "killed".into()
    })));
    let tx = stuck[0].begin(TxOptions { ends: Some(killed), ..TxOptions::default() }).unwrap();
    for _ in 0..2 {
        let began = Instant::now();
        let said = tx.get_locked(&index(), &key(1000 + row), LockMode::Exclusive, OnLocked::Wait).await;
        assert!(matches!(said, Err(Error::Statement(_))), "{said:?}");
        assert_eq!(began.elapsed(), SECOND);
    }
    drop(tx);
    // Whoever has a lock doesn't wait before the next one, though the first was one that isn't waited for.
    let tx = begin(&stuck[0]);
    let began = Instant::now();
    assert!(matches!(tx.get_locked(&index(), &key(1100), LockMode::Exclusive, OnLocked::SkipLocked).await, Ok(Some(_))));
    tx.get_locked(&index(), &key(1101), LockMode::Exclusive, OnLocked::Wait).await.unwrap();
    assert!(began.elapsed() < SECOND, "{:?}", began.elapsed());
    drop(tx);
    let began = Instant::now();
    for n in 0..30 {
        commit(&well, 200 + n, 700 * KB).await.unwrap();
    }
    assert!(began.elapsed() < SECOND * 30, "{:?}", began.elapsed());
    // And they do again once storage does.
    bucket.hold(None);
    sleep(SECOND * 5).await;
    for (db, f) in stuck.iter().zip(&filled) {
        commit(db, 100 + f.0, 300 * KB).await.unwrap();
        assert_eq!(begin(db).get(&key(1100 + f.0)).await.unwrap().unwrap().len(), 300 * KB);
    }
}

/// The last commits for a while leave no more than half of the node's part, though they come at the same moment.
#[tokio::test(start_paused = true)]
async fn the_last_commits_are_written_out_too() {
    let bucket = Bucket::new(1, Faults::default());
    let (_, store) = node(&bucket, options()).await;
    let mut all = Vec::new();
    for n in 0..12 {
        all.push(open(&store, &format!("mysql/{n}"), &format!("owner {n}")).await);
    }
    // (Each is less than a memtable: none is written out for itself.)
    let said = futures::future::join_all(all.iter().map(|db| commit(db, 100, 900 * KB))).await;
    assert!(said.iter().all(Result::is_ok), "{said:?}");
    sleep(SECOND * 2).await;
    let left = store.stats().unflushed_bytes;
    assert!(left <= 8 * MB, "{} KB", left / KB);
}

/// Seven owners hang, more than which nobody can fill: small commits of others go on without a wait.
#[tokio::test(start_paused = true)]
async fn small_commits_go_first() {
    let bucket = Bucket::new(1, Faults::default());
    let (_, store) = node(&bucket, options()).await;
    let mut stuck = Vec::new();
    for n in 0..7 {
        stuck.push(open(&store, &format!("mysql/stuck{n}"), &format!("stuck {n}")).await);
    }
    let well = open(&store, "mysql/well", "c").await;
    bucket.hold(Some("mysql/stuck"));
    futures::future::join_all(stuck.iter().map(|db| fills(db, 300 * KB))).await;
    // Someone's large commit waits in front.
    let large = { let db = stuck[0].clone(); tokio::spawn(async move { commit(&db, 9000, MB).await }) };
    sleep(SECOND * 11).await;
    for n in 0..200 {
        let began = Instant::now();
        commit(&well, 300 + n, 20 * KB).await.unwrap();
        assert!(began.elapsed() < SECOND, "commit {n}: {:?}", began.elapsed());
    }
    assert!(matches!(large.await.unwrap(), Err(Error::NotCommitted(_))));
}

/// A large commit comes while the database is being written out already, and none after it: its rows go to tables all the same.
#[tokio::test(start_paused = true)]
async fn what_comes_during_a_flush_is_written_out_too() {
    let bucket = Bucket::new(1, Faults::default());
    let (_, store) = node(&bucket, StoreOptions { memtable_bytes: MB / 2, ..options() }).await;
    let db = open(&store, "mysql/a", "a").await;
    bucket.hold(Some("mysql/a/o/"));
    commit(&db, 100, 700 * KB).await.unwrap();
    sleep(SECOND).await;
    commit(&db, 101, 700 * KB).await.unwrap();
    assert!(store.stats().unflushed_bytes > 1400 * KB);
    bucket.hold(None);
    sleep(SECOND * 5).await;
    let left = store.stats().unflushed_bytes;
    assert!(left < KB, "{left} are still in memory");
}

/// The same with one so large that it is made as tables, which takes along what is in memory: a flush that is about to end has
/// written out what it had, and doesn't see that.
#[tokio::test(start_paused = true)]
async fn what_a_commit_of_tables_takes_along_is_written_out_too() {
    let (bucket, dir) = (Bucket::new(1, Faults::default()), tempfile::tempdir().unwrap());
    let options = StoreOptions { memtable_bytes: MB / 2, tx_memory: MB, spill_dir: Some(dir.path().into()), ..options() };
    let (_, store) = node(&bucket, options).await;
    let db = open(&store, "mysql/a", "a").await;
    let tx = begin(&db);
    for n in 200..204 {
        tx.insert(&index(), key(1000 + n), value(n, 700 * KB), ROW).await.unwrap();
    }
    assert!(store.stats().spilled_bytes > 0);
    // It stores a manifest first. The flush after the next commit waits behind that with its own.
    bucket.hold(Some("mysql/a/manifest"));
    let mut commits = vec![tokio::spawn(tx.commit())];
    // (The second is too little to be written out for itself. They may be stored with a manifest too.)
    for (n, size) in [(100, 700 * KB), (101, 100 * KB)] {
        sleep(SECOND).await;
        let db = db.clone();
        commits.push(tokio::spawn(async move { commit(&db, n, size).await }));
    }
    sleep(SECOND).await;
    let left = store.stats().unflushed_bytes;
    assert!((100 * KB..110 * KB).contains(&left) && !commits[0].is_finished(), "{left}");
    bucket.faults.lock().latency = MS * 100;
    bucket.hold(None);
    for c in commits {
        c.await.unwrap().unwrap();
    }
    sleep(SECOND * 5).await;
    let left = store.stats().unflushed_bytes;
    assert!(left < KB, "{left} are still in memory");
}

/// A commit that finds no room waits for it as long as nobody waits for its locks. Otherwise it goes soon.
#[tokio::test(start_paused = true)]
async fn whose_locks_are_wanted_waits_no_longer_than_two_seconds() {
    let bucket = Bucket::new(1, Faults::default());
    let (_, store) = node(&bucket, options()).await;
    let db = open(&store, "mysql/a", "a").await;
    bucket.hold(Some("mysql/a/o/"));
    let filled = fills(&db, 300 * KB).await;
    for wanted in [false, true] {
        let tx = begin(&db);
        tx.insert(&index(), key(9000), value(1, 300 * KB), ROW).await.unwrap();
        let other = wanted.then(|| {
            let db = db.clone();
            tokio::spawn(async move { begin(&db).get_locked(&index(), &key(9000), LockMode::Exclusive, OnLocked::Wait).await })
        });
        // (That one waits before it asks for its first lock, too.)
        sleep(SECOND * 11).await;
        assert_eq!(tx.is_wanted(), wanted);
        let began = Instant::now();
        let said = tx.commit().await;
        assert!(matches!(said, Err(Error::NotCommitted(_))), "{said:?} {filled:?}");
        let (took, least) = (began.elapsed(), if wanted { 2 } else { 30 });
        assert!(took >= SECOND * least && took < SECOND * (least + 1), "wanted {wanted}: {took:?}");
        // Whoever waited has it, and there is no row.
        if let Some(o) = other {
            assert_eq!(o.await.unwrap().unwrap(), None);
        }
    }
    // One that waits gets its room when storage is back.
    let tx = begin(&db);
    tx.insert(&index(), key(9000), value(1, 300 * KB), ROW).await.unwrap();
    let commits = tokio::spawn(tx.commit());
    sleep(SECOND * 5).await;
    assert!(!commits.is_finished());
    bucket.hold(None);
    commits.await.unwrap().unwrap();
}

/// A commit also goes when somebody waits for what else its session has, or when its statement is to end. Both are heard however
/// many wait before it.
#[tokio::test(start_paused = true)]
async fn a_commit_that_waits_hears_its_session() {
    let bucket = Bucket::new(1, Faults::default());
    let (_, store) = node(&bucket, options()).await;
    let db = open(&store, "mysql/a", "a").await;
    bucket.hold(Some("mysql/a/o/"));
    fills(&db, 300 * KB).await;
    let row = value(1, 300 * KB);
    let mut line = Vec::new();
    for many in [0, 210] {
        for n in line.len() as u32..many {
            let (db, row) = (db.clone(), row.clone());
            line.push(tokio::spawn(async move {
                let tx = begin(&db);
                tx.insert(&index(), key(20_000 + n), row, ROW).await?;
                tx.commit().await
            }));
        }
        for killed in [false, true] {
            let now = Arc::new(AtomicBool::new(false));
            let (wanted, ends) = (now.clone(), now.clone());
            let ends = Ends(Arc::new(move || {
                let now = ends.clone();
                Box::pin(async move {
                    while !now.load(Relaxed) {
                        sleep(MS * 10).await;
                    }
                    "killed".into()
                })
            }));
            let o = if killed { TxOptions { ends: Some(ends), ..TxOptions::default() } } else { TxOptions { wanted: Some(Wanted(Arc::new(move || wanted.load(Relaxed)))), ..TxOptions::default() } };
            let tx = db.begin(o).unwrap();
            // (Before that lock it waits ten seconds, as the others did: they are in line now.)
            tx.insert(&index(), key(9000), row.clone(), ROW).await.unwrap();
            let commits = tokio::spawn(tx.commit());
            sleep(SECOND * 5).await;
            assert!(!commits.is_finished());
            now.store(true, Relaxed);
            let said = timeout(MS * 300, commits).await.expect("it goes at once").unwrap();
            assert!(if killed { matches!(said, Err(Error::Statement(_))) } else { matches!(said, Err(Error::NotCommitted(_))) }, "{said:?}");
            assert_eq!(begin(&db).get(&key(9000)).await.unwrap(), None);
        }
        assert!(line.iter().all(|l| !l.is_finished()) || many == 0);
    }
}

/// The one database there is commits more than it may have at once, and a node that wakes one counts what it replays.
#[tokio::test(start_paused = true)]
async fn what_is_larger_than_its_part_and_what_is_replayed() {
    let bucket = Bucket::new(1, Faults::default());
    let (_, store) = node(&bucket, StoreOptions { memtables_bytes: 256 * KB, ..options() }).await;
    let db = open(&store, "mysql/a", "a").await;
    for n in 0..5 {
        commit(&db, 100 + n, 700 * KB).await.unwrap();
    }
    // Not flushed, and gone: another has it in memory now.
    bucket.hold(Some("mysql/a/o/"));
    commit(&db, 200, 100 * KB).await.unwrap();
    let (log, two) = node(&bucket.another(), options()).await;
    log.fence("mysql/a").await.unwrap();
    let db = two.open("mysql/a").await.unwrap();
    let replayed = two.stats().unflushed_bytes;
    assert!(replayed >= 100 * KB, "{replayed}");
    db.owned_by(|| Who::new("a", "mysql/a"));
    assert_eq!(two.stats().unflushed_bytes, replayed);
    bucket.hold(None);
    db.flush().await.unwrap();
    assert_eq!(two.stats().unflushed_bytes, 0);
}

/// Storage takes nothing of the log either. What is appended waits until it's stored, however long. Who comes after that
/// is refused: their locks are free then, and they are told, once what they saw is stored, that nothing was committed.
#[tokio::test(start_paused = true)]
async fn a_log_that_is_behind_refuses_before_it_appends_and_never_after() {
    let bucket = Bucket::new(1, Faults::default());
    let log = tenant_log::Log::start("test", bucket.objects(), tenant_log::LogConfig { max_pending_bytes: MB, ..bucket::quick() }).await.unwrap();
    let store = Store::new(log, StoreOptions { memtables_bytes: 64 * MB, memtable_bytes: 16 * MB, ..options() }).unwrap();
    let db = open(&store, "mysql/a", "a").await;
    bucket.hold(Some("dblog/"));
    let appended: Vec<_> = (0..3).map(|n| { let db = db.clone(); tokio::spawn(async move { commit(&db, 100 + n, 600 * KB).await }) }).collect();
    sleep(SECOND).await;
    let late = { let db = db.clone(); tokio::spawn(async move { commit(&db, 200, KB).await }) };
    // Ten seconds before its first lock, and ten at its commit with it.
    let tx = begin(&db);
    let lock = async |on| tx.get_locked(&index(), &key(1200), LockMode::Exclusive, on).await;
    sleep(SECOND * 5).await;
    assert!(lock(OnLocked::NoWait).await.unwrap().is_none(), "it has its lock already");
    drop(tx);
    let tx = begin(&db);
    let lock = async |on| tx.get_locked(&index(), &key(1200), LockMode::Exclusive, on).await;
    sleep(SECOND * 10).await;
    assert!(matches!(lock(OnLocked::NoWait).await, Err(Error::NoWait)), "it has no lock at its commit");
    sleep(SECOND * 7).await;
    assert!(lock(OnLocked::NoWait).await.unwrap().is_none(), "it was refused, and has its lock still");
    drop(tx);
    assert!(!late.is_finished(), "it answers before what it saw is stored");
    sleep(SECOND * 30).await;
    assert!(appended.iter().filter(|a| !a.is_finished()).count() >= 2, "a commit that is in the log was given up");
    bucket.hold(None);
    let late = late.await.unwrap();
    assert!(matches!(late, Err(Error::Behind)), "{late:?}");
    let mut there = 0;
    for a in appended {
        match a.await.unwrap() {
            Ok(_) => there += 1,
            Err(e) => assert!(matches!(e, Error::Behind), "{e}"),
        }
    }
    assert!(there >= 2);
    assert_eq!(all(&begin(&db)).await.len(), 5 + there);
    commit(&db, 200, KB).await.unwrap();
}
