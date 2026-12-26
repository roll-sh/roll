//! Drops stream their deletes (`Txn::delete_range`): DROP INDEX, REINDEX CONCURRENTLY's drop of
//! the old index and TRUNCATE (DROP TABLE's) delete every record of what they drop, a chunk at a time, past the chunk size, inside and
//! outside transaction blocks, rolled back or not, and with the transaction's own writes in
//! the range.

mod common;
use common::{engine_session, open_store};

fn one(s: &mut pg_engine::session::Session, sql: &str) -> String {
    let r = s.query(sql).unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    format!("{:?}", r.last().unwrap().rows)
}

/// Keys the store holds at its latest commit.
fn keys(store: &pg_engine::storage::Store) -> usize {
    store.scan_raw(&[], &[], store.visible_ts()).count()
}

#[test]
fn drops_delete_every_record() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path());
    let mut s = engine_session(store.clone(), "d");
    s.query("CREATE TABLE t (a int PRIMARY KEY, b int, c text)").unwrap();
    s.query("INSERT INTO t SELECT i, i % 100, 'x' || i FROM generate_series(1, 12000) i").unwrap();
    s.query("CREATE INDEX t_b ON t (b)").unwrap();
    s.query("CREATE INDEX t_c ON t (c)").unwrap();
    let before = keys(&store);

    // Rolled back: nothing goes.
    s.query("BEGIN").unwrap();
    s.query("DROP INDEX t_b").unwrap();
    s.query("ROLLBACK").unwrap();
    assert_eq!(one(&mut s, "SELECT count(*) FROM t WHERE b = 7"), "[[Int8(120)]]");
    assert_eq!(keys(&store), before);

    // Its 12,000 entries go (three chunks), and only they.
    s.query("DROP INDEX t_b").unwrap();
    let after = keys(&store);
    assert!(before - after >= 12_000 && before - after < 12_100, "{before} -> {after}");
    assert_eq!(one(&mut s, "SELECT count(*) FROM t WHERE c = 'x77'"), "[[Int8(1)]]");

    // REINDEX CONCURRENTLY: the copy's 12,000 entries in, the old index's out with it.
    s.query("REINDEX INDEX CONCURRENTLY t_c").unwrap();
    let reindexed = keys(&store);
    assert!(reindexed.abs_diff(after) < 100, "{after} -> {reindexed}");
    assert_eq!(one(&mut s, "SELECT count(*) FROM t WHERE c = 'x77'"), "[[Int8(1)]]");

    // TRUNCATE with the transaction's own rows in the range, then a savepoint rolled back.
    s.query("BEGIN").unwrap();
    s.query("INSERT INTO t SELECT i, 1, 'y' FROM generate_series(20001, 20500) i").unwrap();
    s.query("TRUNCATE t").unwrap();
    assert_eq!(one(&mut s, "SELECT count(*) FROM t"), "[[Int8(0)]]");
    s.query("INSERT INTO t VALUES (1, 1, 'z')").unwrap();
    s.query("SAVEPOINT p").unwrap();
    s.query("TRUNCATE t").unwrap();
    s.query("ROLLBACK TO p").unwrap();
    assert_eq!(one(&mut s, "SELECT a, c FROM t"), "[[Int4(1), Text(\"z\")]]");
    s.query("COMMIT").unwrap();
    assert_eq!(one(&mut s, "SELECT count(*), min(c) FROM t WHERE c = 'z'"), "[[Int8(1), Text(\"z\")]]");

    // DROP TABLE: every record of it.
    s.query("INSERT INTO t SELECT i, i, 'w' FROM generate_series(2, 9000) i").unwrap();
    let full = keys(&store);
    s.query("DROP TABLE t").unwrap();
    assert!(full - keys(&store) >= 9000 * 3, "{full} -> {}", keys(&store));
}

/// A native method's index (bloom: records written outside transactions, under its
/// relfilenode) is dropped with range deletions that leave a rebuild's records alone: a
/// TRUNCATE or REINDEX in a transaction block, then its scans, a DROP rolled back, a DROP.
#[test]
fn native_index_drops_keep_rebuilt_records() {
    let dir = tempfile::tempdir().unwrap();
    let store = open_store(dir.path());
    let mut s = engine_session(store.clone(), "d");
    s.query("CREATE EXTENSION bloom").unwrap();
    s.query("CREATE TABLE u (a int, b int)").unwrap();
    s.query("INSERT INTO u SELECT i, i % 50 FROM generate_series(1, 6000) i").unwrap();
    s.query("CREATE INDEX u_bl ON u USING bloom (a, b)").unwrap();
    s.query("SET enable_seqscan = off").unwrap();
    let plan = one(&mut s, "EXPLAIN (COSTS OFF) SELECT count(*) FROM u WHERE a = 7");
    assert!(plan.contains("u_bl"), "{plan}");
    let count = |s: &mut pg_engine::session::Session, a: i32| one(s, &format!("SELECT count(*) FROM u WHERE a = {a}"));
    for rebuild in ["TRUNCATE u", "REINDEX INDEX u_bl"] {
        s.query("BEGIN ISOLATION LEVEL REPEATABLE READ").unwrap();
        s.query(rebuild).unwrap();
        if rebuild.starts_with("TRUNCATE") {
            s.query("INSERT INTO u SELECT i, i % 50 FROM generate_series(1, 300) i").unwrap();
        }
        s.query("REINDEX INDEX u_bl").unwrap();
        assert_eq!(count(&mut s, 7), "[[Int8(1)]]", "{rebuild}");
        s.query("COMMIT").unwrap();
        pg_engine::ext::index_am::evict(s.state.db.instance, &[]);
        // A bitmap recheck can still find the row if only the metapage
        // remains. Check that the rebuilt data pages survived too.
        assert_eq!(one(&mut s, "SELECT pg_relation_size('u_bl') > 8192"), "[[Bool(true)]]");
        assert_eq!(count(&mut s, 7), "[[Int8(1)]]", "{rebuild}");
        assert_eq!(count(&mut s, 299), "[[Int8(1)]]", "{rebuild}");
        assert_eq!(count(&mut s, 301), "[[Int8(0)]]", "{rebuild}");
    }
    s.query("BEGIN").unwrap();
    s.query("DROP INDEX u_bl").unwrap();
    s.query("ROLLBACK").unwrap();
    assert_eq!(count(&mut s, 8), "[[Int8(1)]]");
    let before = keys(&store);
    s.query("DROP INDEX u_bl").unwrap();
    let after = keys(&store);
    assert!(before > after, "{before} -> {after}");
    // Only the index's records went: the table's rows stay.
    assert_eq!(one(&mut s, "SELECT count(*) FROM u"), "[[Int8(300)]]");
    assert!(after >= 300, "{after}");
}

/// Recovery reads only the newest marker at a given start. A heap-only
/// deletion must not narrow a previous engine's whole-table TRUNCATE.
#[test]
fn truncate_preserves_older_table_marker() {
    use pg_engine::storage::{keys::index_prefix, rdel::marker_key};
    let dir = tempfile::tempdir().unwrap();
    let retired = {
        let store = open_store(dir.path());
        let mut s = engine_session(store.clone(), "d");
        s.query("CREATE TABLE t (i int PRIMARY KEY)").unwrap();
        let cat = s.state.db.catalog();
        let oid = cat.tables.values().find(|t| t.name == "t").unwrap().oid;
        // A retired index entry outside the heap and all current indexes.
        let mut retired = index_prefix(oid, oid + 100);
        retired.push(1);
        store.commit(vec![(retired.clone(), Some(vec![1].into()))], |_| Ok(())).unwrap();
        let marker = marker_key(&index_prefix(oid, 0));
        let end = pg_engine::exec::toast::table_end(oid);
        store.commit(vec![(marker, Some(end.into()))], |_| Ok(())).unwrap();
        s.query("BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT count(*) FROM t").unwrap();
        let mut writer = pg_engine::session::Session::new(pg_engine::session::state::SessionState::new(
            s.state.db.clone(), s.state.cluster.clone(), "postgres", 4243,
        ));
        writer.query("INSERT INTO t VALUES (2)").unwrap();
        s.query("TRUNCATE t; INSERT INTO t VALUES (3); COMMIT").unwrap();
        retired
    };
    let store = open_store(dir.path());
    let mut s = engine_session(store.clone(), "d");
    assert_eq!(one(&mut s, "SELECT i FROM t"), "[[Int4(3)]]");
    assert!(store.get(&retired, store.visible_ts()).unwrap().is_none());
}

/// Native builds write outside the transaction. An aborted heap swap must
/// leave the previous index pointing at its original heap keys.
#[test]
fn native_indexes_follow_heap_swaps() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "d");
    s.query("CREATE EXTENSION vector;
             CREATE TABLE t(i int PRIMARY KEY, h vector(3), v vector(3));
             INSERT INTO t SELECT i, ('['||i||',1,1]')::vector, ('['||i||',1,1]')::vector
                 FROM generate_series(400,1,-1) i;
             CREATE INDEX hh ON t USING hnsw(h vector_l2_ops);
             CREATE INDEX vv ON t USING ivfflat(v vector_l2_ops) WITH (lists=4)").unwrap();
    for sql in ["BEGIN; CLUSTER t USING t_pkey; ROLLBACK", "CLUSTER t USING t_pkey", "VACUUM FULL t"] {
        s.query(sql).unwrap();
        pg_engine::ext::index_am::evict(s.state.db.instance, &[]);
        for reopen in [false, true] {
            if reopen {
                drop(s);
                s = engine_session(open_store(dir.path()), "d");
            }
            s.query("SET enable_seqscan=off; SET ivfflat.probes=4").unwrap();
            for (col, ix) in [("h", "hh"), ("v", "vv")] {
                let q = format!("SELECT i FROM t ORDER BY {col} <-> '[7,1,1]' LIMIT 1");
                assert!(one(&mut s, &format!("EXPLAIN (COSTS OFF) {q}")).contains(ix));
                assert_eq!(one(&mut s, &q), "[[Int4(7)]]", "{sql}, {ix}, reopen {reopen}");
            }
        }
    }
}

#[test]
fn refresh_keeps_the_previous_native_index_until_commit() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "d");
    s.query("CREATE EXTENSION vector;
             CREATE TABLE t(i int, v vector(3));
             INSERT INTO t SELECT i, ('['||i||',1,1]')::vector FROM generate_series(1,100) i;
             CREATE MATERIALIZED VIEW mv AS SELECT * FROM t;
             CREATE INDEX mv_h ON mv USING hnsw(v vector_l2_ops);
             INSERT INTO t VALUES (101,'[101,1,1]')").unwrap();
    for (end, expected) in [("ROLLBACK", 100), ("COMMIT", 101)] {
        s.query(&format!("BEGIN; REFRESH MATERIALIZED VIEW mv; {end}")).unwrap();
        pg_engine::ext::index_am::evict(s.state.db.instance, &[]);
        for reopen in [false, true] {
            if reopen {
                drop(s);
                s = engine_session(open_store(dir.path()), "d");
            }
            s.query("SET enable_seqscan=off").unwrap();
            let q = "SELECT i FROM mv ORDER BY v <-> '[101,1,1]' LIMIT 1";
            assert!(one(&mut s, &format!("EXPLAIN (COSTS OFF) {q}")).contains("mv_h"));
            assert_eq!(one(&mut s, q), format!("[[Int4({expected})]]"), "{end}, reopen {reopen}");
        }
    }
}

#[test]
fn vacuum_full_evaluates_each_index_once_as_owner() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "d");
    s.query(
        "CREATE EXTENSION bloom;
         CREATE ROLE alice;
         CREATE ROLE bob;
         CREATE TABLE t(i int);
         INSERT INTO t VALUES (1), (2), (3);
         CREATE FUNCTION mark(i int, tag text) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$
         BEGIN
           RAISE NOTICE '% % % %', tag, i, current_user, current_setting('search_path');
           RETURN i;
         END $$;
         CREATE INDEX t_bloom ON t USING bloom (mark(i, 'native')) WHERE i > 1;
         CREATE INDEX t_tree ON t (mark(i, 'tree'));
         ALTER TABLE t OWNER TO alice;
         GRANT MAINTAIN ON t TO bob;
         SET ROLE bob;",
    )
    .unwrap();
    s.notices.clear();
    s.query("VACUUM FULL t").unwrap();
    let actual: Vec<_> = s.notices.iter().map(|n| n.message.as_str()).collect();
    let expected = ["native 2", "native 3", "tree 1", "tree 2", "tree 3"]
        .map(|tag| format!("{tag} alice pg_catalog, pg_temp"));
    assert_eq!(actual, expected);
}
