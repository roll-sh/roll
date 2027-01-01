//! What garbage collection leaves of the log: every state a database can go back to keeps its rows.

use super::persist::{T1, T2, attach, get, put, store};
use super::*;
use crate::db::DbConfig;
use crate::gc::{GcStats, LogKept, collect_garbage};
use crate::manifest::{self, Login};
use crate::store::Store;
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

const KEYS: u32 = 3;
const HOUR: Duration = Duration::from_secs(3600);

type Rows = Vec<Vec<(u32, String)>>;

async fn rows_of(db: &crate::db::Database) -> Rows {
    let mut out = Vec::new();
    for t in [T1, T2] {
        for k in 0..KEYS {
            out.push(get(db, t, k).await);
        }
    }
    out
}

/// `db` as a server that never had it finds it in storage, at `at` or now. `None`: it can't be had.
async fn found(s: &Arc<Store>, db: &str, at: Option<i64>) -> Option<Rows> {
    s.branch(db, "looked-at", at).await.ok()?;
    let copy = s.open("looked-at", DbConfig::default()).await.unwrap_or_else(|e| panic!("{db} at {at:?}: {e:#}"));
    attach(&copy).await;
    let r = rows_of(&copy).await;
    drop(copy);
    assert!(s.abandon("looked-at").await);
    s.delete_database("looked-at").await.unwrap();
    Some(r)
}

/// Every state of `dbs`: each kept version's moment, the ones right before and after it and halfway to
/// the next, and now.
async fn states(s: &Arc<Store>, dbs: &BTreeSet<String>) -> BTreeMap<(String, Option<i64>), Option<Rows>> {
    let mut out = BTreeMap::new();
    for db in dbs {
        let mut at = BTreeSet::new();
        let mut last = None;
        for (_, key) in manifest::list_versions(s.objects(), db).await.unwrap() {
            let t = manifest::read_json(s.objects(), &key).await.unwrap().unwrap().written_ms;
            at.extend([t - 1, t]);
            at.extend(last.map(|l| (l + t) / 2));
            last = Some(t);
        }
        for t in at.into_iter().map(Some).chain([None]) {
            out.insert((db.clone(), t), found(s, db, t).await);
        }
    }
    out
}

/// A database that keeps no history, whose writes make the log long: nobody needs its `n` segments
/// once it's done.
async fn log_on(s: &Arc<Store>, clock: &TestClock, n: u32) {
    let db = s.open("hist-busy", DbConfig { history_retention_ms: 0, ..Default::default() }).await.unwrap();
    attach(&db).await;
    for i in 0..n {
        put(&db, T1, 0, i, "busy", 1).await;
        s.shipper.flush().await.unwrap();
    }
    db.flush().await.unwrap();
    // The last version from before the window stays: a few more, and it's one that lists none.
    for _ in 0..4 {
        clock.0.fetch_add(1, Ordering::SeqCst);
        db.write_manifest(true).await.unwrap();
        db.expire_history().await.unwrap();
    }
    drop(db);
    s.unload("hist-busy").await.unwrap();
}

/// Two passes an hour apart, as the control plane runs them.
async fn passes(objects: &crate::Objects, clock: &TestClock, kept: LogKept) -> GcStats {
    let now = clock.0.load(Ordering::SeqCst);
    let first = collect_garbage(objects, HOUR, || now, kept).await.unwrap();
    assert_eq!(first.deleted, 0, "nothing goes the first time: {first:?}");
    clock.0.store(now + HOUR.as_millis() as i64, Ordering::SeqCst);
    collect_garbage(objects, HOUR, || now + HOUR.as_millis() as i64, kept).await.unwrap()
}

/// Databases that are written, flushed, compacted, branched, restored in place, snapshotted, unloaded
/// and killed, on servers whose names come round again. What only old versions' positions keep of the
/// log goes, and every state of every one of them is as it was.
#[tokio::test]
async fn every_kept_state_outlives_the_log_only_old_positions_keep() {
    let (mut gone, mut looked) = (0, 0);
    for seed in 0..4u64 {
        let mut rng = StdRng::seed_from_u64(seed);
        let objects = pg_storage::pages::counted().0;
        let clock = TestClock::new(1_000_000);
        let cfg = DbConfig { history_retention_ms: 1_500_000, ..Default::default() };
        let mut dbs: BTreeSet<String> = ["hist-a", "hist-b", "hist-c"].map(String::from).into();
        let mut all = dbs.clone();
        let mut server = 0;
        let mut s = store(&objects, "n0", &clock).await;
        for op in 0..220i64 {
            clock.set_s(1_000 + op * 10);
            let id = dbs.iter().nth(rng.gen_range(0..dbs.len())).unwrap().clone();
            // One that's quiet from early on, whoever wrote it.
            if id == "hist-c" && op > 30 {
                continue;
            }
            if op % 20 == 10 {
                log_on(&s, &clock, 5).await;
                continue;
            }
            if op % 45 == 44 {
                // The next server, and every third has the first one's name: this one unloads, or is killed.
                if rng.gen_bool(0.5) {
                    for d in &dbs {
                        s.unload(d).await.unwrap();
                    }
                }
                server += 1;
                s = store(&objects, &format!("n{}", server % 3), &clock).await;
                continue;
            }
            let db = s.open(&id, cfg).await.unwrap();
            attach(&db).await;
            match rng.gen_range(0..40) {
                0..=4 => db.flush().await.unwrap(),
                5..=11 => s.shipper.flush().await.unwrap(),
                12 => db.get_table(T1).unwrap().compact_major().await.unwrap(),
                13 => db.snapshot(&format!("s{op}")).await.unwrap(),
                14 | 15 => assert!(s.unload(&id).await.unwrap()),
                16 => s.write_manifests(true).await.unwrap(),
                17 if dbs.len() < 5 => {
                    let new = format!("hist-{op}");
                    s.branch(&id, &new, None).await.unwrap();
                    all.insert(new.clone());
                    dbs.insert(new);
                }
                18 => {
                    let back = clock.0.load(Ordering::SeqCst) - rng.gen_range(0..600_000);
                    if let Ok(Some(archive)) = s.restore_at(&id, back, None).await {
                        all.insert(archive);
                    }
                }
                _ => put(&db, if rng.gen_bool(0.7) { T1 } else { T2 }, rng.gen_range(0..KEYS), rng.gen_range(0..6), &format!("{id}@{op}"), op).await,
            }
        }
        // Killed as it was, with writes in the log that no manifest lists.
        let id = "hist-a";
        let db = s.open(id, cfg).await.unwrap();
        attach(&db).await;
        put(&db, T1, 0, 9, "the last", 1_000).await;
        s.shipper.flush().await.unwrap();
        drop(db);
        drop(s);
        // The log goes on under the same name.
        log_on(&store(&objects, &format!("n{}", server % 3), &clock).await, &clock, 10).await;

        let other = store(&objects, "looker", &clock).await;
        let before = states(&other, &all).await;
        assert!(before[&(id.to_string(), None)].as_ref().unwrap()[0].contains(&(9, "the last".into())));
        let st = passes(&objects, &clock, LogKept::Current).await;
        gone += st.kept_by_old;
        for (state, rows) in states(&other, &all).await {
            assert_eq!(rows, before[&state], "seed {seed}: {state:?}");
            looked += usize::from(rows.is_some());
        }
        // And each itself, on a server with the name of the one that was killed.
        let s = store(&objects, &format!("n{}", server % 3), &clock).await;
        for id in &dbs {
            let db = s.open(id, cfg).await.unwrap();
            attach(&db).await;
            assert_eq!(Some(rows_of(&db).await), before[&(id.clone(), None)], "seed {seed}: {id} opened");
        }
    }
    assert!(gone > 50 && looked > 300, "{gone} segments went, {looked} states were looked at");
}

/// A restore that has read its database's state and waits while both passes run has every row after.
#[tokio::test]
async fn a_restore_under_way_while_the_log_is_cleared_has_its_rows() {
    for killed in [false, true] {
        let id = format!("hist-under-way-{killed}");
        let objects = pg_storage::pages::counted().0;
        let clock = TestClock::new(1_000_000);
        let s = store(&objects, "n1", &clock).await;
        let db = s.open(&id, DbConfig::default()).await.unwrap();
        attach(&db).await;
        for i in 0..20u32 {
            clock.set_s(2_000 + i as i64 * 10);
            put(&db, T1, 0, i, "old", 1).await;
            s.shipper.flush().await.unwrap();
            if i == 5 {
                db.flush().await.unwrap();
            }
        }
        if !killed {
            s.unload(&id).await.unwrap();
        }
        drop((db, s));
        // The name comes round again, and the log goes on without this database.
        let next = store(&objects, "n1", &clock).await;
        log_on(&next, &clock, 20).await;

        let held = crate::failpoint::hold(&format!("source:{id}"));
        let other = store(&objects, "n2", &clock).await;
        let restore = tokio::spawn({
            let (other, id) = (other.clone(), id.clone());
            async move { other.restore_at(&id, 2_105_000, None).await }
        });
        super::persist::came(&held, 1).await;
        let st = passes(&objects, &clock, LogKept::Current).await;
        assert!(if killed { st.deleted == 0 } else { st.deleted >= 20 }, "{st:?}");
        held.let_all();
        let archive = restore.await.unwrap().unwrap().unwrap();
        // The passes after it, too.
        passes(&objects, &clock, LogKept::Current).await;
        let db = other.open(&id, DbConfig::default()).await.unwrap();
        attach(&db).await;
        assert_eq!(get(&db, T1, 0).await.iter().map(|(c, _)| *c).collect::<Vec<_>>(), (0..=10).collect::<Vec<_>>(), "killed: {killed}");
        assert_eq!(found(&other, &archive, None).await.unwrap()[0].len(), 20, "the state it replaced, killed: {killed}");
        // And from there to a later moment, which nobody had listed when it was killed.
        drop(db);
        other.restore_at(&id, 2_155_000, None).await.unwrap();
        let db = other.open(&id, DbConfig::default()).await.unwrap();
        attach(&db).await;
        put(&db, T1, 0, 30, "goes on", 1).await;
        other.shipper.flush().await.unwrap();
        assert_eq!(get(&db, T1, 0).await.iter().map(|(c, _)| *c).collect::<Vec<_>>(), (0..=15).chain([30]).collect::<Vec<_>>(), "killed: {killed}");
    }
}

/// By the rule for now nothing more goes than before: it's only counted.
#[tokio::test]
async fn log_that_only_old_positions_keep_is_counted_first() {
    let objects = pg_storage::pages::counted().0;
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("hist-quiet", DbConfig::default()).await.unwrap();
    attach(&db).await;
    put(&db, T1, 0, 0, "x", 1).await;
    db.flush().await.unwrap();
    drop(db);
    s.unload("hist-quiet").await.unwrap();
    log_on(&s, &clock, 30).await;
    let left = async || objects.list("nosql/log/n1/").await.unwrap().len();
    let all = left().await;
    let st = passes(&objects, &clock, LogKept::All).await;
    assert!(st.kept_by_old >= 25 && st.kept_by_old_bytes > 0, "{st:?}");
    assert!(left().await >= st.kept_by_old, "{st:?}");
    let counted = st.kept_by_old;
    let st = passes(&objects, &clock, LogKept::Current).await;
    assert_eq!(st.kept_by_old, counted);
    assert!(left().await <= all - counted, "{all} before, {counted} counted");
}

/// A node whose whole log went counts from the beginning again, below positions that manifests still
/// name. What's written then is found after a crash, and no state of before has any of it.
#[tokio::test]
async fn a_log_that_begins_again_is_found() {
    let objects = pg_storage::pages::counted().0;
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    log_on(&s, &clock, 20).await;
    let cfg = DbConfig { history_retention_ms: 1, ..Default::default() };
    let db = s.open("hist-again", cfg).await.unwrap();
    attach(&db).await;
    put(&db, T1, 0, 0, "before", 1).await;
    db.flush().await.unwrap();
    // Its versions name a position, the last of twenty, and list nothing.
    for _ in 0..4 {
        clock.0.fetch_add(10, Ordering::SeqCst);
        db.write_manifest(true).await.unwrap();
        db.expire_history().await.unwrap();
    }
    let last = clock.0.load(Ordering::SeqCst);
    drop(db);
    s.unload("hist-again").await.unwrap();
    drop(s);
    passes(&objects, &clock, LogKept::Current).await;
    assert!(objects.list("nosql/log/n1/").await.unwrap().is_empty());
    let versions = manifest::list_versions(&objects, "hist-again").await.unwrap();
    let named = manifest::read_json(&objects, &versions.last().unwrap().1).await.unwrap().unwrap();
    assert!(named.node.is_some() && named.after_seq >= 20, "{named:?}");

    let s = store(&objects, "n1", &clock).await;
    assert_eq!(s.shipper.last_seq(), 0);
    let db = s.open("hist-again", cfg).await.unwrap();
    attach(&db).await;
    put(&db, T1, 0, 1, "after", 1).await;
    s.shipper.flush().await.unwrap();
    assert!(s.shipper.last_seq() < 20);
    drop((db, s));
    passes(&objects, &clock, LogKept::Current).await;
    let other = store(&objects, "n2", &clock).await;
    assert_eq!(found(&other, "hist-again", Some(last)).await.unwrap()[0], [(0, "before".to_string())]);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("hist-again", cfg).await.unwrap();
    attach(&db).await;
    assert_eq!(get(&db, T1, 0).await, [(0, "before".to_string()), (1, "after".to_string())]);
}

/// Columns 0 to 5 of `hist-damaged`, ten seconds apart from 2000 s, a segment each, the first three in
/// its manifest; `between` its fourth and fifth there's one of another database. Then the server was
/// killed, and the segment `damaged` (as many before the last) can't be read.
async fn with_damage(objects: &crate::Objects, clock: &Arc<TestClock>, damaged: u64) -> Arc<Store> {
    let s = store(objects, "n1", clock).await;
    let db = s.open("hist-damaged", DbConfig::default()).await.unwrap();
    attach(&db).await;
    let other = s.open("hist-between", DbConfig::default()).await.unwrap();
    attach(&other).await;
    for i in 0..6u32 {
        clock.set_s(2_000 + i as i64 * 10);
        put(&db, T1, 0, i, "x", 1).await;
        s.shipper.flush().await.unwrap();
        if i == 2 {
            db.flush().await.unwrap();
        }
        if i == 3 {
            put(&other, T1, 0, i, "x", 1).await;
            s.shipper.flush().await.unwrap();
        }
    }
    let key = manifest::segment_key("n1", s.shipper.last_seq() - damaged);
    drop((db, other, s));
    objects.put(&key, Bytes::from_static(b"damaged")).await.unwrap();
    let s = store(objects, "n2", clock).await;
    assert!(s.open("hist-damaged", DbConfig::default()).await.is_err());
    clock.set_s(3_000);
    s
}

fn columns(r: Option<Rows>) -> Option<Vec<u32>> {
    Some(r?[0].iter().map(|(c, _)| *c).collect())
}

/// A database that can't be opened, because a piece of its log is damaged, can still be put back to
/// any moment before that. One after it is refused, now and later, and nothing is written: it'd lack
/// rows and nobody would know.
#[tokio::test]
async fn a_database_with_damaged_log_is_put_back_to_before_the_damage() {
    let id = "hist-damaged";
    // (The fifth column's segment, and the last one: what was after it nobody knows.)
    for (damaged, whole) in [(1, 2_030), (0, 2_040)] {
        let objects = pg_storage::pages::counted().0;
        let clock = TestClock::new(1_000_000);
        let s = with_damage(&objects, &clock, damaged).await;
        let refused = async |id: &str, at: Option<i64>| {
            let before = objects.list("nosql/db/").await.unwrap();
            let e = match at {
                Some(t) if !id.contains('.') => s.restore_at(id, t * 1000, None).await.unwrap_err(),
                _ => s.branch(id, "hist-refused", at.map(|t| t * 1000)).await.unwrap_err(),
            };
            assert!(e.to_string().contains(&format!("whole is from {whole} ")), "{e:#}");
            assert_eq!(objects.list("nosql/db/").await.unwrap(), before, "nothing is written");
        };
        for at in [whole + 1, 2_055, 2_999] {
            refused(id, Some(at)).await;
        }
        let archive = s.restore_at(id, 2_025_000, None).await.unwrap().unwrap();
        passes(&objects, &clock, LogKept::Current).await;
        passes(&objects, &clock, LogKept::Current).await;
        let all: Vec<u32> = (0..=(whole as u32 - 2_000) / 10).collect();
        assert_eq!(columns(found(&s, id, None).await), Some(vec![0, 1, 2]));
        assert_eq!(columns(found(&s, &archive, Some(whole * 1000)).await), Some(all.clone()));
        refused(&archive, None).await;
        refused(&archive, Some(2_055)).await;
        // What's written since is whole again. The stretch before stays as it is.
        let now = clock.0.load(Ordering::SeqCst) / 1000;
        let db = s.open(id, DbConfig::default()).await.unwrap();
        attach(&db).await;
        put(&db, T1, 0, 9, "x", 1).await;
        db.flush().await.unwrap();
        drop(db);
        clock.set_s(now + 10);
        assert_eq!(columns(found(&s, id, Some((now + 5) * 1000)).await), Some(vec![0, 1, 2, 9]));
        refused(id, Some(2_055)).await;
        s.restore_at(id, whole * 1000, None).await.unwrap();
        assert_eq!(columns(found(&s, id, None).await), Some(all));
    }
}

/// A database that was put back, or made as a branch, and then only read has every moment since then,
/// until the write that's lost. What its log had before isn't what it's sent back to.
#[tokio::test]
async fn damage_after_a_quiet_time_leaves_the_quiet_time() {
    for (branch, beside) in [(false, false), (false, true), (true, false), (true, true)] {
        let case = format!("branch: {branch}, beside: {beside}");
        let objects = pg_storage::pages::counted().0;
        let clock = TestClock::new(1_000_000);
        let s = store(&objects, "n1", &clock).await;
        let db = s.open("hist-first", DbConfig::default()).await.unwrap();
        attach(&db).await;
        for i in 0..3u32 {
            clock.set_s(2_000 + i as i64 * 10);
            put(&db, T1, 0, i, "x", 1).await;
            s.shipper.flush().await.unwrap();
        }
        drop(db);
        clock.set_s(3_000);
        let id = if branch { "hist-second" } else { "hist-first" };
        match branch {
            true => s.branch("hist-first", id, Some(2_015_000)).await.unwrap(),
            false => drop(s.restore_at(id, 2_015_000, None).await.unwrap()),
        }
        let db = s.open(id, DbConfig::default()).await.unwrap();
        attach(&db).await;
        // Somebody else on the server goes on writing.
        if beside {
            clock.set_s(6_000);
            let other = s.open("hist-beside", DbConfig::default()).await.unwrap();
            attach(&other).await;
            put(&other, T1, 0, 0, "x", 1).await;
            s.shipper.flush().await.unwrap();
        }
        clock.set_s(7_000);
        put(&db, T1, 0, 9, "lost", 1).await;
        s.shipper.flush().await.unwrap();
        let key = manifest::segment_key("n1", s.shipper.last_seq());
        drop((db, s));
        objects.put(&key, Bytes::from_static(b"damaged")).await.unwrap();
        clock.set_s(8_000);
        let s = store(&objects, "n2", &clock).await;
        let whole = if beside { 6_000 } else { 3_000 };
        let e = s.restore_at(id, 7_001_000, None).await.unwrap_err();
        assert!(e.to_string().contains(&format!("whole is from {whole} ")), "{case}: {e:#}");
        s.restore_at(id, whole * 1000, None).await.unwrap_or_else(|e| panic!("{case}: {e:#}"));
        assert_eq!(columns(found(&s, id, None).await), Some(vec![0, 1]), "{case}");
    }
}

/// A new login for a database whose server is gone changes nothing about which of its states are whole.
#[tokio::test]
async fn a_new_login_after_the_damage_makes_nothing_whole() {
    let objects = pg_storage::pages::counted().0;
    let clock = TestClock::new(1_000_000);
    let s = with_damage(&objects, &clock, 1).await;
    clock.set_s(5_000);
    s.sign_in_with("hist-damaged", Login { role: "admin".into(), hash: "h".into(), own: true }).await.unwrap();
    for at in [2_055, 4_000, 5_000] {
        let e = s.restore_at("hist-damaged", at * 1000, None).await.unwrap_err();
        assert!(e.to_string().contains("whole is from 2030 "), "{at}: {e:#}");
    }
    s.restore_at("hist-damaged", 2_030_000, None).await.unwrap();
    assert_eq!(columns(found(&s, "hist-damaged", None).await), Some(vec![0, 1, 2, 3]));
}

/// Damage in a segment that had nothing of the database takes no moment from it.
#[tokio::test]
async fn damage_that_had_nothing_of_a_database_takes_nothing_from_it() {
    let objects = pg_storage::pages::counted().0;
    let clock = TestClock::new(1_000_000);
    let s = with_damage(&objects, &clock, 2).await;
    let archive = s.restore_at("hist-damaged", 2_055_000, None).await.unwrap().unwrap();
    for id in ["hist-damaged", &archive] {
        assert_eq!(columns(found(&s, id, None).await), Some((0..6).collect()), "{id}");
    }
}

/// A manifest may list a segment that was stored while it was being written, past its own `next_lsn`.
/// The archive has its row, and the state from before doesn't get it back.
#[tokio::test]
async fn a_segment_past_the_manifests_own_end_is_archived_and_not_replayed() {
    let objects = pg_storage::pages::counted().0;
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("hist-past", DbConfig::default()).await.unwrap();
    attach(&db).await;
    for i in 0..3u32 {
        clock.set_s(2_000 + i as i64 * 10);
        put(&db, T1, 0, i, "x", 1).await;
        s.shipper.flush().await.unwrap();
    }
    db.write_manifest(false).await.unwrap();
    drop((db, s));
    let mut m = manifest::read_manifest(&objects, "hist-past").await.unwrap().unwrap();
    m.next_lsn = m.segments.iter().map(|s| s.last_lsn).max().unwrap();
    objects.put(&manifest::manifest_key("hist-past"), Bytes::from(serde_json::to_vec(&m).unwrap())).await.unwrap();
    let s = store(&objects, "n2", &clock).await;
    let archive = s.restore_at("hist-past", 2_015_000, None).await.unwrap().unwrap();
    assert_eq!(columns(found(&s, "hist-past", None).await), Some(vec![0, 1]));
    assert_eq!(columns(found(&s, &archive, None).await), Some(vec![0, 1, 2]));
    let db = s.open("hist-past", DbConfig::default()).await.unwrap();
    attach(&db).await;
    assert_eq!(get(&db, T1, 0).await.iter().map(|(c, _)| *c).collect::<Vec<_>>(), [0, 1]);
}

/// The stored manifest `key` as a server from before `logged_ms` would have written it.
async fn as_an_older_server(objects: &crate::Objects, key: &str) {
    let mut m: serde_json::Value = serde_json::from_slice(&objects.get(key).await.unwrap().unwrap()).unwrap();
    m.as_object_mut().unwrap().remove("logged_ms");
    objects.put(key, Bytes::from(m.to_string())).await.unwrap();
}

/// Writes, and everything that rewrites a manifest without one: flushes, unloads, logins, resets,
/// restores and openings, on servers that come and go, some of them older ones, with quiet times in
/// between. Then the server is
/// killed, a piece of its log is damaged, and what rewrites a manifest goes on. Whatever moment the
/// database is put back to afterwards, it has the rows it had at that moment, or it's refused.
#[tokio::test]
async fn no_state_lacks_a_row_without_saying_so() {
    let (mut same, mut refused, mut later) = (0, 0, 0);
    for seed in 0..60u64 {
        let mut rng = StdRng::seed_from_u64(seed);
        let objects = pg_storage::pages::counted().0;
        let clock = TestClock::new(1_000_000);
        let mut at = 2_000;
        let (mut server, id) = (0, "hist-main");
        let login = || Login { role: "admin".into(), hash: "h".into(), own: false };
        let mut s = store(&objects, "n0", &clock).await;
        attach(&s.open("hist-parent", DbConfig::default()).await.unwrap()).await;
        let steps = rng.gen_range(10..60);
        // The second table is made somewhere on the way.
        let both = rng.gen_range(0..steps);
        s.open(id, DbConfig::default()).await.unwrap().table(T1, TableOptions::default()).await.unwrap();
        for op in 0..steps {
            at += if rng.gen_bool(0.1) { rng.gen_range(600..90_000) } else { rng.gen_range(1..20) };
            // (Within the second, since the moment that's named is a whole one.)
            clock.0.store(at * 1000 + rng.gen_range(0..900), Ordering::SeqCst);
            let back = (at - rng.gen_range(0..3_000).min(at - 2_000)) * 1000;
            // Towards the end the log and the tables are written out in every order.
            let what = if op + 8 > steps { [0, 0, 11, 15, 15, 18, 19, 21][rng.gen_range(0..8)] } else { rng.gen_range(0..28) };
            match what {
                0..=9 => {
                    let db = s.open(id, DbConfig::default()).await.unwrap();
                    db.table(T1, TableOptions::default()).await.unwrap();
                    if op >= both {
                        db.table(T2, TableOptions::default()).await.unwrap();
                    }
                    // (A moment of its own: one that a manifest is from as well can't be told apart.)
                    clock.0.fetch_add(1, Ordering::SeqCst);
                    put(&db, if op < both || rng.gen_bool(0.7) { T1 } else { T2 }, rng.gen_range(0..KEYS), rng.gen_range(0..8), &format!("{op}"), op).await;
                }
                10..=12 => {
                    let db = s.open("hist-parent", DbConfig::default()).await.unwrap();
                    attach(&db).await;
                    clock.0.fetch_add(1, Ordering::SeqCst);
                    put(&db, T1, 0, 1, "parent", op).await;
                    s.shipper.flush().await.unwrap();
                }
                13..=17 => s.shipper.flush().await.unwrap(),
                18 => s.open(id, DbConfig::default()).await.unwrap().flush().await.unwrap(),
                19 => s.write_manifests(false).await.unwrap(),
                20 => drop(s.unload(id).await.unwrap()),
                21 => s.sign_in_with(id, login()).await.unwrap(),
                22 => drop(s.restore_at(id, back, None).await),
                23 => s.rebranch("hist-parent", id, None, None, None).await.unwrap(),
                24 => drop(s.open(id, DbConfig::default()).await.unwrap()),
                25 => {
                    s.unload(id).await.unwrap();
                    as_an_older_server(&objects, &manifest::manifest_key(id)).await;
                }
                _ => {
                    // The next server; this one is killed, or unloads what it has.
                    if rng.gen_bool(0.5) {
                        s.unload(id).await.unwrap();
                        s.unload("hist-parent").await.unwrap();
                    }
                    server += 1;
                    s = store(&objects, &format!("n{}", server % 2), &clock).await;
                }
            }
        }
        // What nobody stored is lost with the server, and no damage.
        drop(s);
        // Each of its manifests may be an older server's.
        if rng.gen_bool(0.3) {
            let versions = manifest::list_versions(&objects, id).await.unwrap().into_iter().map(|(_, key)| key);
            for key in versions.chain([manifest::manifest_key(id)]) {
                if rng.gen_bool(0.5) {
                    as_an_older_server(&objects, &key).await;
                }
            }
        }
        at += 1_000;
        clock.set_s(at);
        let other = store(&objects, "other", &clock).await;
        let mut moments: BTreeSet<i64> = (0..40).map(|_| rng.gen_range(2_000_000..at * 1000)).collect();
        // Around the last writes, where it matters.
        moments.extend((0..40).map(|_| rng.gen_range((at - 1_200).max(2_000) * 1000..(at - 990) * 1000)));
        moments.insert(at * 1000 - 1);
        let mut before = BTreeMap::new();
        for t in moments {
            before.insert(t, found(&other, id, Some(t)).await);
        }

        // The damage: after the manifest, or there's nothing that only the log has.
        let m = manifest::read_manifest(&objects, id).await.unwrap().unwrap();
        let Some(node) = &m.node else { continue };
        let after: Vec<String> = objects.list_after(&manifest::log_prefix(node), &manifest::segment_key(node, m.after_seq)).await.unwrap().into_iter().map(|(k, _)| k).collect();
        if after.is_empty() {
            continue;
        }
        later += 1;
        for _ in 0..rng.gen_range(1..3) {
            objects.put(&after[rng.gen_range(0..after.len())], Bytes::from_static(b"damaged")).await.unwrap();
        }
        // It's tried, and somebody gives it a login, before it's put back.
        for _ in 0..rng.gen_range(0..4) {
            at += rng.gen_range(1..500);
            clock.set_s(at);
            match rng.gen_bool(0.5) {
                true => other.sign_in_with(id, login()).await.unwrap(),
                false => {
                    if other.open(id, DbConfig::default()).await.is_ok() {
                        other.unload(id).await.unwrap();
                    }
                }
            }
        }
        // To where it goes, twice: what a restore noted has to hold for the next.
        for round in 0..2 {
            for (t, rows) in &before {
                let on = store(&objects, "asks", &clock).await;
                match on.branch(id, "looked-at", Some(*t)).await {
                    Err(e) => {
                        assert!(e.to_string().contains("that is whole") || e.to_string().contains("older than") || round == 0, "seed {seed}, {t}: {e:#}");
                        refused += 1;
                        // The moment that's named is one that works.
                        let told = e.to_string();
                        if let Some(named) = told.split("whole is from ").nth(1).and_then(|t| t.split(' ').next()) {
                            let named: i64 = named.parse().unwrap();
                            assert!(named * 1000 < *t, "seed {seed}, {t}: {told}");
                            on.branch(id, "named", Some(named * 1000)).await.unwrap_or_else(|e| panic!("seed {seed}, {t}: {told}, but then: {e:#}"));
                            on.delete_database("named").await.unwrap();
                        }
                    }
                    Ok(()) => {
                        let got = match on.open("looked-at", DbConfig::default()).await {
                            Ok(db) => {
                                attach(&db).await;
                                Some(rows_of(&db).await)
                            }
                            // (Straight from the damaged one, as long as nobody put it back: it says so.)
                            Err(_) => None,
                        };
                        assert!(got.is_some() || round == 0, "seed {seed}, {t}: it can't be opened");
                        if let Some(got) = got {
                            assert_eq!(&Some(got), rows, "seed {seed}, {t}, round {round}");
                            same += 1;
                        }
                        on.abandon("looked-at").await;
                        on.delete_database("looked-at").await.unwrap();
                    }
                }
            }
            at += 10;
            clock.set_s(at);
            let mut put_back = false;
            for t in before.keys() {
                if other.restore_at(id, *t, None).await.is_ok() {
                    put_back = true;
                    break;
                }
            }
            if !put_back {
                break;
            }
        }
    }
    assert!(same > 300 && refused > 100 && later > 10, "{same} moments have their rows, {refused} are refused, {later} logs were damaged");
}

/// A branch that read its parent before both passes isn't written after them: it could list what went.
#[tokio::test]
async fn a_branch_that_took_longer_than_the_passes_is_refused() {
    for again in [false, true] {
        let (parent, id) = (format!("hist-slow-{again}"), "hist-slow-branch");
        let objects = pg_storage::pages::counted().0;
        let clock = TestClock::new(1_000_000);
        let s = store(&objects, "n1", &clock).await;
        let db = s.open(&parent, DbConfig::default()).await.unwrap();
        attach(&db).await;
        if again {
            s.branch(&parent, id, None).await.unwrap();
        }
        put(&db, T1, 0, 1, "x", 1).await;
        let there = manifest::read_manifest(&objects, id).await.unwrap();
        let branch = {
            let (s, parent) = (s.clone(), parent.clone());
            move || {
                let (s, parent) = (s.clone(), parent.clone());
                async move { if again { s.rebranch(&parent, id, None, None, None).await } else { s.branch(&parent, id, None).await } }
            }
        };
        let held = crate::failpoint::hold(&format!("source:{parent}"));
        let slow = tokio::spawn(branch());
        super::persist::came(&held, 1).await;
        passes(&objects, &clock, LogKept::Current).await;
        held.let_all();
        let e = slow.await.unwrap().unwrap_err();
        assert!(e.is::<pg_storage::Passing>() && e.to_string().contains("try again"), "{e:#}");
        assert_eq!(manifest::read_manifest(&objects, id).await.unwrap(), there, "as it was");
        branch().await.unwrap();
        assert_eq!(found(&s, id, None).await.unwrap()[0], [(1, "x".to_string())]);
    }
}
