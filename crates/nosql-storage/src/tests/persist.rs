//! Persistence: commit log shipping and durability modes, manifests and history, crash
//! recovery, branches, point-in-time restore, garbage collection.

use super::*;
use crate::cache::CacheConfig;
use crate::db::{Database, DbConfig};
use crate::log::{Durability, LogConfig};
use crate::manifest;
use crate::store::{Store, StoreConfig};
use std::time::Duration;

pub(super) const T1: TableId = TableId(0x1111);
pub(super) const T2: TableId = TableId(0x2222);
const NOW: i64 = 2_000_000;

pub(super) async fn store(objects: &crate::Objects, node: &str, clock: &Arc<TestClock>) -> Arc<Store> {
    Store::start(
        objects.clone(),
        StoreConfig {
            node: node.into(),
            cache: CacheConfig { memory_bytes: 4 << 20, ..Default::default() },
            log: LogConfig { flush_interval: Duration::from_secs(3600), ..Default::default() },
            memtable_budget_bytes: 64 << 20,
            maintenance_interval: Duration::from_secs(3600),
            manifest_interval: Duration::from_secs(3600),
            auto_compaction: false,
            clock: Some(clock.clock()),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

pub(super) async fn put(db: &Database, t: TableId, k: u32, c: u32, v: &str, ts: i64) {
    db.get_table(t).unwrap().apply(PartitionUpdate::new(key(k)).with_row(row(c, ts, v))).await.unwrap();
}

pub(super) async fn get(db: &Database, t: TableId, k: u32) -> Vec<(u32, String)> {
    let table = db.get_table(t).unwrap();
    match read(&table, key(k), NOW).await {
        Some(p) => p.rows.iter().map(|r| (u32::from_be_bytes(r.clustering.get(0).unwrap()[..].try_into().unwrap()), value(r, 1).unwrap_or_default())).collect(),
        None => Vec::new(),
    }
}

pub(super) async fn attach(db: &Database) {
    db.table(T1, TableOptions::default()).await.unwrap();
    db.table(T2, TableOptions::default()).await.unwrap();
}

#[tokio::test]
async fn write_flush_unload_reopen() {
    let objects = crate::test_objects("persist-reopen");
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("d1", DbConfig::default()).await.unwrap();
    attach(&db).await;
    put(&db, T1, 1, 1, "a", 1).await;
    put(&db, T2, 1, 1, "other", 1).await;
    db.get_table(T1).unwrap().flush().await.unwrap();
    put(&db, T1, 1, 2, "b", 1).await;
    assert!(s.unload("d1").await.unwrap());
    assert!(s.get("d1").is_none());
    let m = manifest::read_manifest(&objects, "d1").await.unwrap().unwrap();
    assert!(m.node.is_none(), "clean unload");
    assert_eq!(m.tables[&T1].sstables.len(), 2);
    let db = s.open("d1", DbConfig::default()).await.unwrap();
    attach(&db).await;
    assert_eq!(get(&db, T1, 1).await, vec![(1, "a".into()), (2, "b".into())]);
    assert_eq!(get(&db, T2, 1).await, vec![(1, "other".into())]);
    // Nothing to replay: everything was flushed at unload.
    assert!(db.get_table(T1).unwrap().memtables_empty());
}

#[tokio::test]
async fn crash_recovery_replays_shipped_frames() {
    let objects = crate::test_objects("persist-crash");
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("d1", DbConfig::default()).await.unwrap();
    attach(&db).await;
    put(&db, T1, 1, 1, "flushed", 1).await;
    db.get_table(T1).unwrap().flush().await.unwrap();
    put(&db, T1, 1, 2, "shipped", 1).await;
    put(&db, T2, 7, 1, "shipped-too", 1).await;
    s.shipper.flush().await.unwrap();
    // Not yet shipped when the node dies (async durability: acknowledged, then lost).
    put(&db, T1, 1, 3, "lost", 1).await;
    drop(db);
    drop(s);
    // The same node restarts: the manifest doesn't list the last segment, the scan finds it.
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("d1", DbConfig::default()).await.unwrap();
    attach(&db).await;
    assert_eq!(get(&db, T1, 1).await, vec![(1, "flushed".into()), (2, "shipped".into())]);
    assert_eq!(get(&db, T2, 7).await, vec![(1, "shipped-too".into())]);
    // New writes continue after the replayed positions.
    put(&db, T1, 1, 4, "after", 1).await;
    s.shipper.flush().await.unwrap();
    drop(db);
    drop(s);
    // Another node takes over after a second crash.
    let s2 = store(&objects, "n2", &clock).await;
    let db = s2.open("d1", DbConfig::default()).await.unwrap();
    attach(&db).await;
    assert_eq!(get(&db, T1, 1).await, vec![(1, "flushed".into()), (2, "shipped".into()), (4, "after".into())]);
    s2.unload("d1").await.unwrap();
    let db = s2.open("d1", DbConfig::default()).await.unwrap();
    attach(&db).await;
    assert_eq!(get(&db, T1, 1).await.len(), 3);
}

/// Two nodes that both believe they own a database (a lease that lapsed under a node that kept
/// running): the one that opened it last wins, and the other can't commit anything to it: no
/// manifest write, no flush, no compaction, no acknowledged `sync` write.
#[tokio::test]
async fn a_second_opener_fences_the_first() {
    let objects = crate::test_objects("persist-fence");
    let clock = TestClock::new(1_000_000);
    let s1 = store(&objects, "n1", &clock).await;
    let s2 = store(&objects, "n2", &clock).await;
    let db1 = s1.open("d1", DbConfig { durability: Durability::Sync, ..Default::default() }).await.unwrap();
    attach(&db1).await;
    put(&db1, T1, 1, 1, "before", 1).await;
    // n2 takes the database over while n1 still runs.
    let db2 = s2.open("d1", DbConfig::default()).await.unwrap();
    attach(&db2).await;
    assert_eq!(get(&db2, T1, 1).await, vec![(1, "before".into())], "the acknowledged sync write is replayed");
    // n1's next sync write isn't acknowledged: its manifest is no longer its own.
    let t = db1.get_table(T1).unwrap();
    let late = t.apply(PartitionUpdate::new(key(1)).with_row(row(2, 1, "late"))).await;
    assert!(late.is_err_and(|e| manifest::is_fenced(&e)));
    assert!(db1.is_fenced());
    assert!(db1.write_manifest(false).await.is_err_and(|e| manifest::is_fenced(&e)));
    assert!(t.apply(PartitionUpdate::new(key(1)).with_row(row(3, 1, "refused"))).await.is_err(), "closed to writes");
    assert!(s1.abandon("d1").await);
    assert!(s1.get("d1").is_none());
    // n2 carries on and its state is the database's.
    put(&db2, T1, 1, 4, "n2", 1).await;
    db2.flush().await.unwrap();
    s2.unload("d1").await.unwrap();
    let db = s1.open("d1", DbConfig::default()).await.unwrap();
    attach(&db).await;
    assert_eq!(get(&db, T1, 1).await, vec![(1, "before".into()), (4, "n2".into())]);

    // Two opens racing for one manifest: whichever order they land in, one of them can write.
    s1.unload("d1").await.unwrap();
    let s3 = store(&objects, "n3", &clock).await;
    let (a, b) = tokio::join!(s2.open("d1", DbConfig::default()), s3.open("d1", DbConfig::default()));
    let mut writers = 0;
    for r in [a, b] {
        match r {
            Ok(db) => writers += db.write_manifest(false).await.is_ok() as u32,
            Err(e) => assert!(manifest::is_fenced(&e), "{e:#}"),
        }
    }
    assert_eq!(writers, 1);
}

/// What a node still holds of a database another node has had since is nothing to make a branch of,
/// or to expire history by: the branch is of what's stored, the history the owner keeps stays, and
/// the node's other databases' manifests are written all the same.
#[tokio::test]
async fn a_copy_another_node_has_taken_over_holds_nothing_up() {
    let objects = crate::test_objects("persist-stale");
    let clock = TestClock::new(1_000_000);
    let s1 = store(&objects, "n1", &clock).await;
    let s2 = store(&objects, "n2", &clock).await;
    for id in ["branched", "expired"] {
        // Kept for a day by its owner; the copy has the setting from before.
        let db1 = s1.open(id, DbConfig { history_retention_ms: 1, ..Default::default() }).await.unwrap();
        attach(&db1).await;
        put(&db1, T1, 1, 1, "before", 1).await;
        s1.shipper.flush().await.unwrap();
        let db2 = s2.open(id, DbConfig { history_retention_ms: 86_400_000, ..Default::default() }).await.unwrap();
        attach(&db2).await;
        put(&db2, T1, 1, 2, "since", 1).await;
        for _ in 0..3 {
            clock.0.fetch_add(1_000, Ordering::SeqCst);
            db2.write_manifest(true).await.unwrap();
        }
        db2.flush().await.unwrap();
    }

    s1.branch("branched", "child", None).await.expect("a branch of what's stored");
    let child = s1.open("child", DbConfig::default()).await.unwrap();
    attach(&child).await;
    assert_eq!(get(&child, T1, 1).await, vec![(1, "before".into()), (2, "since".into())]);

    let others: Vec<String> = (0..4).map(|i| format!("other-{i}")).collect();
    for id in &others {
        let db = s1.open(id, DbConfig::default()).await.unwrap();
        attach(&db).await;
        put(&db, T1, 1, 1, "x", 1).await;
    }
    s1.shipper.flush().await.unwrap();
    clock.0.fetch_add(60_000, Ordering::SeqCst);
    let versions = manifest::list_versions(&objects, "expired").await.unwrap();
    assert!(versions.len() > 3);
    let written = s1.write_manifests(true).await;
    assert_eq!(manifest::list_versions(&objects, "expired").await.unwrap(), versions, "another node's history");
    written.unwrap();
    for id in &others {
        assert!(!s1.get(id).unwrap().is_dirty(), "{id} wasn't written");
    }
}

#[tokio::test]
async fn sync_durability_waits_for_the_segment() {
    let objects = crate::test_objects("persist-sync");
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("d1", DbConfig { durability: Durability::Sync, ..Default::default() }).await.unwrap();
    attach(&db).await;
    // The ship interval is an hour: a sync write kicks the shipper and returns once stored.
    tokio::time::timeout(Duration::from_secs(10), put(&db, T1, 1, 1, "durable", 1)).await.expect("sync write completes");
    assert!(!objects.list("nosql/log/n1/").await.unwrap().is_empty());
    drop(db);
    drop(s);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("d1", DbConfig::default()).await.unwrap();
    attach(&db).await;
    assert_eq!(get(&db, T1, 1).await, vec![(1, "durable".into())]);
}

/// However much a node has logged, its next start and the open of a database it still had then ask
/// for a few pages of the log's listing.
#[tokio::test]
async fn a_long_log_is_not_listed_whole() {
    let (objects, asked) = pg_storage::pages::counted();
    for seq in 1..=100_000 {
        objects.put(&manifest::segment_key("n1", seq), Bytes::new()).await.unwrap();
    }
    let pages = || asked.swap(0, std::sync::atomic::Ordering::SeqCst);
    let clock = TestClock::new(1_000_000);
    pages();
    let s = store(&objects, "n1", &clock).await;
    let n = pages();
    assert!(n <= 20, "{n} pages for a start");
    assert_eq!(s.shipper.last_seq(), 100_000);
    let db = s.open("d1", DbConfig { durability: Durability::Sync, ..Default::default() }).await.unwrap();
    attach(&db).await;
    put(&db, T1, 1, 1, "kept", 1).await;
    drop(db);
    drop(s);
    let s = store(&objects, "n1", &clock).await;
    assert!(s.shipper.last_seq() > 100_000);
    pages();
    let db = s.open("d1", DbConfig::default()).await.unwrap();
    let n = pages();
    assert!(n <= 5, "{n} pages for an open");
    attach(&db).await;
    assert_eq!(get(&db, T1, 1).await, vec![(1, "kept".into())]);
    pages();
    s.branch("d1", "d2", None).await.unwrap();
    let n = pages();
    assert!(n <= 5, "{n} pages for a branch");
}

#[tokio::test]
async fn shipper_retries_until_stored() {
    let objects = crate::test_objects("persist-retry");
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("d1", DbConfig { durability: Durability::Sync, ..Default::default() }).await.unwrap();
    attach(&db).await;
    s.shipper.fail.store(true, std::sync::atomic::Ordering::SeqCst);
    let db2 = db.clone();
    let w = tokio::spawn(async move { put(&db2, T1, 1, 1, "x", 1).await });
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!w.is_finished(), "a sync write isn't acknowledged before its segment is stored");
    s.shipper.fail.store(false, std::sync::atomic::Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(10), w).await.unwrap().unwrap();
}

#[tokio::test]
async fn frames_of_unattached_tables_survive() {
    let objects = crate::test_objects("persist-pending");
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("d1", DbConfig::default()).await.unwrap();
    attach(&db).await;
    put(&db, T1, 1, 1, "one", 1).await;
    put(&db, T2, 1, 1, "two", 1).await;
    s.shipper.flush().await.unwrap();
    drop(db);
    drop(s);
    // Reopen, attach only T1, unload: T2's frames must stay replayable.
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("d1", DbConfig::default()).await.unwrap();
    db.table(T1, TableOptions::default()).await.unwrap();
    s.unload("d1").await.unwrap();
    let db = s.open("d1", DbConfig::default()).await.unwrap();
    attach(&db).await;
    assert_eq!(get(&db, T1, 1).await, vec![(1, "one".into())]);
    assert_eq!(get(&db, T2, 1).await, vec![(1, "two".into())]);
}

#[tokio::test]
async fn batches_truncate_and_drop() {
    let objects = crate::test_objects("persist-ddl");
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("d1", DbConfig::default()).await.unwrap();
    attach(&db).await;
    db.apply_batch(vec![(T1, PartitionUpdate::new(key(1)).with_row(row(1, 1, "b1"))), (T2, PartitionUpdate::new(key(1)).with_row(row(1, 1, "b2")))]).await.unwrap();
    assert_eq!(get(&db, T1, 1).await.len(), 1);
    assert_eq!(get(&db, T2, 1).await.len(), 1);
    db.flush().await.unwrap();
    put(&db, T1, 2, 1, "unflushed", 1).await;
    s.shipper.flush().await.unwrap();
    db.truncate(T1).await.unwrap();
    assert!(get(&db, T1, 1).await.is_empty());
    assert!(get(&db, T1, 2).await.is_empty());
    put(&db, T1, 3, 1, "after-truncate", 1).await;
    s.shipper.flush().await.unwrap();
    db.drop_table(T2).await.unwrap();
    assert!(db.table(T2, TableOptions::default()).await.is_err());
    drop(db);
    drop(s);
    // After a crash, truncated frames don't come back, later ones do; the drop sticks.
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("d1", DbConfig::default()).await.unwrap();
    db.table(T1, TableOptions::default()).await.unwrap();
    assert!(get(&db, T1, 1).await.is_empty());
    assert!(get(&db, T1, 2).await.is_empty());
    assert_eq!(get(&db, T1, 3).await, vec![(1, "after-truncate".into())]);
    assert!(db.table(T2, TableOptions::default()).await.is_err());
    let m = db.manifest();
    assert!(m.tables[&T1].truncated_ms.is_some());
    assert!(m.dropped.contains(&T2));
}

#[tokio::test]
async fn branches_are_zero_copy_and_isolated() {
    let objects = crate::test_objects("persist-branch");
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("parent", DbConfig::default()).await.unwrap();
    attach(&db).await;
    put(&db, T1, 1, 1, "in-sstable", 1).await;
    db.flush().await.unwrap();
    put(&db, T1, 1, 2, "in-log", 1).await;
    put(&db, T2, 5, 5, "t2", 1).await;
    let before: Vec<(String, u64)> = objects.list("nosql/db/").await.unwrap();
    s.branch("parent", "child", None).await.unwrap();
    let after: Vec<(String, u64)> = objects.list("nosql/db/").await.unwrap();
    let new: Vec<&(String, u64)> = after.iter().filter(|o| !before.contains(o)).collect();
    assert!(new.iter().all(|(k, _)| k.ends_with(".json")), "only manifests written: {new:?}");
    assert!(new.iter().any(|(k, _)| k == "nosql/db/child/manifest.json"));
    let child_m = manifest::read_manifest(&objects, "child").await.unwrap().unwrap();
    assert!(child_m.tables[&T1].sstables[0].key.starts_with("nosql/db/parent/sst/"), "references the parent's SSTables");
    let child = s.open("child", DbConfig::default()).await.unwrap();
    attach(&child).await;
    assert_eq!(get(&child, T1, 1).await, vec![(1, "in-sstable".into()), (2, "in-log".into())]);
    assert_eq!(get(&child, T2, 5).await, vec![(5, "t2".into())]);
    // Isolation both ways.
    put(&child, T1, 1, 3, "child-only", 1).await;
    put(&db, T1, 1, 4, "parent-only", 1).await;
    assert_eq!(get(&child, T1, 1).await.len(), 3);
    assert!(!get(&child, T1, 1).await.iter().any(|(_, v)| v == "parent-only"));
    assert!(!get(&db, T1, 1).await.iter().any(|(_, v)| v == "child-only"));
    // The child's own flushes go under its own prefix; base frames are done with after it.
    child.flush().await.unwrap();
    let m = child.manifest();
    assert!(m.tables[&T1].base_done);
    assert!(m.tables[&T1].sstables.iter().any(|s| s.key.starts_with("nosql/db/child/sst/")));
    // A branch of the branch, after the child unloads.
    s.unload("child").await.unwrap();
    s.branch("child", "grandchild", None).await.unwrap();
    let g = s.open("grandchild", DbConfig::default()).await.unwrap();
    attach(&g).await;
    assert_eq!(get(&g, T1, 1).await, vec![(1, "in-sstable".into()), (2, "in-log".into()), (3, "child-only".into())]);
    assert_eq!(get(&g, T2, 5).await.len(), 1);
    assert!(s.branch("parent", "child", None).await.is_err(), "existing id");
}

/// A structure-only branch has the tables to keep and no row of any other: not from the parent's
/// SSTables, not from its log, not of a table made after the manifest it starts from, and not in
/// what it's branched or restored from later.
#[tokio::test]
async fn structure_branches_never_hold_the_other_tables_rows() {
    const T3: TableId = TableId(0x3333);
    let objects = crate::test_objects("persist-structure");
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("parent", DbConfig::default()).await.unwrap();
    attach(&db).await;
    clock.set_s(1_000);
    put(&db, T1, 1, 1, "schema", 1).await;
    put(&db, T2, 1, 1, "row", 1).await;
    db.flush().await.unwrap();
    clock.set_s(2_000);
    put(&db, T1, 1, 2, "schema-in-log", 2).await;
    put(&db, T2, 1, 2, "row-in-log", 2).await;
    db.table(T3, TableOptions::default()).await.unwrap();
    put(&db, T3, 1, 1, "late-row", 2).await;
    s.shipper.flush().await.unwrap();
    clock.set_s(4_000);
    let keep = [T1].into();
    for (name, at) in [("now", None), ("then", Some(2_500_000)), ("older-server", Some(2_500_000))] {
        // What a whole branch has there, so the emptiness below means something.
        let whole = format!("whole-{name}");
        s.branch("parent", &whole, at).await.unwrap();
        let w = s.open(&whole, DbConfig::default()).await.unwrap();
        attach(&w).await;
        w.table(T3, TableOptions::default()).await.unwrap();
        assert_eq!((get(&w, T1, 1).await.len(), get(&w, T2, 1).await.len(), get(&w, T3, 1).await.len()), (2, 2, 1), "{name}");

        s.branch_structure("parent", name, at, &keep).await.unwrap();
        if name == "older-server" {
            // One that doesn't know `only` drops it from what it writes.
            let (mut m, read) = manifest::read_manifest_versioned(&objects, name).await.unwrap().unwrap();
            m.bases.iter_mut().for_each(|b| b.only = None);
            manifest::swap_manifest(&objects, name, &m, true, Some(&read)).await.unwrap();
        }
        let c = s.open(name, DbConfig::default()).await.unwrap();
        attach(&c).await;
        c.table(T3, TableOptions::default()).await.unwrap();
        assert_eq!(get(&c, T1, 1).await, vec![(1, "schema".into()), (2, "schema-in-log".into())], "{name}");
        assert!(get(&c, T2, 1).await.is_empty() && get(&c, T3, 1).await.is_empty(), "{name}");
        // Its own rows stay, also asleep, and in a branch of it.
        put(&c, T2, 1, 3, "own", 3).await;
        s.unload(name).await.unwrap();
        let child = format!("{name}-child");
        s.branch(name, &child, None).await.unwrap();
        for id in [name, child.as_str()] {
            let c = s.open(id, DbConfig::default()).await.unwrap();
            attach(&c).await;
            c.table(T3, TableOptions::default()).await.unwrap();
            assert_eq!(get(&c, T2, 1).await, vec![(3, "own".into())], "{id}");
            assert!(get(&c, T3, 1).await.is_empty(), "{id}");
            assert_eq!(get(&c, T1, 1).await.len(), 2, "{id}");
        }
        // No version of its manifest names an SSTable with rows of the parent's.
        for (_, key) in manifest::list_versions(&objects, name).await.unwrap() {
            let m = manifest::read_json(&objects, &key).await.unwrap().unwrap();
            assert!(m.tables.iter().all(|(t, e)| *t == T1 || e.sstables.iter().all(|x| !x.key.starts_with("nosql/db/parent/"))), "{key}");
        }
        // Back to the moment it was made.
        s.restore_at(name, 4_000_000, None).await.unwrap();
        let c = s.open(name, DbConfig::default()).await.unwrap();
        attach(&c).await;
        assert!(!get(&c, T2, 1).await.iter().any(|(_, v)| v.starts_with("row")), "{name}");
    }
}

/// A structure-only branch is deleted and made again in a reset. Versions a delete that was cut off
/// left behind have higher numbers than the new ones, and it never goes back to one of them.
#[tokio::test]
async fn a_structure_branch_never_goes_back_to_an_earlier_life() {
    let objects = crate::test_objects("persist-earlier-life");
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("parent", DbConfig::default()).await.unwrap();
    attach(&db).await;
    put(&db, T2, 1, 1, "row", 1).await;
    db.flush().await.unwrap();
    // Made as a whole copy, by a server from before the mark or with a mark of its own.
    for (name, mark, t) in [("unmarked", None, 2_000), ("marked", Some(12_000_000), 12_000)] {
        clock.set_s(t);
        s.branch("parent", name, None).await.unwrap();
        let earlier = manifest::Manifest { structure: mark, ..manifest::read_manifest(&objects, name).await.unwrap().unwrap() };
        s.delete_database(name).await.unwrap();
        clock.set_s(t + 1_000);
        s.branch_structure("parent", name, None, &[T1].into()).await.unwrap();
        for version in 4..=9 {
            let left = manifest::Manifest { version, ..earlier.clone() };
            objects.put(&manifest::version_key(name, version), serde_json::to_vec(&left).unwrap().into()).await.unwrap();
        }
        clock.set_s(t + 2_000);
        let between = (t + 1_500) * 1_000;
        let c = s.open(name, DbConfig { structure_only: true, ..Default::default() }).await.unwrap();
        attach(&c).await;
        put(&c, T2, 1, 2, "own", 2).await;
        s.unload(name).await.unwrap();
        assert!(s.restore_at(name, between, None).await.is_err(), "{name}");
        assert!(s.branch(name, &format!("{name}-child"), Some(between)).await.is_err(), "{name}");
        let c = s.open(name, DbConfig { structure_only: true, ..Default::default() }).await.unwrap();
        attach(&c).await;
        assert_eq!(get(&c, T2, 1).await, vec![(2, "own".into())], "{name}: a refused restore leaves it as it was");
    }
}

/// A branch made again has its parent's rows and none of its own, flushed or only logged, also after a
/// crash. Nothing leads back to before, and it's done although its numbered copy can't be stored.
#[tokio::test]
async fn a_branch_made_again_has_nothing_of_its_own() {
    let objects = crate::test_objects("persist-made-again");
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("parent", DbConfig::default()).await.unwrap();
    attach(&db).await;
    put(&db, T1, 1, 1, "parent", 1).await;
    let name = "madeagain";
    s.branch("parent", name, None).await.unwrap();
    for (t, copy_fails) in [(2_000, false), (3_000, true)] {
        clock.set_s(t);
        let b = s.open(name, DbConfig::default()).await.unwrap();
        attach(&b).await;
        put(&b, T1, 1, 2, "flushed", 2).await;
        b.flush().await.unwrap();
        put(&b, T1, 1, 3, "logged", 3).await;
        // Its log is stored and its tables aren't flushed: a crash.
        b.checkpoint().await.unwrap();
        drop(b);
        assert!(s.abandon(name).await);
        // Left by a deletion that broke off, in a life with more states than this one.
        let before = manifest::read_manifest(&objects, name).await.unwrap().unwrap();
        let last = before.version + 40;
        let left = manifest::Manifest { version: last, ..before };
        objects.put(&manifest::version_key(name, last), serde_json::to_vec(&left).unwrap().into()).await.unwrap();

        clock.set_s(t + 500);
        let copies = manifest::versions_prefix(name);
        if copy_fails {
            crate::failpoint::arm(&copies);
        }
        let done = s.rebranch("parent", name, None, None, None).await;
        crate::failpoint::disarm(&copies);
        done.unwrap();
        let now = manifest::read_manifest(&objects, name).await.unwrap().unwrap();
        let kept: Vec<u64> = manifest::list_versions(&objects, name).await.unwrap().into_iter().map(|(v, _)| v).collect();
        assert_eq!(kept, if copy_fails { vec![] } else { vec![now.version] });
        assert!(now.version > last, "{} after {last}", now.version);
        assert!(manifest::manifest_at(&objects, name, &now, (t + 100) * 1_000).await.unwrap().is_none(), "a way back");
        for opened in ["first", "after a crash"] {
            let b = s.open(name, DbConfig::default()).await.unwrap();
            attach(&b).await;
            assert_eq!(get(&b, T1, 1).await, vec![(1, "parent".into())], "{opened}, copy fails: {copy_fails}");
            drop(b);
            assert!(s.abandon(name).await);
        }
    }
}

#[tokio::test]
async fn point_in_time_branch_and_restore() {
    let objects = crate::test_objects("persist-pitr");
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("d1", DbConfig::default()).await.unwrap();
    attach(&db).await;
    clock.set_s(1_000);
    put(&db, T1, 1, 1, "t1000", 1).await;
    db.flush().await.unwrap();
    clock.set_s(2_000);
    put(&db, T1, 1, 2, "t2000", 2).await;
    s.shipper.flush().await.unwrap();
    clock.set_s(3_000);
    put(&db, T1, 1, 3, "t3000", 3).await;
    db.flush().await.unwrap();
    clock.set_s(4_000);
    put(&db, T1, 1, 1, "t4000-overwrite", 4).await;
    s.shipper.flush().await.unwrap();
    clock.set_s(5_000);
    // As a new database, at 2500 s: an old SSTable version plus frames up to then.
    s.restore_at("d1", 2_500_000, Some("d1-at-2500")).await.unwrap();
    let r = s.open("d1-at-2500", DbConfig::default()).await.unwrap();
    attach(&r).await;
    assert_eq!(get(&r, T1, 1).await, vec![(1, "t1000".into()), (2, "t2000".into())]);
    // In place, at 3500 s; the replaced state is archived.
    let archive = s.restore_at("d1", 3_500_000, None).await.unwrap().unwrap();
    assert!(s.get("d1").is_none(), "unloaded by the restore");
    let db = s.open("d1", DbConfig::default()).await.unwrap();
    attach(&db).await;
    assert_eq!(get(&db, T1, 1).await, vec![(1, "t1000".into()), (2, "t2000".into()), (3, "t3000".into())]);
    // The restored database keeps writing; a crash replays only the new timeline.
    clock.set_s(6_000);
    put(&db, T1, 1, 9, "new-timeline", 9).await;
    s.shipper.flush().await.unwrap();
    drop(db);
    drop(s);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("d1", DbConfig::default()).await.unwrap();
    attach(&db).await;
    assert_eq!(get(&db, T1, 1).await.iter().map(|(c, _)| *c).collect::<Vec<_>>(), vec![1, 2, 3, 9]);
    assert_eq!(get(&db, T1, 1).await[0].1, "t1000");
    // The archive still has the replaced state.
    s.branch(&archive, "undo", None).await.unwrap();
    let u = s.open("undo", DbConfig::default()).await.unwrap();
    attach(&u).await;
    assert_eq!(get(&u, T1, 1).await, vec![(1, "t4000-overwrite".into()), (2, "t2000".into()), (3, "t3000".into())]);
    // Older than its first stored state: a database gives that one, still empty; a branch has none.
    s.branch("d1", "ancient", Some(10)).await.unwrap();
    let a = s.open("ancient", DbConfig::default()).await.unwrap();
    attach(&a).await;
    assert_eq!(get(&a, T1, 1).await, vec![]);
    assert!(s.branch("undo", "older", Some(10)).await.is_err());
}

#[tokio::test]
async fn garbage_collection_respects_references() {
    let objects = crate::test_objects("persist-gc");
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("p", DbConfig { history_retention_ms: 0, ..Default::default() }).await.unwrap();
    db.table(T1, TableOptions::default()).await.unwrap();
    for i in 0..4 {
        put(&db, T1, i, 1, "x", 1).await;
        db.flush().await.unwrap();
    }
    s.shipper.flush().await.unwrap();
    s.branch("p", "b", None).await.unwrap();
    let branch_ssts: Vec<String> = manifest::read_manifest(&objects, "b").await.unwrap().unwrap().tables[&T1].sstables.iter().map(|s| s.key.clone()).collect();
    assert_eq!(branch_ssts.len(), 4);
    // The parent compacts: its current manifest no longer references the four inputs.
    db.get_table(T1).unwrap().compact_major().await.unwrap();
    assert_eq!(db.get_table(T1).unwrap().state().sstables.len(), 1);
    clock.set_s(2_000);
    db.expire_history().await.unwrap();
    db.write_manifest(false).await.unwrap();
    // An orphan: uploaded, never referenced.
    objects.put("nosql/db/p/sst/00000000-0000-0000-0000-000000001111/orphan.data", Bytes::from_static(b"x")).await.unwrap();
    let st = s.collect_garbage(Duration::ZERO).await.unwrap();
    assert!(st.manifests >= 2);
    assert_eq!(st.deleted, 1, "only the orphan goes: {st:?}");
    assert!(objects.get("nosql/db/p/sst/00000000-0000-0000-0000-000000001111/orphan.data").await.unwrap().is_none());
    for k in &branch_ssts {
        assert!(objects.exists(&format!("{k}.data")).await.unwrap(), "referenced by the branch");
    }
    // The branch still reads.
    let b = s.open("b", DbConfig::default()).await.unwrap();
    b.table(T1, TableOptions::default()).await.unwrap();
    assert_eq!(get(&b, T1, 3).await.len(), 1);
    s.unload("b").await.unwrap();
    // Delete the branch: what only it referenced becomes collectable; the parent still reads.
    s.delete_database("b").await.unwrap();
    s.collect_garbage(Duration::ZERO).await.unwrap();
    s.collect_garbage(Duration::ZERO).await.unwrap();
    for k in &branch_ssts {
        assert!(!objects.exists(&format!("{k}.data")).await.unwrap(), "collected after the branch went");
    }
    for i in 0..4 {
        assert_eq!(get(&db, T1, i).await.len(), 1);
    }
    s.unload("p").await.unwrap();
    let db = s.open("p", DbConfig::default()).await.unwrap();
    db.table(T1, TableOptions::default()).await.unwrap();
    for i in 0..4 {
        assert_eq!(get(&db, T1, i).await.len(), 1);
    }
    // min_age protects young unreferenced objects.
    objects.put("nosql/db/p/sst/00000000-0000-0000-0000-000000001111/young.data", Bytes::from_static(b"x")).await.unwrap();
    s.collect_garbage(Duration::from_secs(3600)).await.unwrap();
    s.collect_garbage(Duration::from_secs(3600)).await.unwrap();
    assert!(objects.exists("nosql/db/p/sst/00000000-0000-0000-0000-000000001111/young.data").await.unwrap());
}

#[tokio::test]
async fn history_versions_expire() {
    let objects = crate::test_objects("persist-history");
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("d", DbConfig { history_retention_ms: 10_000, ..Default::default() }).await.unwrap();
    db.table(T1, TableOptions::default()).await.unwrap();
    for i in 0..5 {
        clock.set_s(1_000 + i * 100);
        put(&db, T1, i as u32, 1, "x", 1).await;
        db.flush().await.unwrap();
    }
    let n = manifest::list_versions(&objects, "d").await.unwrap().len();
    assert!(n >= 5);
    clock.set_s(1_000 + 4 * 100 + 5);
    let deleted = db.expire_history().await.unwrap();
    // Kept: the newest version before the horizon and the one after it.
    assert_eq!(deleted, n - 2);
    assert_eq!(manifest::list_versions(&objects, "d").await.unwrap().len(), 2);
    assert!(db.manifest().history_floor > 0);
}

/// Random writes, flushes, shipping, unloads, crashes and compactions against two tables,
/// checked after every reopen against the model of what was durable.
#[tokio::test]
async fn random_crashes_lose_only_unshipped_writes() {
    use super::model::{Model, random_update, view_of};
    use crate::reconcile::Reconcile;
    use rand::rngs::StdRng;
    use rand::{Rng, SeedableRng};
    for seed in 0..4u64 {
        let mut rng = StdRng::seed_from_u64(seed);
        let objects = crate::test_objects("persist-random");
        let clock = TestClock::new(1_000_000);
        let mut s = store(&objects, "n1", &clock).await;
        let mut db = s.open("d", DbConfig::default()).await.unwrap();
        attach(&db).await;
        let mut models = [Model::default(), Model::default()];
        let mut durable = [0usize, 0usize];
        let mut ts = 100;
        for op in 0..300 {
            match rng.gen_range(0..30) {
                0 => {
                    db.flush().await.unwrap();
                    durable = [models[0].updates.len(), models[1].updates.len()];
                }
                6 => {
                    // One table alone: the log has the other's writes by then.
                    let t = if rng.gen_bool(0.5) { T1 } else { T2 };
                    if !db.get_table(t).unwrap().memtables_empty() {
                        db.get_table(t).unwrap().flush().await.unwrap();
                        durable = [models[0].updates.len(), models[1].updates.len()];
                    }
                }
                1 | 2 => {
                    s.shipper.flush().await.unwrap();
                    durable = [models[0].updates.len(), models[1].updates.len()];
                }
                3 => {
                    // Crash: whatever wasn't shipped is lost.
                    drop(db);
                    drop(s);
                    for i in 0..2 {
                        models[i].updates.truncate(durable[i]);
                    }
                    s = store(&objects, "n1", &clock).await;
                    db = s.open("d", DbConfig::default()).await.unwrap();
                    attach(&db).await;
                }
                4 => {
                    s.unload("d").await.unwrap();
                    durable = [models[0].updates.len(), models[1].updates.len()];
                    db = s.open("d", DbConfig::default()).await.unwrap();
                    attach(&db).await;
                }
                5 => {
                    let t = if rng.gen_bool(0.5) { T1 } else { T2 };
                    db.get_table(t).unwrap().compact_major().await.unwrap();
                }
                _ => {
                    ts += 1;
                    let u = random_update(&mut rng, ts, NOW);
                    let i = rng.gen_range(0..2);
                    models[i].updates.push(u.clone());
                    db.get_table([T1, T2][i]).unwrap().apply(u).await.unwrap();
                }
            }
            if op % 50 == 49 || op == 299 {
                for (i, t) in [T1, T2].into_iter().enumerate() {
                    let got = view_of(scan_all(&db.get_table(t).unwrap(), NOW).await);
                    assert_eq!(got, models[i].eval(NOW, Reconcile::Scylla), "seed {seed} op {op} table {i}");
                }
            }
        }
    }
}

#[tokio::test]
async fn snapshots_keep_objects_and_corrupt_manifests_fail() {
    let objects = crate::test_objects("persist-snap");
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("d", DbConfig { history_retention_ms: 0, ..Default::default() }).await.unwrap();
    db.table(T1, TableOptions::default()).await.unwrap();
    for i in 0..2 {
        put(&db, T1, i, 1, "x", 1).await;
        db.flush().await.unwrap();
    }
    db.snapshot("before-compaction").await.unwrap();
    let snap_ssts: Vec<String> = db.manifest().tables[&T1].sstables.iter().map(|s| s.key.clone()).collect();
    db.get_table(T1).unwrap().compact_major().await.unwrap();
    clock.set_s(5_000);
    db.expire_history().await.unwrap();
    db.write_manifest(false).await.unwrap();
    s.collect_garbage(Duration::ZERO).await.unwrap();
    for k in &snap_ssts {
        assert!(objects.exists(&format!("{k}.data")).await.unwrap(), "kept by the snapshot");
    }
    db.clear_snapshot("before-compaction").await.unwrap();
    s.collect_garbage(Duration::ZERO).await.unwrap();
    for k in &snap_ssts {
        assert!(!objects.exists(&format!("{k}.data")).await.unwrap(), "collected once the snapshot is gone");
    }
    // A corrupt manifest is an error, for opening and for GC (which must not guess).
    s.unload("d").await.unwrap();
    objects.put(&manifest::manifest_key("d"), Bytes::from_static(b"{not json")).await.unwrap();
    assert!(s.open("d", DbConfig::default()).await.is_err());
    assert!(s.collect_garbage(Duration::ZERO).await.is_err());
}

#[tokio::test]
async fn manifest_versions_by_time() {
    let objects = crate::test_objects("persist-versions");
    let clock = TestClock::new(10_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("d", DbConfig::default()).await.unwrap();
    // A new database's first manifest is a numbered version: its empty state at creation.
    assert_eq!(manifest::list_versions(&objects, "d").await.unwrap().len(), 1);
    db.table(T1, TableOptions::default()).await.unwrap();
    for i in 1..=5 {
        clock.set_s(i * 100);
        put(&db, T1, i as u32, 1, "x", 1).await;
        db.flush().await.unwrap();
    }
    let current = db.manifest();
    let v = manifest::manifest_at(&objects, "d", &current, 350_000).await.unwrap().unwrap();
    assert_eq!(v.written_ms, 300_000);
    assert_eq!(v.tables[&T1].sstables.len(), 3);
    let empty = manifest::manifest_at(&objects, "d", &current, 50_000).await.unwrap().unwrap();
    assert_eq!(empty.written_ms, 10_000);
    // Asked for a moment before its first state was stored: that state. A branch has none there.
    assert_eq!(manifest::manifest_at(&objects, "d", &current, 5_000).await.unwrap().unwrap(), empty);
    s.branch("d", "b", None).await.unwrap();
    let branch = manifest::read_manifest(&objects, "b").await.unwrap().unwrap();
    assert!(manifest::manifest_at(&objects, "b", &branch, 5_000).await.unwrap().is_none());
    assert!(empty.tables.values().all(|t| t.sstables.is_empty()), "{:?}", empty.tables);
    // Reopening a database that has a manifest adds no version.
    s.unload("d").await.unwrap();
    let versions = manifest::list_versions(&objects, "d").await.unwrap().len();
    s.open("d", DbConfig::default()).await.unwrap();
    assert_eq!(manifest::list_versions(&objects, "d").await.unwrap().len(), versions);
    assert_eq!(manifest::manifest_at(&objects, "d", &current, i64::MAX).await.unwrap().unwrap(), current);
}

/// Writers racing flushes and compactions on a multi-threaded runtime: every acknowledged
/// write is readable, and after a crash every shipped one is recovered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_writes_flushes_and_compactions() {
    let objects = crate::test_objects("persist-concurrent");
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("d", DbConfig::default()).await.unwrap();
    let t = db.table(T1, TableOptions { block_size: 512, ..Default::default() }).await.unwrap();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let bg = {
        let (t, stop) = (t.clone(), stop.clone());
        tokio::spawn(async move {
            let mut n = 0;
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                t.flush().await.unwrap();
                if n % 3 == 2 {
                    t.compact_major().await.unwrap();
                }
                n += 1;
                tokio::task::yield_now().await;
            }
        })
    };
    let mut writers = Vec::new();
    for w in 0..4u32 {
        let t = t.clone();
        writers.push(tokio::spawn(async move {
            for i in 0..3000u32 {
                t.apply(PartitionUpdate::new(key(i % 200)).with_row(row(w * 10_000 + i, 1, "v"))).await.unwrap();
            }
        }));
    }
    for w in writers {
        w.await.unwrap();
    }
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    bg.await.unwrap();
    let total: usize = scan_all(&t, NOW).await.iter().map(|p| p.rows.len()).sum();
    assert_eq!(total, 12_000);
    s.shipper.flush().await.unwrap();
    drop(t);
    drop(db);
    drop(s);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("d", DbConfig::default()).await.unwrap();
    let t = db.table(T1, TableOptions::default()).await.unwrap();
    let total: usize = scan_all(&t, NOW).await.iter().map(|p| p.rows.len()).sum();
    assert_eq!(total, 12_000);
}

/// A branch whose client hangs up while the parent's manifest is written: the parent's next write
/// of it doesn't take that one for another node's, which would drop the database and every write
/// since.
#[tokio::test]
async fn a_branch_cut_off_anywhere_keeps_the_parent() {
    let mut lost = Vec::new();
    for n in 0.. {
        let objects = crate::test_objects("persist-cut");
        let clock = TestClock::new(1_000_000);
        let s = store(&objects, "n1", &clock).await;
        let db = s.open("d1", DbConfig::default()).await.unwrap();
        attach(&db).await;
        put(&db, T1, 1, 1, "before", 1).await;
        let ended = cut_off(s.branch("d1", "b1", None), n).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        put(&db, T1, 1, 2, "after", 1).await;
        s.shipper.flush().await.unwrap();
        if let Err(e) = db.write_manifest(false).await {
            lost.push(format!("cut at wait {n}: {e}"));
        }
        // The node dies: what the next one finds is what counts.
        drop(db);
        drop(s);
        let s = store(&objects, "n2", &clock).await;
        let db = s.open("d1", DbConfig::default()).await.unwrap();
        attach(&db).await;
        let rows = get(&db, T1, 1).await;
        if rows != vec![(1, "before".into()), (2, "after".into())] {
            lost.push(format!("cut at wait {n}: only {rows:?} are left"));
        }
        if ended {
            break;
        }
    }
    assert!(lost.is_empty(), "\n{}", lost.join("\n"));
}

/// An unload cut off once its last manifest was stored (that one names no node: a clean unload
/// leaves no log to look for), then one that fails: before the database takes writes again, a
/// manifest that names this node is stored, or a crash would lose what's acknowledged since.
#[tokio::test]
async fn a_database_whose_unload_was_cut_off_takes_no_write_a_crash_would_lose() {
    let mut lost = Vec::new();
    for n in 0.. {
        let objects = crate::test_objects("persist-cut-unload");
        let clock = TestClock::new(1_000_000);
        let s = store(&objects, "n1", &clock).await;
        let sync = DbConfig { durability: Durability::Sync, ..Default::default() };
        let db = s.open("cutunload", sync).await.unwrap();
        attach(&db).await;
        put(&db, T1, 1, 1, "before", 1).await;
        drop(db);
        let ended = cut_off(s.unload("cutunload"), n).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        let armed = manifest::manifest_key("cutunload");
        crate::failpoint::arm(&armed);
        let _ = s.unload("cutunload").await;
        crate::failpoint::disarm(&armed);
        let db = s.open("cutunload", sync).await.unwrap();
        attach(&db).await;
        put(&db, T1, 1, 2, "after", 1).await;
        // The node dies.
        drop(db);
        drop(s);
        let s = store(&objects, "n2", &clock).await;
        let db = s.open("cutunload", sync).await.unwrap();
        attach(&db).await;
        let rows = get(&db, T1, 1).await;
        if rows != vec![(1, "before".into()), (2, "after".into())] {
            lost.push(format!("cut at wait {n}: only {rows:?} are left"));
        }
        if ended {
            break;
        }
    }
    assert!(lost.is_empty(), "\n{}", lost.join("\n"));
}

/// A database that a failed unload left closed waits for storage only so long: the others wake
/// meanwhile, and it serves again once storage answers.
#[tokio::test]
async fn a_closed_database_whose_storage_hangs_keeps_no_other_from_waking() {
    let objects = crate::test_objects("persist-hangs");
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("hangs", DbConfig::default()).await.unwrap();
    attach(&db).await;
    put(&db, T1, 1, 1, "before", 1).await;
    drop(db);
    // Nothing left to write out, so the unload fails at its last manifest, the one naming no node.
    s.unload("hangs").await.unwrap();
    attach(&s.open("hangs", DbConfig::default()).await.unwrap()).await;
    let key = manifest::manifest_key("hangs");
    crate::failpoint::arm(&key);
    assert!(s.unload("hangs").await.is_err());
    crate::failpoint::disarm(&key);
    let held = crate::failpoint::hold(&key);
    let waiting = tokio::spawn({
        let s = s.clone();
        async move { s.open("hangs", DbConfig::default()).await.map(|_| ()) }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while held.count() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("it serves again without asking storage");
    tokio::time::timeout(Duration::from_secs(5), s.open("wakes", DbConfig::default())).await.expect("another database can't wake").unwrap();
    assert!(waiting.await.unwrap().is_err());
    held.let_all();
    let db = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(db) = s.open("hangs", DbConfig::default()).await {
                return db;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("closed for ever");
    put(&db, T1, 1, 2, "after", 1).await;
    assert_eq!(get(&db, T1, 1).await, vec![(1, "before".into()), (2, "after".into())]);
}

/// The lazy writer had the database in hand when it was unloaded: it stores no manifest any more. A
/// reset or a restore has read the one it takes the place of by then.
#[tokio::test]
async fn an_unloaded_database_writes_no_manifest() {
    let objects = crate::test_objects("persist-put-away");
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("putaway", DbConfig::default()).await.unwrap();
    attach(&db).await;
    put(&db, T1, 1, 1, "before", 1).await;
    s.unload("putaway").await.unwrap();
    let stored = async || objects.version(&manifest::manifest_key("putaway")).await.unwrap().unwrap().e_tag;
    let left = stored().await;
    clock.set_s(2_000);
    assert!(manifest::is_fenced(&db.write_manifest(false).await.unwrap_err()));
    assert_eq!(stored().await, left);
}

/// Storage kept a manifest of this node's but its answer was lost (a timeout, a broken connection),
/// so the node doesn't know the version. That's no other node's: the database goes on, whichever
/// of a `sync` write and the next manifest finds it.
#[tokio::test]
async fn a_manifest_whose_answer_was_lost_is_still_this_nodes() {
    for sync_write_first in [false, true] {
        let objects = crate::test_objects("persist-lost-answer");
        let clock = TestClock::new(1_000_000);
        let s = store(&objects, "n1", &clock).await;
        let db = s.open("lostanswer", DbConfig { durability: Durability::Sync, ..Default::default() }).await.unwrap();
        attach(&db).await;
        put(&db, T1, 1, 1, "before", 1).await;
        // What the node would write now.
        let (stored, v) = manifest::read_manifest_versioned(&objects, "lostanswer").await.unwrap().unwrap();
        manifest::swap_manifest(&objects, "lostanswer", &manifest::Manifest { written_ms: stored.written_ms + 1, ..stored }, false, Some(&v)).await.unwrap();
        if !sync_write_first {
            db.write_manifest(true).await.unwrap();
        }
        put(&db, T1, 1, 2, "after", 1).await;
        db.write_manifest(true).await.unwrap();
        assert!(!db.is_fenced());
        // The node dies.
        drop(db);
        drop(s);
        let s = store(&objects, "n2", &clock).await;
        let db = s.open("lostanswer", DbConfig::default()).await.unwrap();
        attach(&db).await;
        assert_eq!(get(&db, T1, 1).await, vec![(1, "before".into()), (2, "after".into())]);
    }
}

/// A database this node let go of without writing it out (its unload kept failing) and opens again:
/// the writes still in the buffer are there. If another node had it in between, they're not.
#[tokio::test]
async fn a_database_that_comes_back_finds_what_was_still_buffered() {
    for had_elsewhere in [false, true] {
        let objects = crate::test_objects("persist-comes-back");
        let clock = TestClock::new(1_000_000);
        let (s1, s2) = (store(&objects, "n1", &clock).await, store(&objects, "n2", &clock).await);
        let db = s1.open("comesback", DbConfig::default()).await.unwrap();
        attach(&db).await;
        put(&db, T1, 1, 1, "buffered", 1).await;
        drop(db);
        let mut rows = vec![];
        if had_elsewhere {
            let db = s2.open("comesback", DbConfig::default()).await.unwrap();
            attach(&db).await;
            put(&db, T1, 1, 2, "elsewhere", 1).await;
            drop(db);
            s2.unload("comesback").await.unwrap();
            rows.push((2, "elsewhere".to_string()));
        } else {
            rows.push((1, "buffered".to_string()));
        }
        s1.abandon("comesback").await;
        let db = s1.open("comesback", DbConfig::default()).await.unwrap();
        attach(&db).await;
        put(&db, T1, 1, 3, "after", 1).await;
        rows.push((3, "after".to_string()));
        assert_eq!(get(&db, T1, 1).await, rows, "had elsewhere: {had_elsewhere}");
        // Stored, and the node dies: the log says the same.
        s1.shipper.flush().await.unwrap();
        drop(db);
        drop(s1);
        let s = store(&objects, "n3", &clock).await;
        let db = s.open("comesback", DbConfig::default()).await.unwrap();
        attach(&db).await;
        assert_eq!(get(&db, T1, 1).await, rows, "after a crash, had elsewhere: {had_elsewhere}");
    }
}

/// Two nodes that open a database at the same moment read the same manifest (or none) and both
/// claim it. At most one gets it, whichever comes first and also when the answer to its claim is
/// lost: the other never takes the stored manifest for its own.
#[tokio::test]
async fn of_two_openings_at_once_only_one_gets_the_database() {
    for case in 0..8 {
        let (existed, first, answer_lost) = (case & 1 > 0, (case >> 1) & 1, case & 4 > 0);
        let id = format!("atonce{case}");
        let what = format!("existed: {existed}, first: {first}, answer lost: {answer_lost}");
        let objects = crate::test_objects("persist-at-once");
        let clock = TestClock::new(1_000_000);
        let nodes = [store(&objects, "n1", &clock).await, store(&objects, "n2", &clock).await];
        let mut rows = vec![];
        if existed {
            let db = nodes[0].open(&id, DbConfig::default()).await.unwrap();
            attach(&db).await;
            put(&db, T1, 1, 1, "before", 1).await;
            drop(db);
            nodes[0].unload(&id).await.unwrap();
            rows.push((1, "before".to_string()));
        }
        let key = manifest::manifest_key(&id);
        let held = crate::failpoint::hold(&key);
        let open = |node: usize| {
            let (s, id) = (nodes[node].clone(), id.clone());
            tokio::spawn(async move { s.open(&id, DbConfig::default()).await })
        };
        let one = open(first);
        while held.count() < 1 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let other = open(1 - first);
        while held.count() < 2 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        // Both have read it.
        let answer = format!("answer:{key}");
        if answer_lost {
            crate::failpoint::arm(&answer);
        }
        held.let_one();
        while !one.is_finished() && held.count() < 3 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        crate::failpoint::disarm(&answer);
        // The first claim is stored, and nothing after it: now the other one's.
        held.let_one();
        while !other.is_finished() && held.count() < 4 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        held.let_all();
        let (one, other) = (one.await.unwrap(), other.await.unwrap());
        assert!(!(one.is_ok() && other.is_ok()), "both have it. {what}");
        assert_eq!(one.is_ok(), !answer_lost, "{what}");
        if let Some((node, db)) = one.ok().map(|db| (first, db)).or(other.ok().map(|db| (1 - first, db))) {
            attach(&db).await;
            put(&db, T1, 1, 2, "after", 1).await;
            db.write_manifest(true).await.unwrap();
            drop(db);
            nodes[node].unload(&id).await.unwrap();
            rows.push((2, "after".to_string()));
        }
        let db = nodes[1 - first].open(&id, DbConfig::default()).await.unwrap();
        attach(&db).await;
        assert_eq!(get(&db, T1, 1).await, rows, "{what}");
    }
}

/// A database another node deleted and made anew under its id, restored in place or gave a new
/// login isn't its old owner's, though it has been opened as often as the old one had.
#[tokio::test]
async fn a_database_made_anew_isnt_its_old_owners() {
    for how in ["made anew", "restored", "given a login"] {
        let objects = crate::test_objects("persist-anew");
        let clock = TestClock::new(1_000_000);
        let (s1, s2) = (store(&objects, "n1", &clock).await, store(&objects, "n2", &clock).await);
        let old = s1.open("anew", DbConfig::default()).await.unwrap();
        attach(&old).await;
        old.write_manifest(true).await.unwrap();
        clock.set_s(2_000);
        put(&old, T1, 1, 1, "old", 1).await;
        match how {
            "restored" => drop(s2.restore_at("anew", 1_500_000, None).await.unwrap()),
            "given a login" => s2.sign_in_with("anew", manifest::Login { role: "app".into(), hash: "hash".into(), own: true }).await.unwrap(),
            _ => {
                s2.delete_database("anew").await.unwrap();
                assert!(s2.create("anew").await.unwrap());
            }
        }
        let new = s2.open("anew", DbConfig::default()).await.unwrap();
        attach(&new).await;
        put(&new, T1, 1, 2, "new", 1).await;
        let e = old.write_manifest(true).await.expect_err("the old owner wrote over the new database");
        assert!(manifest::is_fenced(&e) && old.is_fenced());
        new.write_manifest(true).await.unwrap();
        drop(new);
        s2.unload("anew").await.unwrap();
        let new = s2.open("anew", DbConfig::default()).await.unwrap();
        attach(&new).await;
        let mut rows = get(&new, T1, 1).await;
        if how == "given a login" {
            // What it holds stays, so the old owner's row is there if its log was stored by then.
            rows.retain(|(c, _)| *c != 1);
        }
        assert_eq!(rows, vec![(2, "new".into())], "{how}");
    }
}

/// A table is truncated and the manifest's numbered copy can't be stored. It's made up for later, as
/// it was: a restore to just after the truncate doesn't bring the rows back.
#[tokio::test]
async fn a_history_copy_that_failed_is_stored_later() {
    let objects = crate::test_objects("persist-copy-later");
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("copylater", DbConfig::default()).await.unwrap();
    attach(&db).await;
    put(&db, T1, 1, 1, "truncated", 1).await;
    db.flush().await.unwrap();
    clock.set_s(2_000);
    let armed = manifest::versions_prefix("copylater");
    crate::failpoint::arm(&armed);
    assert!(db.truncate(T1).await.is_err());
    crate::failpoint::disarm(&armed);
    clock.set_s(3_000);
    s.maintain().await.unwrap();
    clock.set_s(4_000);
    put(&db, T1, 1, 2, "after", 4).await;
    db.flush().await.unwrap();
    s.restore_at("copylater", 2_500_000, Some("copylater-back")).await.unwrap();
    let back = s.open("copylater-back", DbConfig::default()).await.unwrap();
    attach(&back).await;
    assert_eq!(get(&back, T1, 1).await, vec![]);
}

/// The old owner of a branch still had a numbered copy to make up for when another node reset it.
/// It doesn't store it any more: the branch can't go back to before the reset.
#[tokio::test]
async fn a_history_copy_isnt_made_up_for_after_a_reset() {
    let objects = crate::test_objects("persist-copy-reset");
    let clock = TestClock::new(1_000_000);
    let (s1, s2) = (store(&objects, "n1", &clock).await, store(&objects, "n2", &clock).await);
    s1.create("cr-parent").await.unwrap();
    s1.branch("cr-parent", "cr-child", None).await.unwrap();
    let old = s1.open("cr-child", DbConfig::default()).await.unwrap();
    attach(&old).await;
    let armed = manifest::versions_prefix("cr-child");
    crate::failpoint::arm(&armed);
    assert!(old.write_manifest(true).await.is_err());
    crate::failpoint::disarm(&armed);
    s2.rebranch("cr-parent", "cr-child", None, None, None).await.unwrap();
    let versions = manifest::list_versions(&objects, "cr-child").await.unwrap();
    assert!(manifest::is_fenced(&old.write_manifest(true).await.unwrap_err()));
    assert_eq!(manifest::list_versions(&objects, "cr-child").await.unwrap(), versions);
}

/// The manifest is stored, its numbered copy isn't (storage answered with an error): an error to
/// whoever asked, but still this node's manifest.
#[tokio::test]
async fn a_history_copy_that_fails_keeps_the_database() {
    let objects = crate::test_objects("persist-copy");
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("copyfails", DbConfig::default()).await.unwrap();
    attach(&db).await;
    let armed = manifest::versions_prefix("copyfails");
    crate::failpoint::arm(&armed);
    assert!(db.write_manifest(true).await.is_err());
    crate::failpoint::disarm(&armed);
    db.write_manifest(true).await.unwrap();
    assert!(!db.is_fenced());
}

/// Waits until `held` has as many writes as it should.
pub(super) async fn came(held: &crate::failpoint::Held, n: usize) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while held.count() < n {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("nothing came");
}

/// A flush puts its rows into an SSTable first and records it next. A manifest written between the
/// two must not say that the log isn't needed: after a crash the rows would be in neither.
#[tokio::test]
async fn a_manifest_written_before_a_flush_is_recorded_keeps_the_log() {
    let objects = crate::test_objects("persist-between");
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("between", DbConfig::default()).await.unwrap();
    attach(&db).await;
    put(&db, T1, 1, 1, "written", 1).await;
    let held = crate::failpoint::hold("record:between:Flushed");
    let table = db.get_table(T1).unwrap();
    let flush = tokio::spawn(async move { table.flush().await });
    came(&held, 1).await;
    s.shipper.flush().await.unwrap();
    db.write_manifest(false).await.unwrap();
    // The node dies.
    flush.abort();
    drop(db);
    drop(s);
    let s = store(&objects, "n2", &clock).await;
    let db = s.open("between", DbConfig::default()).await.unwrap();
    attach(&db).await;
    assert_eq!(get(&db, T1, 1).await, vec![(1, "written".into())]);
}

/// A flush given up before it was recorded: the next one records it, though there's nothing left to
/// write out.
#[tokio::test]
async fn a_flush_given_up_is_recorded_by_the_next() {
    let objects = crate::test_objects("persist-given-up");
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("givenup", DbConfig::default()).await.unwrap();
    attach(&db).await;
    put(&db, T1, 1, 1, "written", 1).await;
    let held = crate::failpoint::hold("record:givenup:Flushed");
    let table = db.get_table(T1).unwrap();
    let flush = tokio::spawn(async move { table.flush().await });
    came(&held, 1).await;
    flush.abort();
    let _ = flush.await;
    held.let_all();
    db.flush().await.unwrap();
    assert_eq!(db.manifest().tables[&T1].sstables.len(), 1);
    assert_eq!(db.manifest().tables[&T1].flushed_lsn, db.next_lsn() - 1);
}

/// A compaction and a flush that end together: whichever is recorded last, the manifest has the
/// SSTables of both.
#[tokio::test]
async fn a_compaction_recorded_after_a_flush_keeps_its_rows() {
    let objects = crate::test_objects("persist-both");
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("both", DbConfig::default()).await.unwrap();
    attach(&db).await;
    let table = db.get_table(T1).unwrap();
    for c in 1..=2 {
        put(&db, T1, 1, c, "old", 1).await;
        table.flush().await.unwrap();
    }
    let held = crate::failpoint::hold("record:both:Compacted");
    let compaction = tokio::spawn({
        let (table, inputs) = (table.clone(), table.state().sstables.clone());
        async move { table.compact_these(inputs, 0, u64::MAX).await }
    });
    came(&held, 1).await;
    put(&db, T1, 1, 3, "new", 1).await;
    table.flush().await.unwrap();
    held.let_all();
    compaction.await.unwrap().unwrap();
    s.shipper.flush().await.unwrap();
    // The node dies.
    drop(table);
    drop(db);
    drop(s);
    let s = store(&objects, "n2", &clock).await;
    let db = s.open("both", DbConfig::default()).await.unwrap();
    attach(&db).await;
    assert_eq!(get(&db, T1, 1).await, vec![(1, "old".into()), (2, "old".into()), (3, "new".into())]);
}

/// A node dies while a table is flushed and the log isn't stored yet: what's left is as of one moment. A
/// batch is in both of its tables or in neither, and so is a write with the one before it.
#[tokio::test]
async fn a_crash_during_a_flush_leaves_one_moment() {
    for (batch, compacted) in [(true, false), (false, false), (true, true)] {
        let at = format!("batch {batch}, compacted {compacted}");
        let objects = crate::test_objects("persist-moment");
        let clock = TestClock::new(1_000_000);
        let s = store(&objects, "n1", &clock).await;
        let db = s.open("moment", DbConfig::default()).await.unwrap();
        attach(&db).await;
        let table = db.get_table(T1).unwrap();
        for c in 1..=2 {
            put(&db, T1, 1, c, "before", 1).await;
            table.flush().await.unwrap();
        }
        // The log isn't stored from here on.
        s.shipper.fail.store(true, std::sync::atomic::Ordering::SeqCst);
        if batch {
            let of = |t| (t, PartitionUpdate::new(key(1)).with_row(row(3, 1, "both")));
            db.apply_batch(vec![of(T1), of(T2)]).await.unwrap();
        } else {
            put(&db, T2, 1, 3, "both", 1).await;
            put(&db, T1, 1, 3, "both", 1).await;
        }
        let stored = objects.list("nosql/").await.unwrap().len();
        let flush = tokio::spawn({
            let t = table.clone();
            async move { t.flush().await }
        });
        // Its SSTable is stored, data and index.
        tokio::time::timeout(Duration::from_secs(10), async {
            while objects.list("nosql/").await.unwrap().len() < stored + 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the SSTable is stored meanwhile");
        if compacted {
            // Records the table as it is.
            let old: Vec<_> = table.state().sstables.iter().take(2).cloned().collect();
            table.compact_these(old, 0, u64::MAX).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!flush.is_finished(), "{at}: the log isn't stored yet");
        flush.abort();
        let _ = flush.await;
        drop((table, db, s));
        let s = store(&objects, "n2", &clock).await;
        let db = s.open("moment", DbConfig::default()).await.unwrap();
        attach(&db).await;
        let before = vec![(1, "before".to_string()), (2, "before".into())];
        assert_eq!((get(&db, T1, 1).await, get(&db, T2, 1).await), (before, vec![]), "{at}");
    }
}

/// Once the log is stored the flush ends by itself, and a crash right after loses nothing of either.
#[tokio::test]
async fn a_flush_ends_when_the_log_is_stored() {
    let objects = crate::test_objects("persist-flush-log");
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("ends", DbConfig::default()).await.unwrap();
    attach(&db).await;
    s.shipper.fail.store(true, std::sync::atomic::Ordering::SeqCst);
    put(&db, T2, 1, 1, "older", 1).await;
    put(&db, T1, 1, 1, "newer", 1).await;
    let table = db.get_table(T1).unwrap();
    let flush = tokio::spawn(async move { table.flush().await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    // Writes go on meanwhile, and are read.
    put(&db, T1, 1, 2, "meanwhile", 1).await;
    assert_eq!(get(&db, T1, 1).await.len(), 2);
    assert!(!flush.is_finished());
    s.shipper.fail.store(false, std::sync::atomic::Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(10), flush).await.expect("it ends").unwrap().unwrap();
    // With nothing to log it waits for nothing (the log ships once an hour here).
    s.shipper.flush().await.unwrap();
    let segments = s.shipper.segments_put.load(std::sync::atomic::Ordering::Relaxed);
    db.flush().await.unwrap();
    assert_eq!(s.shipper.segments_put.load(std::sync::atomic::Ordering::Relaxed), segments);
    drop((db, s));
    let s = store(&objects, "n2", &clock).await;
    let db = s.open("ends", DbConfig::default()).await.unwrap();
    attach(&db).await;
    assert_eq!(get(&db, T1, 1).await, vec![(1, "newer".into()), (2, "meanwhile".into())]);
    assert_eq!(get(&db, T2, 1).await, vec![(1, "older".into())]);
}

/// A branch made on another node than the one that has the parent: with what that one stored since
/// it wrote the parent's manifest.
#[tokio::test]
async fn a_branch_made_elsewhere_has_the_parents_newest_rows() {
    let objects = crate::test_objects("persist-elsewhere");
    let clock = TestClock::new(1_000_000);
    let owner = store(&objects, "n1", &clock).await;
    let db = owner.open("busy", DbConfig::default()).await.unwrap();
    attach(&db).await;
    clock.set_s(1_000);
    put(&db, T1, 1, 1, "flushed", 1).await;
    db.flush().await.unwrap();
    clock.set_s(2_000);
    put(&db, T1, 1, 2, "stored", 1).await;
    owner.shipper.flush().await.unwrap();
    clock.set_s(3_000);
    put(&db, T1, 1, 3, "newest", 1).await;
    owner.shipper.flush().await.unwrap();
    let other = store(&objects, "n2", &clock).await;
    for (name, at, rows) in [("busy-now", None, 3), ("busy-then", Some(2_500_000), 2)] {
        other.branch("busy", name, at).await.unwrap();
        let b = other.open(name, DbConfig::default()).await.unwrap();
        attach(&b).await;
        let got = get(&b, T1, 1).await;
        assert_eq!(got.iter().map(|(c, _)| *c).collect::<Vec<_>>(), (1..=rows).collect::<Vec<_>>(), "{name}: {got:?}");
    }
    // A branch that's there already, reset by a node that doesn't have the parent.
    other.rebranch("busy", "busy-then", None, None, None).await.unwrap();
    let b = other.open("busy-then", DbConfig::default()).await.unwrap();
    attach(&b).await;
    let want: Vec<(u32, String)> = [(1, "flushed"), (2, "stored"), (3, "newest")].map(|(c, v)| (c, v.to_string())).into();
    assert_eq!(get(&b, T1, 1).await, want, "reset");
    // Emptied and written again while a branch is on its way: never the rows of both.
    let held = crate::failpoint::hold("source:busy");
    let branch = tokio::spawn({
        let other = other.clone();
        async move { other.branch("busy", "busy-truncated", None).await }
    });
    came(&held, 1).await;
    db.truncate(T1).await.unwrap();
    put(&db, T1, 1, 4, "after", 5).await;
    owner.shipper.flush().await.unwrap();
    held.let_all();
    branch.await.unwrap().unwrap();
    let b = other.open("busy-truncated", DbConfig::default()).await.unwrap();
    attach(&b).await;
    assert_eq!(get(&b, T1, 1).await, vec![(4, "after".into())]);
}

/// Storage that doesn't answer for one database holds up no other: not its opening, nor its
/// unloading, nor a branch of it.
#[tokio::test]
async fn a_database_whose_storage_hangs_holds_up_no_other() {
    let objects = crate::test_objects("persist-alone");
    let clock = TestClock::new(1_000_000);
    let s = store(&objects, "n1", &clock).await;
    let db = s.open("stuck", DbConfig::default()).await.unwrap();
    attach(&db).await;
    drop(db);
    let held = crate::failpoint::hold(&manifest::manifest_key("stuck"));
    let unload = tokio::spawn({
        let s = s.clone();
        async move { s.unload("stuck").await }
    });
    came(&held, 1).await;
    tokio::time::timeout(Duration::from_secs(10), async {
        let db = s.open("free", DbConfig::default()).await.unwrap();
        attach(&db).await;
        drop(db);
        s.branch("free", "free-branch", None).await.unwrap();
        s.unload("free").await.unwrap();
        s.delete_database("free").await.unwrap();
    })
    .await
    .expect("another database waits");
    held.let_all();
    assert!(unload.await.unwrap().unwrap());
}
