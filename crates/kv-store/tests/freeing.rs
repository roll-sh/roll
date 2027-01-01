//! What is deleted in a database that may not grow makes room in it, without anybody doing anything else.

mod common;
use bytes::Bytes;
use common::*;
use kv_store::*;
use std::time::{Duration, Instant};

const KB: usize = 1 << 10;
const MB: u64 = 1 << 20;

/// Doesn't pack.
fn noise(n: u32, size: usize) -> Bytes {
    let mut x = (u64::from(n) + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut v = vec![0; size];
    v.chunks_mut(8).for_each(|c| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        c.copy_from_slice(&x.to_le_bytes()[..c.len()]);
    });
    v.into()
}

async fn fill(db: &Db, rows: std::ops::Range<u32>) {
    for from in rows.clone().step_by(1000) {
        let tx = db.begin(TxOptions::default()).unwrap();
        for n in from..(from + 1000).min(rows.end) {
            tx.load(key(n), Some(noise(n, KB))).await.unwrap();
        }
        tx.commit().await.unwrap();
    }
}

async fn delete(db: &Db, rows: impl IntoIterator<Item = u32>) {
    let tx = db.begin(TxOptions::default()).unwrap();
    for n in rows {
        tx.load(key(n), None).await.unwrap();
    }
    tx.commit().await.unwrap();
}

/// How long until a row gets in again. (Its client only tries.)
async fn gets_in(db: &Db, within: Duration) -> Option<Duration> {
    let began = Instant::now();
    while began.elapsed() < within {
        let tx = db.begin(TxOptions::default()).unwrap();
        tx.grows(true);
        match tx.load(key(9_000_000), Some(noise(1, KB))).await {
            Ok(()) => {
                tx.commit().await.unwrap();
                return Some(began.elapsed());
            }
            Err(Error::Full) => tx.rollback().await.unwrap(),
            Err(e) => panic!("{e}"),
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    None
}

/// It may not grow from here on. (Before that the merges end that come by themselves: they make it a little smaller, too.)
async fn is_full(db: &Db) {
    let (mut size, mut since) = (db.size_now(), Instant::now());
    while since.elapsed() < Duration::from_millis(700) {
        tokio::time::sleep(Duration::from_millis(20)).await;
        if db.size_now() != size {
            (size, since) = (db.size_now(), Instant::now());
        }
    }
    db.may_grow(Some(0));
}

async fn count(db: &Db) -> usize {
    let tx = db.begin(TxOptions::default()).unwrap();
    let n = all(&tx).await.len();
    tx.rollback().await.unwrap();
    n
}

/// A full database that stays open and whose client deletes half of its rows, then only tries to insert. All of it in memory still, in
/// tables, as it lies after some time, and in two levels of them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_is_deleted_makes_room() {
    for (rows, table) in [(3_000, 32 << 20), (20_000, 32 << 20), (60_000, 1 << 20)] {
        let (_b, _s, db) = database(StoreOptions { table_bytes: table, memtable_bytes: 4 << 20, ..Default::default() }).await;
        fill(&db, 0..rows).await;
        if rows > 3_000 {
            db.flush().await.unwrap();
        }
        is_full(&db).await;
        let full = db.size_now();
        assert!(gets_in(&db, Duration::from_secs(2)).await.is_none(), "nothing was deleted");
        delete(&db, (0..rows).step_by(2)).await;
        let took = gets_in(&db, Duration::from_secs(60)).await.expect("room");
        println!("{} MB in tables of {} MB: a row got in after {took:?}, {} MB now", full / MB, table >> 20, db.size_now() / MB);
        assert!(took < Duration::from_secs(30), "{took:?}");
        assert_eq!(count(&db).await, rows as usize / 2 + 1);
        db.close().await.unwrap();
    }
}

/// Too little to be worth it adds up: over statements, and when the database is opened on another node, where nobody deletes or
/// writes anything any more. Until then whoever is refused can be told.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn little_by_little_it_makes_room() {
    let options = || StoreOptions { table_bytes: 4 << 20, memtable_bytes: 4 << 20, ..Default::default() };
    let (bucket, store, db) = database(options()).await;
    fill(&db, 0..20_000).await;
    db.flush().await.unwrap();
    is_full(&db).await;
    assert_eq!(db.deleted(), Deleted::Nothing);
    // (A hundredth, in two parts, from all over: of a few rows side by side only their table is written anew, which is worth it sooner.)
    for of in [0, 100] {
        delete(&db, (of..20_000).step_by(200)).await;
        assert!(gets_in(&db, Duration::from_secs(2)).await.is_none());
        assert_eq!(db.deleted(), Deleted::Little);
    }
    assert_eq!(store.stats().freeing_bytes, 0);
    delete(&db, (0..20_000).filter(|n| (1..=6).contains(&(n % 200)))).await;
    db.close().await.unwrap();
    drop((db, store));
    let (_, store) = node(&bucket, options()).await;
    // (To open it costs nothing, however often: only once somebody is refused it's looked at.)
    for _ in 0..3 {
        let db = store.open("mysql/a").await.unwrap();
        db.may_grow(Some(0));
        tokio::time::sleep(Duration::from_millis(1200)).await;
        db.close().await.unwrap();
    }
    assert_eq!(store.stats().freeing_bytes, 0);
    let db = store.open("mysql/a").await.unwrap();
    db.may_grow(Some(0));
    let took = gets_in(&db, Duration::from_secs(60)).await.expect("room");
    println!("opened elsewhere: a row got in after {took:?}, {} MB written for it", store.stats().freeing_bytes / MB);
    assert_eq!((count(&db).await, db.deleted()), (19_201, Deleted::Nothing));
}

/// A transaction that reads from before the deletion goes on reading it, for as long as it likes, and nothing is merged for
/// nothing meanwhile. Once it's over there is room, and nobody has to delete anything again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_open_snapshot_keeps_its_rows() {
    let (_b, store, db) = database(StoreOptions { memtable_bytes: 4 << 20, ..Default::default() }).await;
    fill(&db, 0..10_000).await;
    db.flush().await.unwrap();
    let reads = db.begin(TxOptions::default()).unwrap();
    assert_eq!(all(&reads).await.len(), 10_000);
    is_full(&db).await;
    delete(&db, 0..9_000).await;
    assert!(gets_in(&db, Duration::from_secs(4)).await.is_none());
    assert_eq!((db.deleted(), store.stats().freeing_bytes), (Deleted::Read, 0));
    // What is written out meanwhile takes nothing away.
    db.flush().await.unwrap();
    assert_eq!(all(&reads).await.len(), 10_000);
    reads.rollback().await.unwrap();
    assert!(gets_in(&db, Duration::from_secs(30)).await.is_some());
    assert_eq!(count(&db).await, 1_001);
}

/// Who fills and deletes in a circle has no more written anew than an account may, in all of its databases together; another
/// account's deletion makes room meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nobody_keeps_a_node_at_it() {
    let most = 64 * MB;
    let bucket = Bucket::new(1, Faults::default());
    let (_, store) = node(&bucket, StoreOptions { memtable_bytes: 4 << 20, freeing_bytes: most, ..Default::default() }).await;
    let open = async |id: &str, account: &'static str| {
        store.create(id, DAY).await.unwrap();
        let db = store.open(id).await.unwrap();
        let id = id.to_string();
        db.owned_by(move || budget::Who::new(account, &id));
        db
    };
    let other = open("mysql/other", "other").await;
    fill(&other, 0..5_000).await;
    other.flush().await.unwrap();
    other.may_grow(Some(0));
    let mut circles = Vec::new();
    for d in 0..3 {
        let db = open(&format!("mysql/{d}"), "circle").await;
        circles.push(tokio::spawn(async move {
            let (began, mut rounds) = (Instant::now(), 0);
            while began.elapsed() < Duration::from_secs(20) {
                db.may_grow(None);
                fill(&db, 0..5_000).await;
                db.may_grow(Some(0));
                delete(&db, 0..2_500).await;
                rounds += u32::from(gets_in(&db, Duration::from_secs(2)).await.is_some());
            }
            (rounds, db)
        }));
    }
    tokio::time::sleep(Duration::from_secs(5)).await;
    delete(&other, 0..2_500).await;
    let took = gets_in(&other, Duration::from_secs(30)).await.expect("room for another account");
    let (mut rounds, mut last) = (0, Vec::new());
    for c in circles {
        let (n, db) = c.await.unwrap();
        rounds += n;
        last.push(db.deleted());
    }
    let wrote = store.stats().freeing_bytes;
    println!("{rounds} circles made room, {} MB written anew for that; another account's row got in after {took:?}; at the end {last:?}", wrote / MB);
    // (The other's own, and the one merge that began when something was left.)
    assert!(rounds > 3 && wrote < most + 30 * MB, "{} MB", wrote / MB);
}

/// An account that has had its share causes nothing more by deleting a little again and again: not by what is written out for it, nor by
/// the merges that come by themselves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_share_that_is_used_up_is_used_up() {
    let (bucket, store, db) = database(StoreOptions { table_bytes: 4 << 20, inline_bytes: 0, freeing_bytes: 30 * MB, freeing_after: Duration::from_millis(1), ..Default::default() }).await;
    fill(&db, 0..20_000).await;
    db.flush().await.unwrap();
    is_full(&db).await;
    delete(&db, 0..5_000).await;
    gets_in(&db, Duration::from_secs(30)).await.expect("room");
    db.may_grow(Some(0));
    delete(&db, 5_000..6_000).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(db.deleted(), Deleted::Later);
    let written = async || bucket.all().await.iter().map(|(_, b)| b.len() as u64).sum::<u64>();
    let (before, freed) = (written().await, store.stats().freeing_bytes);
    for from in (6_000..18_000).step_by(1_000) {
        delete(&db, from..from + 1_000).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let more = written().await - before;
    println!("{} KB written for twelve more deletions", more >> 10);
    assert!(more < 2 * MB && store.stats().freeing_bytes == freed, "{} KB", more >> 10);
}

/// A node that dies in the middle of it loses nothing and doubles nothing, and on the next one it's still due.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_that_dies_at_it_loses_nothing() {
    let options = || StoreOptions { table_bytes: 1 << 20, memtable_bytes: 2 << 20, freeing_after: Duration::from_millis(1), ..Default::default() };
    for after_ms in [20, 100, 250, 400, 600, 900] {
        let first = Bucket::new(after_ms, Faults { latency: Duration::from_millis(5), ..Default::default() });
        let (_log, store) = node(&first, options()).await;
        store.create("mysql/a", DAY).await.unwrap();
        let db = store.open("mysql/a").await.unwrap();
        fill(&db, 0..12_000).await;
        db.flush().await.unwrap();
        db.may_grow(Some(0));
        let full = db.size_now();
        delete(&db, (0..12_000).filter(|n| n % 3 != 0)).await;
        tokio::time::sleep(Duration::from_millis(after_ms)).await;
        let wrote = store.stats().freeing_bytes;
        first.die();
        let (_log, store) = node(&first.another(), options()).await;
        let db = store.open_claiming("mysql/a", true).await.unwrap();
        assert_eq!(count(&db).await, 4_000);
        // (As its account is told: what was freed before is room already.)
        db.may_grow(Some(full.saturating_sub(db.size_now())));
        let took = gets_in(&db, Duration::from_secs(30)).await;
        println!("died after {after_ms} ms, {} MB written: a row got in after {took:?}", wrote / MB);
        assert!(took.is_some());
        assert_eq!(count(&db).await, 4_001);
    }
}

/// Values that lie outside the tables, deleted here and there: what is left of their objects moves together, and those go.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn large_values_make_room_too() {
    for of_twenty in [3, 9, 12, 18] {
        let (_b, store, db) = database(StoreOptions { table_bytes: 4 << 20, ..Default::default() }).await;
        for from in (0..400).step_by(50) {
            let tx = db.begin(TxOptions::default()).unwrap();
            for n in from..from + 50 {
                tx.load(key(n), Some(noise(n, 64 * KB))).await.unwrap();
            }
            tx.commit().await.unwrap();
        }
        db.flush().await.unwrap();
        db.may_grow(Some(0));
        let full = db.size_now();
        delete(&db, (0..400).filter(|n| n * 7 % 20 < of_twenty)).await;
        let began = Instant::now();
        let most = full * u64::from(20 - of_twenty) / 20 + MB;
        while db.size_now() > most {
            assert!(began.elapsed() < Duration::from_secs(30), "{} of {} MB, {:?}", db.size_now() / MB, full / MB, db.deleted());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        println!("{} % deleted: {} MB, then {} after {:?}, {} written anew", of_twenty * 5, full / MB, db.size_now() / MB, began.elapsed(), store.stats().freeing_bytes / MB);
        assert_eq!(count(&db).await, (0..400).filter(|n| n * 7 % 20 >= of_twenty).count());
    }
}

/// A database that closes in the middle of it, with what is deleted on its way down through the levels: the next node finds all of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_next_node_goes_on_in_every_level() {
    let options = || StoreOptions { table_bytes: 64 << 10, memtable_bytes: 1 << 20, freeing_after: Duration::from_millis(1), ..Default::default() };
    for after_ms in (0..400).step_by(40) {
        let (bucket, store, db) = database(options()).await;
        fill(&db, 0..8_000).await;
        db.flush().await.unwrap();
        db.may_grow(Some(0));
        let full = db.size_now();
        delete(&db, (0..8_000).filter(|n| n % 5 < 2)).await;
        tokio::time::sleep(Duration::from_millis(after_ms)).await;
        db.close().await.unwrap();
        drop((db, store));
        let (_log, store) = node(&bucket, options()).await;
        let db = store.open("mysql/a").await.unwrap();
        db.may_grow(Some(0));
        db.has_refused();
        let began = Instant::now();
        while db.size_now() > full * 65 / 100 {
            assert!(began.elapsed() < Duration::from_secs(20), "closed after {after_ms} ms: {} of {} KB, {:?}", db.size_now() >> 10, full >> 10, db.deleted());
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(count(&db).await, 4_800);
    }
}

/// What a branch shares with its parent doesn't count as its own, so deleting of that makes no room, and nothing of it becomes its own by
/// being written anew. What the branch wrote itself makes room as ever.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_branch_makes_nothing_its_own_for_room() {
    for (rows, size) in [(20_000, KB), (400, 64 * KB)] {
        let bucket = Bucket::new(1, Faults::default());
        let (log, store) = node(&bucket, StoreOptions { table_bytes: 4 << 20, freeing_after: Duration::from_millis(1), ..Default::default() }).await;
        store.create("mysql/a", DAY).await.unwrap();
        let parent = store.open("mysql/a").await.unwrap();
        for from in (0..rows).step_by(50) {
            let tx = parent.begin(TxOptions::default()).unwrap();
            for n in from..from + 50 {
                tx.load(key(n), Some(noise(n, size))).await.unwrap();
            }
            tx.commit().await.unwrap();
        }
        parent.close().await.unwrap();
        log.branch("mysql/a", "mysql/b", tenant_log::At::Now, DAY).await.unwrap();
        let db = store.open("mysql/b").await.unwrap();
        db.may_grow(Some(0));
        db.has_refused();
        delete(&db, (0..rows).filter(|n| n % 10 == 0)).await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!((db.deleted(), store.stats().freeing_bytes < 2 * MB), (Deleted::Shared, true), "values of {size}");
        db.close().await.unwrap();
        let own = db.stored_bytes().unwrap().0;
        assert!(own < MB, "{} KB are its own by now", own >> 10);
        // Nor is what it has written anew for each further row.
        let db = store.open("mysql/b").await.unwrap();
        db.may_grow(Some(0));
        db.has_refused();
        let before = store.stats().freeing_bytes;
        for n in (1..40).step_by(2) {
            delete(&db, [n]).await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let more = store.stats().freeing_bytes - before;
        println!("values of {size}: {more} bytes written anew for twenty single deletions");
        assert!(more < 64 << 10, "{more} bytes");
        db.close().await.unwrap();
        // Its own rows, beside those.
        let db = store.open("mysql/b").await.unwrap();
        fill(&db, 1_000_000..1_010_000).await;
        db.flush().await.unwrap();
        db.may_grow(Some(0));
        delete(&db, 1_000_000..1_008_000).await;
        gets_in(&db, Duration::from_secs(30)).await.expect("room of its own rows");
        db.close().await.unwrap();
        let own = db.stored_bytes().unwrap().0;
        println!("values of {size}: {} KB of it are its own", own >> 10);
    }
}

/// However many runs of its parent's lie in a full branch's level 0: one deleted row, or many, make none of that its own, and nor do the
/// merges that come by themselves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_branch_leaves_its_parents_runs_alone() {
    for runs in 1..=3 {
        let bucket = Bucket::new(1, Faults::default());
        let (log, store) = node(&bucket, StoreOptions { freeing_after: Duration::from_millis(1), ..Default::default() }).await;
        store.create("mysql/a", DAY).await.unwrap();
        let parent = store.open("mysql/a").await.unwrap();
        for run in 0..runs {
            fill(&parent, run * 3_000..(run + 1) * 3_000).await;
            parent.flush().await.unwrap();
        }
        parent.close().await.unwrap();
        log.branch("mysql/a", "mysql/b", tenant_log::At::Now, DAY).await.unwrap();
        let db = store.open("mysql/b").await.unwrap();
        db.may_grow(Some(0));
        db.has_refused();
        // (Each time in tables of its own, more often than level 0 has runs before it is merged.)
        for part in 0..6 {
            delete(&db, (0..runs * 3_000).filter(|n| n % 60 == part)).await;
            db.flush().await.unwrap();
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        assert_eq!(count(&db).await, runs as usize * 2_700);
        db.close().await.unwrap();
        let own = db.stored_bytes().unwrap().0;
        println!("{runs} runs of the parent's: {} KB are the branch's own", own >> 10);
        assert!(own < MB, "{} KB", own >> 10);
    }
}

/// The same with a parent whose rows lie in the first deep level, and an account that has had as much written anew for room as it may: then
/// only the merges come that are due by themselves, once level 0 has enough runs, all of them the branch's own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_branch_leaves_its_parents_deeper_tables_alone() {
    let bucket = Bucket::new(1, Faults::default());
    let (log, store) = node(&bucket, StoreOptions { freeing_after: Duration::from_millis(1), freeing_bytes: 1, inline_bytes: 0, ..Default::default() }).await;
    store.create("mysql/a", DAY).await.unwrap();
    let parent = store.open("mysql/a").await.unwrap();
    for run in 0..4 {
        let tx = parent.begin(TxOptions::default()).unwrap();
        for n in run * 15_000..(run + 1) * 15_000 {
            tx.load(key(n), Some(noise(n, 64))).await.unwrap();
        }
        tx.commit().await.unwrap();
        parent.flush().await.unwrap();
    }
    let shape = merged(&parent).await.unwrap();
    assert!(shape[0] == 0 && shape[1] > 0, "{shape:?}");
    parent.close().await.unwrap();
    log.branch("mysql/a", "mysql/b", tenant_log::At::Now, DAY).await.unwrap();
    let db = store.open("mysql/b").await.unwrap();
    db.may_grow(Some(0));
    db.has_refused();
    // (Each flush makes a run of its own: those in the manifest would go along with the next.)
    for part in 0..6 {
        delete(&db, (0..60_000u32).filter(|n| n.wrapping_mul(2_654_435_761) >> 16 & 15 == part)).await;
        db.flush().await.unwrap();
        merged(&db).await.unwrap();
    }
    assert!(count(&db).await > 30_000);
    db.close().await.unwrap();
    let own = db.stored_bytes().unwrap().0;
    println!("{} KB are the branch's own", own >> 10);
    assert!(own < MB, "{} KB", own >> 10);
}
