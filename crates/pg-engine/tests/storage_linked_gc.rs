use bytes::Bytes;
use pg_engine::storage::sst::{SstReader, SstWriter};
use pg_engine::storage::{Store, StoreOptions, mvcc_key};
use std::sync::Arc;

#[test]
fn linked_tombstones_preserve_snapshots_and_conflicts_until_gc() {
    for bottom in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let opts = || StoreOptions { background: false, sync: true, ..Default::default() };
        let s = Store::open(dir.path(), opts()).unwrap();
        let old = s.commit(vec![(b"b5".to_vec(), Some(Bytes::from_static(b"old")))], |_| Ok(())).unwrap();
        s.flush_memtables().unwrap();
        if bottom {
            s.compact().unwrap();
        }
        let pin = s.pin(old);
        let spill = s.spill_dir();
        std::fs::create_dir_all(&spill).unwrap();
        let mut w = SstWriter::create_run_v1(&spill, 1000, true).unwrap();
        w.add(&mvcc_key(b"b5", 1), Some(&[0])).unwrap();
        w.add(&mvcc_key(b"b6", 1), Some(&[1, b'n', b'e', b'w'])).unwrap();
        let run = Arc::new(SstReader::open(&spill, w.finish().unwrap(), opts().cache).unwrap());
        let deleted = s
            .commit_sorted(0, &mut std::iter::empty(), |_, _| Ok(()), &|_, _| Ok(()), |_| {}, vec![run])
            .unwrap();
        let check_pinned = |s: &Store| {
            assert_eq!(s.get(b"b5", old).unwrap().as_deref(), Some(&b"old"[..]), "bottom={bottom}");
            assert_eq!(s.get_version(b"b5", deleted).unwrap(), Some((deleted, None)), "bottom={bottom}");
            assert_eq!(s.latest_version_ts(b"b5").unwrap(), Some(deleted));
            assert!(s.latest_version_ts(b"b5").unwrap().is_some_and(|ts| ts > old));
            let mut reader = s.point_reader(deleted, true);
            assert_eq!(s.get_with(&mut reader, b"b5", false).unwrap(), Some((deleted, None)));
            assert_eq!(s.get_versions(&[b"b5"], deleted).unwrap(), vec![Some((deleted, None))]);
        };
        check_pinned(&s);
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        check_pinned(&s);
        // A newer overlapping L0 file must not resurrect the old L1 value when the
        // tombstone and its older versions are reclaimed together. (It has a key in the L1
        // file's range, b55: compaction merges only the L1 files an L0 file has keys in.)
        drop(pin);
        let now = s
            .commit(
                vec![
                    (b"b4".to_vec(), Some(Bytes::from_static(b"left"))),
                    (b"b55".to_vec(), Some(Bytes::from_static(b"between"))),
                    (b"b8".to_vec(), Some(Bytes::from_static(b"right"))),
                ],
                |_| Ok(()),
            )
            .unwrap();
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        assert_eq!(s.latest_version_ts(b"b5").unwrap(), None);
        let check_reclaimed = |s: &Store| {
            assert_eq!(s.get(b"b5", now).unwrap(), None);
            assert!(!s.latest_version_ts(b"b5").unwrap().is_some_and(|ts| ts > now));
            assert_eq!(s.get(b"b6", now).unwrap().as_deref(), Some(&b"new"[..]));
            let keys: Vec<_> = s.scan(b"b", b"c", now).map(|r| r.unwrap().0).collect();
            assert_eq!(keys, [&b"b4"[..], b"b55", b"b6", b"b8"]);
        };
        check_reclaimed(&s);
        drop(s);
        let s = Store::open(dir.path(), opts()).unwrap();
        check_reclaimed(&s);
        s.close().unwrap();
        drop(s);
        let s = Store::open(dir.path(), opts()).unwrap();
        check_reclaimed(&s);
    }
}

fn manifest(dir: &std::path::Path) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(dir.join("MANIFEST")).unwrap()).unwrap()
}

fn direct_run(s: &Store, compress: bool) -> Arc<SstReader> {
    let spill = s.spill_dir();
    std::fs::create_dir_all(&spill).unwrap();
    let mut w = SstWriter::create_run_v1(&spill, 1000, compress).unwrap();
    for i in 0..2000 {
        let value = if i == 4 || i == 6 { vec![0] } else { [&[1][..], &[b'v'; 80]].concat() };
        w.add(&mvcc_key(format!("b{i:04}").as_bytes(), 1), Some(&value)).unwrap();
    }
    Arc::new(SstReader::open(&spill, w.finish().unwrap(), StoreOptions::default().cache).unwrap())
}

#[test]
fn clean_close_rewrites_direct_linked_l1_for_prelinked_readers() {
    for compress in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let opts = || StoreOptions { background: false, sync: true, compress, ..Default::default() };
        let s = Store::open(dir.path(), opts()).unwrap();
        let run = direct_run(&s, compress);
        assert_eq!(run.first_block_compressed().unwrap(), compress);
        let ts = s.commit_sorted(0, &mut std::iter::empty(), |_, _| Ok(()), &|_, _| Ok(()), |_| {}, vec![run]).unwrap();
        let m = manifest(dir.path());
        assert!(m["l0"].as_array().unwrap().is_empty());
        assert_eq!(m["l1"].as_array().unwrap().len(), 1);
        assert_eq!(m["l1"][0]["commit_ts"], ts);
        s.close().unwrap();
        let m = manifest(dir.path());
        for meta in m["l0"].as_array().unwrap().iter().chain(m["l1"].as_array().unwrap()) {
            assert!(meta.get("commit_ts").is_none_or(|v| v.is_null()), "{meta}");
            // Read the on-disk blocks with ordinary metadata, as a pre-linked reader does.
            let meta = serde_json::from_value(meta.clone()).unwrap();
            let file = SstReader::open(dir.path(), meta, opts().cache).unwrap();
            assert_eq!(file.first_block_compressed().unwrap(), compress);
        }
        drop(s);
        let s = Store::open(dir.path(), opts()).unwrap();
        assert_eq!(s.get(b"b0005", ts).unwrap().as_deref(), Some(&[b'v'; 80][..]));
        assert_eq!(s.get(b"b0004", ts).unwrap(), None);
        assert_eq!(s.scan(b"b", b"c", ts).count(), 1998);
    }
}

#[test]
fn direct_l1_replay_barrier_preserves_tombstones_snapshots_and_wal_order() {
    let dir = tempfile::tempdir().unwrap();
    let opts = || StoreOptions { background: false, sync: true, ..Default::default() };
    let s = Store::open(dir.path(), opts()).unwrap();
    let before = s.commit(vec![(b"a0000".to_vec(), Some(Bytes::from_static(b"before")))], |_| Ok(())).unwrap();
    let pin = s.pin(before);
    let run = direct_run(&s, true);
    let linked = s.commit_sorted(0, &mut std::iter::empty(), |_, _| Ok(()), &|_, _| Ok(()), |_| {}, vec![run]).unwrap();
    let m = manifest(dir.path());
    assert!(m["l0"].as_array().unwrap().is_empty(), "must have no L0 replay barrier");
    assert_eq!(m["l1"][0]["commit_ts"], linked, "exercise direct L1");
    assert!(m["l1"][0]["max_ts"].as_u64().unwrap() > m["flushed_ts"].as_u64().unwrap());
    let after = s.commit(vec![(b"b0004".to_vec(), Some(Bytes::from_static(b"after")))], |_| Ok(())).unwrap();
    let check = |s: &Store, stage: &str| {
        for ts in [before, linked, after] {
            assert_eq!(s.get(b"a0000", ts).unwrap().as_deref(), Some(&b"before"[..]));
            assert_eq!(s.get_version(b"b0006", ts).unwrap(), (ts >= linked).then_some((linked, None)), "stage={stage}, ts={ts}");
            let want = if ts == before { None } else if ts == linked { Some((linked, None)) } else { Some((after, Some(Bytes::from_static(b"after")))) };
            assert_eq!(s.get_version(b"b0004", ts).unwrap(), want);
            assert_eq!(s.get(b"b0005", ts).unwrap().as_deref(), (ts >= linked).then_some(&[b'v'; 80][..]));
        }
        assert_eq!(s.latest_version_ts(b"b0006").unwrap(), Some(linked));
        assert_eq!(s.latest_version_ts(b"b0004").unwrap(), Some(after));
        assert_eq!(s.get_versions(&[b"b0004", b"b0006"], linked).unwrap(), vec![Some((linked, None)), Some((linked, None))]);
    };
    check(&s, "before crash");
    drop(pin);
    drop(s); // Crash reopen with WAL before elsewhere and WAL after inside the run.
    let s = Store::open(dir.path(), opts()).unwrap();
    let pin = s.pin(before);
    check(&s, "after crash");
    let m = manifest(dir.path());
    for meta in m["l0"].as_array().unwrap() {
        assert!(!(meta["min_ts"].as_u64().unwrap() < linked && meta["max_ts"].as_u64().unwrap() > linked), "WAL straddles linked barrier: {meta}");
    }
    s.commit(vec![(b"b0000".to_vec(), Some(Bytes::from_static(b"left"))), (b"b1999".to_vec(), Some(Bytes::from_static(b"right")))], |_| Ok(())).unwrap();
    s.flush_memtables().unwrap();
    s.compact().unwrap();
    check(&s, "after pinned compact"); // The pinned snapshot keeps deletion metadata and every live version.
    drop(pin);
    let now = s.commit(vec![(b"b0000".to_vec(), Some(Bytes::from_static(b"left2"))), (b"b1999".to_vec(), Some(Bytes::from_static(b"right2")))], |_| Ok(())).unwrap();
    s.flush_memtables().unwrap();
    s.compact().unwrap();
    assert_eq!(s.latest_version_ts(b"b0006").unwrap(), None);
    drop(s);
    for clean in [false, true, false] {
        let reopened = Store::open(dir.path(), opts()).unwrap();
        assert_eq!(reopened.get(b"b0006", now).unwrap(), None);
        assert_eq!(reopened.latest_version_ts(b"b0006").unwrap(), None);
        assert_eq!(reopened.get(b"b0004", now).unwrap().as_deref(), Some(&b"after"[..]));
        if clean { reopened.close().unwrap(); }
    }
}

#[test]
fn fresh_transaction_sink_honors_store_compression_policy() {
    use pg_engine::txn::{Database, Isolation};
    use std::sync::atomic::AtomicBool;
    for compress in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let opts = || StoreOptions { background: false, sync: true, compress, txn_spill_bytes: 64 << 10, ..Default::default() };
        let s = Store::open(dir.path(), opts()).unwrap();
        let db = Database::open("compression", 1, s.clone(), "postgres").unwrap();
        let mut txn = db.begin(Isolation::ReadCommitted, false, Arc::new(AtomicBool::new(false)));
        txn.begin_statement(true).unwrap();
        assert!(txn.open_sink());
        txn.sink_runs_ok();
        for i in 0..2000 {
            txn.put_fresh(format!("zzzzzzzz{i:04}").into_bytes(), vec![b'v'; 80]).unwrap();
        }
        txn.close_sink().unwrap();
        let ts = txn.commit().unwrap();
        let m = manifest(dir.path());
        let files: Vec<_> = m["l0"].as_array().unwrap().iter().chain(m["l1"].as_array().unwrap()).filter(|f| f["commit_ts"].as_u64() == Some(ts)).collect();
        assert!(!files.is_empty(), "the sink must actually link its fresh runs");
        let mut compressed_files = 0;
        for meta in files {
            let reader = SstReader::open(dir.path(), serde_json::from_value(meta.clone()).unwrap(), opts().cache).unwrap();
            let compressed = reader.first_block_compressed().unwrap();
            assert!(!compressed || compress, "compression disabled, meta={meta}");
            compressed_files += usize::from(compressed);
        }
        // Compression permits smaller encoded blocks; it does not force compression.
        // The small final sink remainder uses the ordinary uncompressed temporary run.
        assert_eq!(compressed_files > 0, compress);
        assert_eq!(s.scan(b"zzzzzzzz", b"{", ts).count(), 2000);
        drop(db);
        s.close().unwrap();
        drop(s);
        let s = Store::open(dir.path(), opts()).unwrap();
        assert_eq!(s.get(b"zzzzzzzz1234", ts).unwrap().as_deref(), Some(&[b'v'; 80][..]));
    }
}

/// A range's files replaced by one commit (REINDEX: a range deletion of an index's entries
/// and a linked run of them all again, `Store::place_linked`): the run stays in L0 while a
/// snapshot from before the commit is held (that reader reads the old file), then the old
/// file goes unread and the run moves to L1 as it was (its file id kept), with a scan at a
/// newer snapshot open across it; after a crash before the move as after it, the range reads
/// the same, and compaction runs as before.
#[test]
fn a_rebuilt_range_goes_to_l1_unwritten_once_no_snapshot_needs_the_old() {
    use pg_engine::storage::{LINKED_PLACED, rdel};
    use std::sync::atomic::Ordering;
    let key = |i: usize| format!("b{i:04}").into_bytes();
    for crash in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let opts = || StoreOptions { background: false, sync: true, ..Default::default() };
        let mut s = Store::open(dir.path(), opts()).unwrap();
        let old = s.commit((0..2000).map(|i| (key(i), Some(Bytes::from(format!("old{i}"))))).collect(), |_| Ok(())).unwrap();
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        let pin = s.pin(old);
        let spill = s.spill_dir();
        std::fs::create_dir_all(&spill).unwrap();
        let mut w = SstWriter::create_run_v1(&spill, 1000, opts().compress).unwrap();
        for i in 0..2000 {
            w.add(&mvcc_key(&key(i), 1), Some(&[&[1][..], format!("new{i}").as_bytes()].concat())).unwrap();
        }
        let run = Arc::new(SstReader::open(&spill, w.finish().unwrap(), opts().cache).unwrap());
        let mut writes = std::iter::once(Ok((rdel::marker_key(b"b"), Some(Bytes::from_static(b"c")))));
        let c = s.commit_sorted(1, &mut writes, |_, _| Ok(()), &|_, _| Ok(()), |_| {}, vec![run]).unwrap();
        let run_id = |s: &std::path::Path, level: &str| -> Vec<u64> {
            manifest(s)[level].as_array().unwrap().iter().filter(|f| f.get("commit_ts").is_some_and(|t| t.as_u64() == Some(c))).map(|f| f["id"].as_u64().unwrap()).collect()
        };
        let l0 = run_id(dir.path(), "l0");
        assert_eq!(l0.len(), 1, "the run in L0 at its commit (crash={crash})");
        let reads = |s: &Arc<Store>, ts: u64, what: &str| {
            let got: Vec<(Vec<u8>, Vec<u8>)> = s.scan(b"b", b"c", ts).map(|r| { let (k, v) = r.unwrap(); (k, v.to_vec()) }).collect();
            assert_eq!(got.len(), 2000, "crash={crash}");
            for (i, (k, v)) in got.iter().enumerate() {
                assert_eq!((k.as_slice(), v.as_slice()), (key(i).as_slice(), format!("{what}{i}").as_bytes()), "crash={crash}");
            }
        };
        // (Held from before the commit: nothing moves, the old file is the pinned reader's. The
        // commit's files are frozen until a flush puts them in L0, as the background pass's
        // `flush_all` does before `place_linked`.)
        let placed = LINKED_PLACED.load(Ordering::Relaxed);
        s.flush_memtables().unwrap();
        s.place_linked().unwrap();
        assert_eq!(run_id(dir.path(), "l0"), l0, "moved under a snapshot from before its commit (crash={crash})");
        reads(&s, old, "old");
        reads(&s, c, "new");
        drop(pin);
        if crash {
            drop(s);
            s = Store::open(dir.path(), opts()).unwrap();
            assert_eq!(run_id(dir.path(), "l0"), l0, "the run in L0 after a crash before its move");
            reads(&s, s.visible_ts(), "new");
        }
        // (A scan open across the move, holding the old file and the run.)
        let now = s.visible_ts();
        let mut scan = s.scan(b"b", b"c", now);
        let first: Vec<_> = (&mut scan).take(1000).map(|r| r.unwrap()).collect();
        s.flush_memtables().unwrap();
        s.place_linked().unwrap();
        let rest: Vec<_> = scan.map(|r| r.unwrap()).collect();
        assert_eq!(first.len() + rest.len(), 2000, "crash={crash}");
        for (i, (k, v)) in first.iter().chain(&rest).enumerate() {
            assert_eq!((k.as_slice(), &v[..]), (key(i).as_slice(), format!("new{i}").as_bytes()), "crash={crash}");
        }
        assert!(LINKED_PLACED.load(Ordering::Relaxed) > placed, "crash={crash}");
        assert!(run_id(dir.path(), "l0").is_empty(), "crash={crash}");
        assert_eq!(run_id(dir.path(), "l1"), l0, "moved as it was, its file id kept (crash={crash})");
        reads(&s, s.visible_ts(), "new");
        // (Compaction runs as before: a write in the range merges with the moved file.)
        s.commit(vec![(key(7), Some(Bytes::from_static(b"seven")))], |_| Ok(())).unwrap();
        s.flush_memtables().unwrap();
        s.compact().unwrap();
        assert_eq!(s.get(&key(7), s.visible_ts()).unwrap().as_deref(), Some(&b"seven"[..]), "crash={crash}");
        assert_eq!(s.get(&key(8), s.visible_ts()).unwrap().as_deref(), Some(&b"new8"[..]), "crash={crash}");
        drop(s);
        let s = Store::open(dir.path(), opts()).unwrap();
        assert_eq!(s.get(&key(1999), s.visible_ts()).unwrap().as_deref(), Some(&b"new1999"[..]), "crash={crash}");
        s.close().unwrap();
    }
}
