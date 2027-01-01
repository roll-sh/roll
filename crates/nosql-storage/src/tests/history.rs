//! What garbage collection leaves of the log: every state a database can go back to keeps its rows.

use super::persist::{T1, T2, attach, get, put, store};
use super::*;
use crate::db::DbConfig;
use crate::gc::{GcStats, LogKept, collect_garbage};
use crate::manifest;
use crate::store::Store;
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

const KEYS: u32 = 3;
const HOUR: Duration = Duration::from_secs(3600);

type Rows = Vec<Vec<(u32, String)>>;

async fn rows(db: &crate::db::Database) -> Rows {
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
    let r = rows(&copy).await;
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
            assert_eq!(Some(rows(&db).await), before[&(id.clone(), None)], "seed {seed}: {id} opened");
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
        if !killed {
            assert_eq!(found(&other, &archive, None).await.unwrap()[0].len(), 20, "the state it replaced");
        }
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
