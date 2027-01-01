//! Storage paths for big tables, run at small sizes (`sizing::with_max_versions` makes a
//! few thousand rows "too big to model"): index-only scans answered from the index entries,
//! against the same queries answered from the rows.

use pg_engine::engine::{Engine, EngineOptions};
use pg_engine::exec::scan::ROWS_FROM_INDEX_ENTRIES;
use pg_engine::exec::sizing::{estkeep, kept, with_max_versions};
use pg_engine::session::Session;
use pg_engine::storage::with_txn_spill_bytes;
use std::sync::atomic::Ordering;
use std::time::Duration;

fn open(dir: &std::path::Path) -> std::sync::Arc<Engine> {
    Engine::open(options(dir)).unwrap()
}

fn options(dir: &std::path::Path) -> EngineOptions {
    // (Scans with threads, whatever the plan: tests/helpers.rs.)
    pg_engine::exec::parallel_part::always_help(true);
    EngineOptions {
        data_dir: dir.to_path_buf(),
        cache_bytes: 4 << 20,
        memtable_bytes: 256 << 10,
        sync: false,
        idle_close: Duration::from_secs(60),
        superuser: "postgres".into(),
        password: None,
        server_files: None,
        server_programs: false,
        shared_preload_libraries: Vec::new(),
        locale: Default::default(),
        outbound: Vec::new(),
        max_prepared_transactions: 0,
        auth_files: Default::default(),
        settings: Vec::new(),
    }
}

fn rows(s: &mut Session, sql: &str) -> Vec<String> {
    let r = s.query(sql).unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    r.last()
        .unwrap()
        .rows
        .iter()
        .map(|row| format!("{row:?}"))
        .collect()
}

fn run(s: &mut Session, sql: &str) {
    for stmt in sql.split(";\n").map(str::trim).filter(|q| !q.is_empty()) {
        s.query(stmt).unwrap_or_else(|e| panic!("{stmt}: {e:?}"));
    }
}

/// Each query by index-only scan (checked in its plan) and by sequential scan: the same
/// rows.
fn same_both_ways(s: &mut Session, queries: &[&str]) {
    for q in queries {
        run(s, "SET enable_seqscan = off;\nSET enable_bitmapscan = off;\nSET enable_indexonlyscan = on");
        let plan = rows(s, &format!("EXPLAIN (COSTS OFF) {q}")).join("\n");
        assert!(plan.contains("Index Only Scan"), "{q}: {plan}");
        let made = ROWS_FROM_INDEX_ENTRIES.load(Ordering::Relaxed);
        let by_index = rows(s, q);
        assert!(ROWS_FROM_INDEX_ENTRIES.load(Ordering::Relaxed) > made, "{q}: rows were read");
        run(s, "RESET enable_seqscan;\nRESET enable_bitmapscan;\nSET enable_indexonlyscan = off;\nSET enable_indexscan = off");
        let by_rows = rows(s, q);
        run(s, "RESET enable_indexonlyscan;\nRESET enable_indexscan");
        assert_eq!(by_index, by_rows, "{q}");
    }
}

/// With workers off, an aggregation over a sequential scan of a table too big to model runs
/// inline (the workers' code on the session's thread, chunks cut by `scan::keyed_cuts`): the
/// rows the serial path gives, in a transaction that deleted and inserted rows again too
/// (agent 102 found 1,984 rows for 1,982 before 80b46ae1 fixed the cuts).
fn same_inline(s: &mut Session, q: &str) {
    run(s, "SET max_parallel_workers_per_gather = 0;\nSET enable_indexscan = off;\nSET enable_indexonlyscan = off;\nSET enable_bitmapscan = off");
    let serial = pg_engine::exec::parscan::without_serial_inline(|| rows(s, q));
    let inlined = pg_engine::exec::parscan::inline_started();
    let inline = rows(s, q);
    assert!(pg_engine::exec::parscan::inline_started() > inlined, "{q}: inline");
    run(s, "RESET max_parallel_workers_per_gather;\nRESET enable_indexscan;\nRESET enable_indexonlyscan;\nRESET enable_bitmapscan");
    assert_eq!(serial, inline, "{q}");
}

/// Past the model, an index-only scan after VACUUM reads its entries without heap fetches,
/// as PostgreSQL 18.6's visibility map has every page all-visible then (`Heap Fetches: 0`,
/// idx_tup_fetch unchanged; 20,000 rows, the model's limit 5,000). A write since makes its
/// entries heap fetches again (18.6: those on the pages written; here every one, the pages
/// not being known).
#[test]
fn index_only_scan_after_vacuum_fetches_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    with_max_versions(5000, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(
            &mut s,
            "CREATE TABLE hk (id int PRIMARY KEY, v int, pad text) WITH (autovacuum_enabled = off);
             INSERT INTO hk SELECT i, i, repeat('x', 80) FROM generate_series(1, 20000) i;
             VACUUM hk;
             SET enable_seqscan = off;
             SET enable_bitmapscan = off",
        );
        let fetches = |s: &mut Session| -> (String, String) {
            let plan = rows(s, "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) SELECT count(*) FROM hk WHERE id < 2000");
            let line = plan.iter().find(|l| l.contains("Heap Fetches")).cloned().unwrap_or_default();
            rows(s, "SELECT pg_stat_force_next_flush()");
            let f = rows(s, "SELECT idx_tup_fetch FROM pg_stat_user_tables WHERE relname = 'hk'");
            (line, f.concat())
        };
        let (line, before) = fetches(&mut s);
        assert!(line.contains("Heap Fetches: 0"), "{line}");
        let (_, again) = fetches(&mut s);
        assert_eq!(again, before, "idx_tup_fetch after VACUUM");
        // A parallel index-only scan's workers' rows count none either (`count_read`).
        run(
            &mut s,
            "SET max_parallel_workers_per_gather = 2; SET parallel_setup_cost = 0; SET parallel_tuple_cost = 0;
             SET min_parallel_index_scan_size = 0; SET min_parallel_table_scan_size = 0",
        );
        let plan = rows(&mut s, "EXPLAIN (COSTS OFF) SELECT count(*) FROM hk");
        assert!(plan.iter().any(|l| l.contains("Parallel Index Only Scan")), "{plan:?}");
        let started = pg_engine::exec::parscan::started();
        assert_eq!(rows(&mut s, "SELECT count(*) FROM hk"), ["[Int8(20000)]"]);
        assert!(pg_engine::exec::parscan::started() > started, "a parallel scan");
        rows(&mut s, "SELECT pg_stat_force_next_flush()");
        let parallel = rows(&mut s, "SELECT idx_tup_fetch FROM pg_stat_user_tables WHERE relname = 'hk'").concat();
        assert_eq!(parallel, before, "idx_tup_fetch after a parallel index-only scan");
        run(&mut s, "RESET max_parallel_workers_per_gather; RESET parallel_setup_cost; RESET parallel_tuple_cost; RESET min_parallel_index_scan_size; RESET min_parallel_table_scan_size");
        run(&mut s, "UPDATE hk SET v = v + 1 WHERE id = 10");
        let (line, _) = fetches(&mut s);
        assert!(!line.contains("Heap Fetches: 0"), "after a write: {line}");
    });
}

#[test]
fn index_only_scans_from_entries() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    with_max_versions(500, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        let mut other = eng.connect(2, "postgres", "postgres", "t").unwrap();
        run(
            &mut s,
            "CREATE TABLE big (id int NOT NULL, a int, t text, d date, pad text);
             INSERT INTO big SELECT i, i % 97, 'k' || (i % 13), DATE '2020-01-01' + i % 400, repeat('x', 30) FROM generate_series(1, 3000) i;
             CREATE INDEX big_a_t ON big (a, t DESC NULLS LAST);
             CREATE INDEX big_d ON big (d);
             UPDATE big SET a = NULL WHERE id % 50 = 0;
             UPDATE big SET t = NULL WHERE id % 70 = 0;
             UPDATE big SET pad = 'y' WHERE id % 3 = 0;
             DELETE FROM big WHERE id % 11 = 0;
             VACUUM ANALYZE big",
        );
        let queries = [
            "SELECT count(*) FROM big",
            "SELECT a, t FROM big WHERE a BETWEEN 10 AND 20 ORDER BY a, t DESC",
            "SELECT a, count(*) FROM big WHERE a IS NULL OR a < 5 GROUP BY a ORDER BY a",
            "SELECT t FROM big WHERE a = 42 ORDER BY t DESC NULLS LAST",
            "SELECT d, count(*) FROM big WHERE d >= DATE '2020-06-01' GROUP BY d ORDER BY d",
        ];
        same_both_ways(&mut s, &queries);
        // Uncommitted writes: the writer's own show, another session's don't.
        run(
            &mut s,
            "BEGIN;
             INSERT INTO big SELECT i, 7, 'new', DATE '2021-01-01', '' FROM generate_series(5001, 5100) i;
             UPDATE big SET a = 8 WHERE a = 9;
             DELETE FROM big WHERE a = 10",
        );
        same_both_ways(&mut s, &queries);
        same_both_ways(&mut other, &queries);
        run(&mut s, "COMMIT");
        same_both_ways(&mut other, &queries);
        // A cursor's snapshot sees the rows as they were when it opened.
        run(&mut s, "BEGIN;\nSET LOCAL enable_seqscan = off;\nSET LOCAL enable_bitmapscan = off;\nDECLARE c CURSOR FOR SELECT a FROM big WHERE a BETWEEN 7 AND 8 ORDER BY a");
        let before = rows(&mut other, "SELECT a FROM big WHERE a BETWEEN 7 AND 8 ORDER BY a");
        run(&mut s, "DELETE FROM big WHERE a = 7");
        let all = rows(&mut s, "FETCH ALL FROM c");
        assert_eq!(all, before);
        run(&mut s, "ROLLBACK");
    });
}

/// A table a COPY makes too big to model stops being modelled when the load goes in, not at
/// the next restart: its index-only scans are answered from the entries straight away.
#[test]
fn copy_past_the_model() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    with_max_versions(500, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE cp (id int NOT NULL, a int);\nCREATE INDEX cp_a ON cp (a)");
        let data: String = (1..=3000).map(|i| format!("{i}\t{}\n", i % 37)).collect();
        s.query_copy("COPY cp FROM STDIN", data.as_bytes()).unwrap();
        same_both_ways(
            &mut s,
            &["SELECT count(*) FROM cp", "SELECT a, count(*) FROM cp WHERE a < 9 GROUP BY a ORDER BY a"],
        );
    });
}

/// A table past the model rewritten by ALTER TABLE (a volatile default, a column's type): the
/// end of the ALTER measures the table and its indexes from the rows the rewrite wrote
/// (`Ddl::laid_out_rows`), not read again, and debug builds check that measure against the
/// one read from the rows as stored (`indexes_built`). pg_class has the rows the table holds.
#[test]
fn rewrite_past_the_model_measured_from_its_rows() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    with_max_versions(500, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE rw (id int NOT NULL, a int, b text);\nCREATE UNIQUE INDEX rw_id ON rw (id);\nCREATE INDEX rw_a ON rw (a)");
        let data: String = (1..=3000).map(|i| format!("{i}\t{}\t{}\n", i % 37, "x".repeat(i % 50))).collect();
        s.query_copy("COPY rw FROM STDIN", data.as_bytes()).unwrap();
        run(&mut s, "DELETE FROM rw WHERE id % 10 = 3");
        let given = pg_engine::session::ddl::MEASURED_FROM_ROWS.load(std::sync::atomic::Ordering::Relaxed);
        run(&mut s, "ALTER TABLE rw ADD COLUMN d int DEFAULT (random() * 100)::int");
        run(&mut s, "ALTER TABLE rw ALTER COLUMN a TYPE bigint");
        assert!(pg_engine::session::ddl::MEASURED_FROM_ROWS.load(std::sync::atomic::Ordering::Relaxed) >= given + 2, "measured from the rewrites' rows");
        assert_eq!(
            rows(&mut s, "SELECT relname, reltuples FROM pg_class WHERE relname IN ('rw', 'rw_id', 'rw_a') ORDER BY 1"),
            ["[Text(\"rw\"), Float4(2700.0)]", "[Text(\"rw_a\"), Float4(2700.0)]", "[Text(\"rw_id\"), Float4(2700.0)]"]
        );
        same_both_ways(&mut s, &["SELECT count(*) FROM rw WHERE a = 7", "SELECT count(*), sum(id) FROM rw WHERE id > 100"]);
    });
}

/// A prepared rewrite owns a different heap until COMMIT PREPARED.
/// A restart and rollback must leave the old heap's tuple positions intact.
#[test]
fn prepared_rewrite_keeps_heap_positions() {
    with_max_versions(10, || {
        for (reopen, commit) in [(true, false), (false, false), (true, true), (false, true)] {
            let dir = tempfile::tempdir().unwrap();
            let open = || Engine::open(EngineOptions { max_prepared_transactions: 2, ..options(dir.path()) }).unwrap();
            let mut eng = open();
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            run(&mut s, "CREATE TABLE t(id int, v int) WITH (autovacuum_enabled=off);
                INSERT INTO t SELECT i, i FROM generate_series(1, 200) i;
                CREATE UNIQUE INDEX t_i ON t(id)");
            let select = "SELECT ctid, xmin, v FROM t WHERE id IN (165, 201, 220) ORDER BY id";
            let before = rows(&mut s, select);
            assert_eq!(rows(&mut s, "SELECT ctid FROM t WHERE id = 165"), ["[Tid(0, 165)]"]);
            run(&mut s, "BEGIN");
            if !reopen {
                run(&mut s, "SAVEPOINT p;
                    ALTER TABLE t ALTER COLUMN v TYPE bigint;
                    ROLLBACK TO p");
                assert_eq!(rows(&mut s, select), before);
            }
            run(&mut s, "ALTER TABLE t ALTER COLUMN v TYPE bigint");
            if commit {
                // Rows appended to the new heap may also rely on its estimate.
                run(&mut s, "INSERT INTO t SELECT i, i FROM generate_series(201, 220) i");
            }
            let after = rows(&mut s, select);
            // Another session can flush dirty estimates even before PREPARE.
            let mut other = eng.connect(2, "postgres", "postgres", "t").unwrap();
            run(&mut other, "CREATE TABLE other_table(i int)");
            drop(other);
            run(&mut s, "PREPARE TRANSACTION 'rewrite'");
            if reopen {
                drop(s);
                eng.shutdown();
                drop(eng);
                eng = open();
                s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            }
            if commit {
                run(&mut s, "COMMIT PREPARED 'rewrite'");
                assert_eq!(rows(&mut s, select), after, "commit, reopen {reopen}");
            } else {
                run(&mut s, "ROLLBACK PREPARED 'rewrite'");
                assert_eq!(rows(&mut s, select), before, "rollback, reopen {reopen}");
            }
        }
    });
}

fn updated_heap(s: &mut Session) {
    run(s, "CREATE TABLE t(id int, v int) WITH (autovacuum_enabled=off);
        INSERT INTO t SELECT i,i FROM generate_series(1,200) i;
        CREATE UNIQUE INDEX t_i ON t(id);
        UPDATE t SET v=v+1 WHERE id%7=0");
}

/// After an unclean close there is no page cache. The durable estimate
/// still places rows that updates appended beyond the original fill.
#[test]
fn crash_keeps_updated_heap_offsets_reserved() {
    with_max_versions(10, || {
        let dir = tempfile::tempdir().unwrap();
        let unique = "SELECT count(*), count(DISTINCT ctid) FROM t";
        let moved = "SELECT id, ctid FROM t WHERE id IN (1,2,3,4,5,6,200,201) ORDER BY id";
        let before = {
            let eng = open(dir.path());
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            run(&mut s, "CREATE TABLE t(id int, k int, v int, pad text) WITH (autovacuum_enabled=off);
                INSERT INTO t SELECT i,i,i,'p' FROM generate_series(1,600) i;
                CREATE UNIQUE INDEX t_i ON t(id);
                CREATE INDEX t_k ON t(k);
                UPDATE t SET k=k+1 WHERE id IN (110,290);
                UPDATE t SET v=v+1 WHERE id IN (1,2,3);
                UPDATE t SET v=v+1 WHERE id IN (4,5,6,200,201)");
            assert_eq!(rows(&mut s, unique), ["[Int8(600), Int8(600)]"]);
            rows(&mut s, moved)
        };
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "UPDATE t SET v=v+1 WHERE id IN (7,8,9,11,202,203);
            UPDATE t SET v=v+1 WHERE id IN (12,13,204)");
        assert_eq!(rows(&mut s, moved), before);
        assert_eq!(rows(&mut s, unique), ["[Int8(600), Int8(600)]"]);
    });
}

/// VACUUM frees more than a page in total, but the new version is too
/// wide for any of the holes. Other rows must still be found by ctid.
#[test]
fn update_past_vacuum_holes_preserves_other_ctids() {
    with_max_versions(10, || {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE t(id int, pad text) WITH (autovacuum_enabled=off);
            INSERT INTO t SELECT i,'p' FROM generate_series(1,2000) i;
            DELETE FROM t WHERE id%7=0;
            VACUUM t");
        let probe = "SELECT id FROM t WHERE ctid='(0,36)'::tid";
        assert_eq!(rows(&mut s, probe), ["[Int4(36)]"]);
        run(&mut s, "UPDATE t SET pad=repeat('x',1600) WHERE id=1");
        assert_eq!(rows(&mut s, probe), ["[Int4(36)]"]);
        assert_eq!(rows(&mut s, "SELECT count(*), count(DISTINCT ctid) FROM t"), ["[Int8(1715), Int8(1715)]"]);
    });
}

/// PostgreSQL 18.6 fills the released slots on page zero before the
/// wider row needs page eight. New and surviving rows stay addressable.
#[test]
fn insert_into_vacuum_holes() {
    with_max_versions(10, || {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE holes(id int, pad text) WITH (autovacuum_enabled=off);
            INSERT INTO holes SELECT i,'p' FROM generate_series(1,2000) i;
            DELETE FROM holes WHERE id%7=0;
            VACUUM holes;
            CREATE TABLE c(id int, pad text) WITH (autovacuum_enabled=off);
            INSERT INTO c SELECT i,'p' FROM generate_series(1,2000) i;
            DELETE FROM c WHERE id%7=0;
            VACUUM c");
        let put = rows(&mut s, "INSERT INTO holes SELECT i,'a' FROM generate_series(2001,2006) i RETURNING id,ctid");
        assert_eq!(put, [
            "[Int4(2001), Tid(0, 7)]", "[Int4(2002), Tid(0, 14)]", "[Int4(2003), Tid(0, 21)]",
            "[Int4(2004), Tid(0, 28)]", "[Int4(2005), Tid(0, 35)]", "[Int4(2006), Tid(0, 42)]",
        ]);
        assert_eq!(rows(&mut s, "INSERT INTO holes VALUES(2007,repeat('w',1600)) RETURNING id,ctid"), ["[Int4(2007), Tid(8, 5)]"]);
        assert_eq!(rows(&mut s, "INSERT INTO holes VALUES(2008,'x') RETURNING ctid"), ["[Tid(8, 12)]"]);
        let check = |s: &mut Session| {
            assert_eq!(rows(s, "SELECT id FROM holes WHERE id IN (2005,36)"), ["[Int4(2005)]", "[Int4(36)]"]);
            assert_eq!(rows(s, "SELECT id FROM holes WHERE ctid='(0,35)'::tid"), ["[Int4(2005)]"]);
            assert_eq!(rows(s, "SELECT id FROM holes WHERE ctid='(0,36)'::tid"), ["[Int4(36)]"]);
            assert_eq!(rows(s, "SELECT id,ctid FROM holes WHERE id > 2000 ORDER BY id LIMIT 6"), put);
            assert_eq!(rows(s, "SELECT count(*), count(DISTINCT ctid) FROM holes"), ["[Int8(1723), Int8(1723)]"]);
        };
        check(&mut s);
        drop(s);
        eng.shutdown();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        check(&mut s);

        // A restored map serves both stored COPY and indexed COPY.
        // CREATE INDEX drops the cached target, so the next search
        // starts on page one.
        s.query_copy("COPY c FROM STDIN", b"2001\ta\n2002\ta\n2003\ta\n2004\ta\n2005\ta\n2006\ta\n").unwrap();
        assert_eq!(rows(&mut s, "SELECT id,ctid FROM c WHERE id>=2001 ORDER BY id"), put);
        run(&mut s, "CREATE INDEX ci ON c(id)");
        s.query_copy("COPY c FROM STDIN", b"2007\ta\n2008\ta\n2009\ta\n").unwrap();
        assert_eq!(rows(&mut s, "SELECT id,ctid FROM c WHERE id>=2007 ORDER BY id"), [
            "[Int4(2007), Tid(1, 5)]", "[Int4(2008), Tid(1, 12)]", "[Int4(2009), Tid(1, 19)]",
        ]);

        // A single released slot on the fill page, even though the
        // live rows take as many pages as before VACUUM.
        run(&mut s, "CREATE TABLE small(id int, v int) WITH (autovacuum_enabled=off);
            INSERT INTO small SELECT i,i FROM generate_series(1,200) i;
            DELETE FROM small WHERE id=35;
            VACUUM small");
        assert_eq!(rows(&mut s, "INSERT INTO small VALUES(201,42) RETURNING ctid"), ["[Tid(0, 35)]"]);
        assert_eq!(rows(&mut s, "INSERT INTO small VALUES(202,42) RETURNING ctid"), ["[Tid(0, 201)]"]);
    });
}

/// PostgreSQL 18.6 checks whether to prune when the scan reaches
/// a page. Filling it further during the same visit cannot trigger
/// another check partway through the UPDATE.
#[test]
fn prune_once_per_page_visit() {
    with_max_versions(10, || {
        for indexed in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let eng = open(dir.path());
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            run(&mut s, "CREATE TABLE p(i int,v int) WITH (autovacuum_enabled=off)");
            if indexed {
                run(&mut s, "CREATE INDEX p_i ON p(i);
                    SET enable_seqscan=off;
                    SET enable_bitmapscan=off");
            }
            // 204 tuples leave 820 bytes for the next tuple. The first
            // update takes that below the 819-byte prune threshold.
            run(&mut s, "INSERT INTO p SELECT i,i FROM generate_series(1,204) i;
                DELETE FROM p WHERE i>199");
            let placed = rows(&mut s, "UPDATE p SET v=v+1 WHERE i<=26 RETURNING i,ctid");
            assert_eq!(placed.len(), 26);
            assert_eq!(&placed[21..], [
                "[Int4(22), Tid(0, 226)]", "[Int4(23), Tid(1, 1)]", "[Int4(24), Tid(1, 2)]",
                "[Int4(25), Tid(1, 3)]", "[Int4(26), Tid(1, 4)]",
            ], "indexed {indexed}");
            // The next visit can prune. The old HOT roots and deleted
            // rows keep their offsets, so new tuples start at 227.
            let more = rows(&mut s, "UPDATE p SET v=v+1 WHERE i<=5 RETURNING i,ctid");
            assert_eq!(more[0], "[Int4(1), Tid(0, 227)]");
            assert_eq!(more[4], "[Int4(5), Tid(0, 231)]");
        }
    });
}

/// A bulk DELETE over a whole table past the model prunes the pages an UPDATE left at once, before
/// it reads them (`EstPrune::all_now`), and leaves the table as the DELETE that prunes each as it
/// comes to it: the same counts and free space, and the same places for the rows written after it.
/// So do one that fails halfway and one rolled back to a savepoint. Where another session may
/// make it wait, or something in the statement may look at the pages, it goes the other way.
#[test]
fn a_bulk_delete_prunes_first() {
    let first = || pg_engine::exec::sizing::PRUNED_FIRST.get();
    with_max_versions(1000, || {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        let mut o = eng.connect(2, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE EXTENSION pg_freespacemap;
CREATE FUNCTION pages() RETURNS bigint LANGUAGE plpgsql STABLE AS 'BEGIN RETURN 1; END'");
        let make = |s: &mut Session, t: &str| {
            run(s, &format!("CREATE TABLE {t} (id int NOT NULL, a int NOT NULL, b text) WITH (autovacuum_enabled = off, fillfactor = 70);
INSERT INTO {t} SELECT g, g * 7919 % 1000, 'some text ' || g % 100 FROM generate_series(1, 6000) g;
CREATE INDEX ON {t} (a);
CREATE UNIQUE INDEX ON {t} (id);
UPDATE {t} SET b = b || '+' WHERE id % 2 = 0;
UPDATE {t} SET b = b || '-' WHERE id % 5 = 0"));
        };
        let seen = |s: &mut Session, t: &str| {
            run(s, "SELECT pg_stat_force_next_flush()");
            let mut out = Vec::new();
            for q in [
                "SELECT n_live_tup, n_dead_tup, n_tup_del, n_tup_hot_upd FROM pg_stat_user_tables WHERE relname = '{t}'",
                "SELECT count(*), sum(avail) FROM pg_freespace('{t}')",
                "SELECT id, ctid, b FROM {t} ORDER BY id",
            ] {
                out.push(rows(s, &q.replace("{t}", t)));
            }
            out
        };
        // (How the DELETE ends; then the rows after it.)
        for (n, (before, delete, fails, after)) in [
            ("", "DELETE FROM {t} WHERE id % 4 = 1", false, ""),
            ("", "DELETE FROM {t}", false, ""),
            ("BEGIN;\nSAVEPOINT a", "DELETE FROM {t} WHERE id % 4 = 1", false, "ROLLBACK TO a;\nCOMMIT"),
            ("BEGIN ISOLATION LEVEL REPEATABLE READ;\nSELECT 1 FROM pg_class LIMIT 1", "DELETE FROM {t} WHERE id % 4 = 1", true, "ROLLBACK"),
        ]
        .into_iter()
        .enumerate()
        {
            let (now, by) = (format!("now{n}"), format!("by{n}"));
            make(&mut s, &now);
            make(&mut s, &by);
            run(&mut o, &format!("BEGIN;\nLOCK TABLE {by} IN ROW SHARE MODE;\nLOCK TABLE {now} IN ACCESS SHARE MODE"));
            for (t, more) in [(&now, 1), (&by, 0)] {
                run(&mut s, before);
                if fails {
                    // (A row changed since the snapshot: the DELETE comes to it after 4,000 others.)
                    let mut c = eng.connect(3, "postgres", "postgres", "t").unwrap();
                    run(&mut c, &format!("UPDATE {t} SET a = a WHERE id = 4001"));
                }
                let was = first();
                let r = s.query(&delete.replace("{t}", t));
                assert_eq!(r.is_err(), fails, "{t}: {:?}", r.err());
                assert_eq!(first() - was, more, "{t}: {delete}");
                run(&mut s, after);
            }
            run(&mut o, "COMMIT");
            // (Failed, it counts the dead rows of the pages behind the failure as pruned too: another
            // n_dead_tup until a VACUUM counts afresh.)
            let mut counts = !fails;
            let same = |s: &mut Session, what: &str, counts: bool| {
                let (mut a, mut b) = (seen(s, &now), seen(s, &by));
                if !counts {
                    (a[0].clear(), b[0].clear());
                }
                assert_eq!(a, b, "{n}, {delete}: {what}");
            };
            same(&mut s, "after the DELETE", counts);
            for step in ["UPDATE {t} SET b = b || '*' WHERE id % 3 = 0", "INSERT INTO {t} SELECT g, g, 'new' FROM generate_series(7001, 7300) g", "VACUUM {t}", "UPDATE {t} SET b = b || '/' WHERE id % 7 = 0"] {
                for t in [&now, &by] {
                    run(&mut s, &step.replace("{t}", t));
                }
                counts |= step.starts_with("VACUUM");
                same(&mut s, step, counts);
            }
        }
        // What could look at the pages, or wait, on the way.
        make(&mut s, "x");
        run(&mut s, "CREATE FUNCTION tf() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN OLD; END'");
        let trigger = |w: &str| format!("CREATE TRIGGER tr {w} DELETE ON x FOR EACH ROW EXECUTE FUNCTION tf()");
        for (before, delete) in [
            (String::new(), "DELETE FROM x WHERE id % 4 = 1 RETURNING ctid"),
            (String::new(), "DELETE FROM x WHERE id % 4 = pages()"),
            (String::new(), "DELETE FROM x WHERE id % 4 = 1 AND ctid > '(3,0)'"),
            (String::new(), "DELETE FROM x WHERE id % 4 = 1 AND EXISTS (SELECT 1 FROM x y WHERE y.id = x.id + 1)"),
            (trigger("BEFORE"), "DELETE FROM x WHERE id % 4 = 1"),
            (trigger("AFTER"), "DELETE FROM x WHERE id % 4 = 1"),
        ] {
            run(&mut s, &format!("BEGIN;\n{before}"));
            let was = first();
            run(&mut s, delete);
            assert_eq!(first(), was, "{before} {delete}");
            run(&mut s, "ROLLBACK");
        }
    });
}

/// A TID fetch goes straight to the tuple. A TID range scan reads and
/// prunes the page, even when none of the requested offsets is live.
#[test]
fn prune_tid_range_but_not_direct_fetches() {
    with_max_versions(10, || {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        for (sql, expected) in [
            ("SELECT i FROM p WHERE ctid='(0,5)'", "[Tid(1, 4)]"),
            ("SELECT i FROM p WHERE ctid=ANY(ARRAY['(0,5)'::tid,'(0,60)'])", "[Tid(1, 4)]"),
            ("DELETE FROM p WHERE ctid='(0,50)'", "[Tid(1, 4)]"),
            ("UPDATE p SET v=v+1 WHERE ctid='(0,50)'", "[Tid(1, 5)]"),
            ("SELECT i FROM p WHERE ctid >= '(0,5)' AND ctid < '(0,7)'", "[Tid(0, 230)]"),
        ] {
            run(&mut s, "CREATE TABLE p(i int,v int) WITH (autovacuum_enabled=off);
                INSERT INTO p SELECT i,i FROM generate_series(1,200) i;
                UPDATE p SET v=v+1 WHERE i<=10");
            run(&mut s, sql);
            let placed = rows(&mut s, "INSERT INTO p SELECT i,i FROM generate_series(201,220) i RETURNING ctid");
            assert_eq!(placed[19], expected, "{sql}");
            run(&mut s, "DROP TABLE p");
        }
    });
}

#[test]
fn generated_tid_qual_puts_ctid_first() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, "CREATE TABLE p(i int,v int);
        SET enable_seqscan=off");
    for equality in ["p.ctid = v.column1", "v.column1 = p.ctid"] {
        let plan = s.query(&format!("EXPLAIN (COSTS OFF) SELECT i FROM p WHERE EXISTS
            (SELECT 1 FROM (VALUES ('(0,1)'::tid), ('(0,2)'::tid)) v WHERE {equality})")).unwrap();
        let cond = plan[0].rows.iter().find_map(|r| r[0].as_str()?.trim().strip_prefix("TID Cond: "));
        assert_eq!(cond, Some(r#"(ctid = "*VALUES*".column1)"#));
    }
}

/// Only workers fetching rows on the last page make room there.
#[test]
fn parallel_index_prunes_visited_pages() {
    use pg_engine::exec::scan::PAR_INDEX_WORKERS;
    with_max_versions(10, || {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        for (sql, aggregate, expected) in [
            ("SELECT sum(v) FROM pi WHERE i >= 19889", "[Int8(2233886)]", "[Tid(88, 244)]"),
            ("SELECT sum(v) FROM pi WHERE i < 1500", "[Int8(1124250)]", "[Tid(89, 18)]"),
            ("SELECT sum(i) FROM pi WHERE i >= 19889", "[Int8(2233784)]", "[Tid(88, 244)]"),
            ("SELECT count(*) FROM pi WHERE i >= 19889", "[Int8(112)]", "[Tid(88, 244)]"),
            ("SELECT sum(v) FROM pi WHERE i >= 19889 AND v < 0", "[Null]", "[Tid(88, 244)]"),
            ("SELECT 1/(v-v) FROM pi WHERE i >= 19889", "22012", "[Tid(88, 244)]"),
        ] {
            run(&mut s, "CREATE TABLE pi(i int,v int) WITH (autovacuum_enabled=off);
                INSERT INTO pi SELECT i,i FROM generate_series(1,20000) i;
                CREATE INDEX pi_i ON pi(i);
                VACUUM ANALYZE pi;
                UPDATE pi SET v=v+1 WHERE i BETWEEN 19889 AND 19990;
                SET max_parallel_workers_per_gather=2;
                SET parallel_setup_cost=0;
                SET parallel_tuple_cost=0;
                SET min_parallel_table_scan_size=0;
                SET min_parallel_index_scan_size=0;
                SET enable_seqscan=off;
                SET enable_bitmapscan=off");
            let workers = || PAR_INDEX_WORKERS.with(|v| v.get());
            let before = workers();
            if aggregate == "22012" {
                assert_eq!(s.query(sql).unwrap_err().code, aggregate);
            } else {
                assert_eq!(rows(&mut s, sql), [aggregate], "{sql}");
            }
            assert!(workers() > before, "{sql}");
            run(&mut s, "RESET ALL");
            let placed = rows(&mut s, "INSERT INTO pi SELECT i,i FROM generate_series(20001,20030) i RETURNING ctid");
            assert_eq!(placed[29], expected, "{sql}");
            run(&mut s, "DROP TABLE pi");
        }
    });
}

#[test]
fn vacuum_marks_only_pages_without_pending_versions_all_visible() {
    with_max_versions(10, || {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        let mut reader = eng.connect(1, "postgres", "postgres", "r").unwrap();
        run(&mut s, "CREATE TABLE rv(i int,v int) WITH (autovacuum_enabled=off);
            INSERT INTO rv SELECT i,i FROM generate_series(1,20000) i;
            CREATE INDEX rv_i ON rv(i);
            VACUUM rv;
            SET enable_seqscan=off;
            SET enable_bitmapscan=off");
        run(&mut reader, "BEGIN ISOLATION LEVEL REPEATABLE READ");
        assert_eq!(rows(&mut reader, "SELECT count(*) FROM rv"), ["[Int8(20000)]"]);
        run(&mut s, "DELETE FROM rv WHERE i BETWEEN 19000 AND 19100;
            VACUUM rv");
        let pages = "SELECT relpages, relallvisible FROM pg_class WHERE relname='rv'";
        let fetches = |s: &mut Session, pred: &str| {
            let plan = s.query(&format!("EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF)
                SELECT count(i) FROM rv WHERE {pred}")).unwrap();
            let n = plan[0].rows.iter().find_map(|r| r[0].as_str()?.trim().strip_prefix("Heap Fetches: "));
            n.unwrap().parse::<usize>().unwrap()
        };
        // Page 84 holds 18985..19210. Probe through its first fifteen
        // surviving entries, so the range also covers all-visible pages.
        for commit in [false, true] {
            if commit {
                run(&mut reader, "COMMIT");
            }
            assert_eq!(rows(&mut s, pages), ["[Int4(89), Int4(88)]"]);
            assert_eq!(fetches(&mut s, "i < 5000"), 0);
            assert_eq!(fetches(&mut s, "i BETWEEN 18801 AND 18999"), 15);
            assert_eq!(fetches(&mut s, "i > 19210"), 0);
        }
        run(&mut s, "SET max_parallel_workers_per_gather=2;
            SET parallel_setup_cost=0;
            SET parallel_tuple_cost=0;
            SET min_parallel_table_scan_size=0;
            SET min_parallel_index_scan_size=0");
        let workers = || pg_engine::exec::scan::PAR_INDEX_WORKERS.with(|v| v.get());
        let index_fetches = |s: &mut Session| {
            run(s, "SELECT pg_stat_force_next_flush()");
            let r = s.query("SELECT idx_tup_fetch FROM pg_stat_user_indexes WHERE indexrelname='rv_i'").unwrap();
            r[0].rows[0][0].as_i64().unwrap()
        };
        let before = index_fetches(&mut s);
        let started = workers();
        assert_eq!(rows(&mut s, "SELECT count(i) FROM rv WHERE i < 19000"), ["[Int8(18999)]"]);
        assert!(workers() > started);
        assert_eq!(index_fetches(&mut s) - before, 15);
        run(&mut s, "VACUUM rv");
        assert_eq!(rows(&mut s, pages), ["[Int4(89), Int4(89)]"]);
        assert_eq!(fetches(&mut s, "i > 18800"), 0);

        // The first rows still carry the TIDs stamped before the heap
        // crossed the model limit. Now the affected page is theirs.
        run(&mut reader, "BEGIN ISOLATION LEVEL REPEATABLE READ");
        assert_eq!(rows(&mut reader, "SELECT count(*) FROM rv"), ["[Int8(19899)]"]);
        run(&mut s, "DELETE FROM rv WHERE i=20;
            VACUUM rv");
        assert_eq!(fetches(&mut s, "i <= 10"), 10);
        assert_eq!(fetches(&mut s, "i BETWEEN 227 AND 240"), 0);
        run(&mut reader, "COMMIT");
    });
}

#[test]
fn vacuum_with_an_old_snapshot_still_needs_heap_fetches() {
    with_max_versions(10, || {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        let mut reader = eng.connect(1, "postgres", "postgres", "r").unwrap();
        run(&mut s, "CREATE TABLE rv(i int,v int) WITH (autovacuum_enabled=off);
            INSERT INTO rv SELECT i,i FROM generate_series(1,1000) i;
            CREATE INDEX rv_i ON rv(i);
            VACUUM rv;
            SET enable_seqscan=off;
            SET enable_bitmapscan=off");
        run(&mut reader, "BEGIN ISOLATION LEVEL REPEATABLE READ");
        assert_eq!(rows(&mut reader, "SELECT count(*) FROM rv"), ["[Int8(1000)]"]);
        run(&mut s, "DELETE FROM rv WHERE i%50=0;
            VACUUM rv");
        let all_visible = |s: &mut Session| {
            let plan = rows(s, "EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF, BUFFERS OFF) SELECT count(i) FROM rv WHERE i<900");
            assert!(plan.iter().any(|l| l.contains("Index Only Scan")), "{plan:?}");
            plan.iter().find(|l| l.contains("Heap Fetches")).unwrap().contains("Heap Fetches: 0")
        };
        assert!(!all_visible(&mut s));
        assert_eq!(rows(&mut reader, "SELECT count(*) FROM rv"), ["[Int8(1000)]"]);
        run(&mut reader, "COMMIT");
        assert!(!all_visible(&mut s));
        run(&mut s, "VACUUM rv");
        assert!(all_visible(&mut s));
    });
}

/// A SELECT can make space for a later INSERT. With no intervening
/// page read the last four tuples instead go to a new page.
#[test]
fn prune_on_heap_read_before_insert() {
    with_max_versions(10, || {
        for scan in ["none", "sequential", "index", "count", "reopen"] {
            let dir = tempfile::tempdir().unwrap();
            let mut eng = open(dir.path());
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            run(&mut s, "CREATE TABLE p(i int,v int) WITH (autovacuum_enabled=off)");
            if scan == "index" {
                run(&mut s, "CREATE UNIQUE INDEX p_i ON p(i)");
            }
            run(&mut s, "INSERT INTO p SELECT i,i FROM generate_series(1,200) i;
                UPDATE p SET v=v+1 WHERE i<=10");
            if scan == "index" {
                run(&mut s, "SET enable_seqscan=off;
                    SET enable_bitmapscan=off");
            }
            if scan == "count" {
                assert_eq!(rows(&mut s, "SELECT count(*) FROM p"), ["[Int8(200)]"]);
            } else if scan != "none" {
                assert_eq!(rows(&mut s, "SELECT v FROM p WHERE i=190"), ["[Int4(190)]"]);
            }
            if scan == "reopen" {
                drop(s);
                eng.shutdown();
                eng = open(dir.path());
                s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            }
            let placed = rows(&mut s, "INSERT INTO p SELECT i,i FROM generate_series(201,220) i RETURNING ctid");
            assert_eq!(placed[19], if scan == "none" { "[Tid(1, 4)]" } else { "[Tid(0, 230)]" }, "{scan}");
        }

        // Stopping on the first page leaves the second page untouched.
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE p(i int,v int) WITH (autovacuum_enabled=off);
            INSERT INTO p SELECT i,i FROM generate_series(1,426) i;
            UPDATE p SET v=v+1 WHERE i>226 AND i<=236");
        assert_eq!(rows(&mut s, "SELECT i FROM p LIMIT 1"), ["[Int4(1)]"]);
        let placed = rows(&mut s, "INSERT INTO p SELECT i,i FROM generate_series(427,446) i RETURNING ctid");
        assert_eq!(placed[19], "[Tid(2, 4)]");
    });
}

/// VACUUM frees the redirects of HOT chains that left their page. PostgreSQL
/// 18.6 reuses the lowest free line pointer on each subsequent UPDATE.
/// RETURNING and a later scan see the same version even when its TID
/// lives only in the estimate.
#[test]
fn update_reuses_distinct_heap_slots_after_vacuum() {
    with_max_versions(10, || {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        updated_heap(&mut s);
        let placed = rows(&mut s, "UPDATE t SET v=99 WHERE id IN (1,2,3) RETURNING id, ctid");
        assert_eq!(placed, ["[Int4(1), Tid(0, 227)]", "[Int4(2), Tid(0, 228)]", "[Int4(3), Tid(0, 229)]"]);
        assert_eq!(rows(&mut s, "SELECT id, ctid FROM t WHERE id IN (1,2,3) ORDER BY id"), placed);
        run(&mut s, "UPDATE t SET v=v+1 WHERE id%5=0;
            VACUUM t");
        let reused = rows(&mut s, "UPDATE t SET v=v+1 WHERE id IN (4,6,8) RETURNING id, ctid");
        assert_eq!(reused, ["[Int4(4), Tid(0, 35)]", "[Int4(6), Tid(0, 70)]", "[Int4(8), Tid(0, 105)]"]);
        assert_eq!(rows(&mut s, "SELECT id, ctid FROM t WHERE id IN (4,6,8) ORDER BY id"), reused);
        assert_eq!(rows(&mut s, "SELECT id FROM t WHERE ctid='(0,70)'::tid"), ["[Int4(6)]"]);
        let unique = "SELECT count(*), count(DISTINCT ctid) FROM t";
        assert_eq!(rows(&mut s, unique), ["[Int8(200), Int8(200)]"]);
        run(&mut s, "UPDATE t SET v=v+1 WHERE id IN (1,2,3,11,22,165)");
        assert_eq!(rows(&mut s, unique), ["[Int8(200), Int8(200)]"]);
    });
}

/// A full page's UPDATE can reuse a line pointer on another page via the
/// free space map. The DELETE of row 1 was rolled back, so its slot stays
/// occupied, including across a clean restart before or after VACUUM.
#[test]
fn free_space_map_skips_rolled_back_deletes() {
    with_max_versions(10, || {
        for vacuum_first in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            {
                let eng = open(dir.path());
                let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
                run(&mut s, "CREATE TABLE t(id int, v int) WITH (autovacuum_enabled=off);
                    INSERT INTO t SELECT i,i FROM generate_series(1,500) i;
                    CREATE UNIQUE INDEX t_i ON t(id);
                    BEGIN;
                    DELETE FROM t WHERE id=1;
                    ROLLBACK;
                    DELETE FROM t WHERE id BETWEEN 2 AND 21");
                if vacuum_first {
                    run(&mut s, "VACUUM t");
                }
                drop(s);
                eng.shutdown();
            }
            let eng = open(dir.path());
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            if !vacuum_first {
                run(&mut s, "VACUUM t");
            }
            let moved = rows(&mut s, "UPDATE t SET v=v+1 WHERE id IN (350,352,354) RETURNING id, ctid");
            assert_eq!(moved, ["[Int4(350), Tid(0, 2)]", "[Int4(352), Tid(0, 3)]", "[Int4(354), Tid(0, 4)]"]);
            assert_eq!(rows(&mut s, "SELECT id, ctid FROM t WHERE id IN (1,350,352,354) ORDER BY id"),
                ["[Int4(1), Tid(0, 1)]", "[Int4(350), Tid(0, 2)]", "[Int4(352), Tid(0, 3)]", "[Int4(354), Tid(0, 4)]"]);
            assert_eq!(rows(&mut s, "SELECT count(*), count(DISTINCT ctid) FROM t"), ["[Int8(480), Int8(480)]"]);
        }
    });
}

/// PostgreSQL 18.6 reuses both committed holes even when the first
/// delete's xid has fallen out of the recent-status cache. The older
/// rolled-back delete must never make the live first slot available.
#[test]
fn vacuum_reuses_slots_past_recent_xids() {
    with_max_versions(10, || {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE x(i int,v int) WITH (autovacuum_enabled=off);
            CREATE TABLE y(i int,v int) WITH (autovacuum_enabled=off);
            INSERT INTO x SELECT i,i FROM generate_series(1,200) i;
            INSERT INTO y SELECT * FROM x;
            BEGIN;
            DELETE FROM x WHERE i=1;
            DELETE FROM y WHERE i=1;
            ROLLBACK;
            BEGIN;
            DELETE FROM x WHERE i=2;
            DELETE FROM y WHERE i=2;
            COMMIT;
            BEGIN;
            DELETE FROM x WHERE i=3;
            DELETE FROM y WHERE i=3;
            COMMIT");
        for _ in 0..4095 {
            run(&mut s, "SELECT pg_current_xact_id()");
        }
        let check = |s: &mut Session, table: &str| {
            run(s, &format!("VACUUM {table}"));
            assert_eq!(rows(s, &format!("INSERT INTO {table} VALUES(201,42),(202,42) RETURNING ctid")),
                ["[Tid(0, 2)]", "[Tid(0, 3)]"], "{table}");
            assert_eq!(rows(s, &format!("SELECT i,ctid FROM {table} WHERE i IN (1,201,202) ORDER BY i")),
                ["[Int4(1), Tid(0, 1)]", "[Int4(201), Tid(0, 2)]", "[Int4(202), Tid(0, 3)]"]);
            assert_eq!(rows(s, &format!("SELECT count(*), count(DISTINCT ctid) FROM {table}")), ["[Int8(200), Int8(200)]"]);
        };
        check(&mut s, "x");
        drop(s);
        eng.shutdown();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        check(&mut s, "y");
    });
}

/// SET UNLOGGED can rewrite the rows after the ALTER has already drained
/// its rewrite list, to materialize a default or include a concurrent commit.
#[test]
fn rollback_after_rekey() {
    with_max_versions(10, || {
        for concurrent in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let eng = open(dir.path());
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            updated_heap(&mut s);
            let probe = "SELECT ctid, xmin, v FROM t WHERE id=165";
            let initial = rows(&mut s, probe);
            assert_eq!(rows(&mut s, "SELECT ctid FROM t WHERE id=165"), ["[Tid(0, 165)]"]);
            if concurrent {
                run(&mut s, "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT 1");
                let mut other = eng.connect(2, "postgres", "postgres", "w").unwrap();
                run(&mut other, "UPDATE t SET v=99 WHERE id=1");
            } else {
                run(&mut s, "ALTER TABLE t ADD COLUMN m int DEFAULT 7;\nBEGIN");
            }
            run(&mut s, "ALTER TABLE t SET UNLOGGED;\nROLLBACK");
            assert_eq!(rows(&mut s, probe), initial, "concurrent {concurrent}");
            if concurrent {
                assert_eq!(rows(&mut s, "SELECT v FROM t WHERE id=1"), ["[Int4(99)]"]);
            } else {
                assert_eq!(rows(&mut s, "SELECT m FROM t WHERE id=165"), ["[Int4(7)]"]);
            }
        }
    });
}

/// Rolling back an ALTER restores the page's prunable versions too.
/// The next UPDATE must fit where it would without the ALTER.
#[test]
fn rollback_alter_keeps_page_space() {
    with_max_versions(10, || {
        let next = |alter: &str| {
            let dir = tempfile::tempdir().unwrap();
            let eng = open(dir.path());
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            updated_heap(&mut s);
            run(&mut s, alter);
            run(&mut s, "UPDATE t SET v=99 WHERE id IN (1,2,3)");
            rows(&mut s, "SELECT id, ctid FROM t WHERE id IN (1,2,3) ORDER BY id")
        };
        let plain = next("");
        assert_eq!(plain, ["[Int4(1), Tid(0, 227)]", "[Int4(2), Tid(0, 228)]", "[Int4(3), Tid(0, 229)]"]);
        assert_eq!(next("BEGIN; ALTER TABLE t ALTER COLUMN v TYPE bigint; ROLLBACK"), plain);
        assert_eq!(next("BEGIN; SAVEPOINT p; ALTER TABLE t ADD COLUMN d float8 DEFAULT random(); ROLLBACK TO p; COMMIT"), plain);
    });
}

/// A scan after rollback to a savepoint sees the outer rewrite's heap.
/// Rolling that back too brings back the old, out-of-key-order heap.
#[test]
fn rollback_alter_modelled_savepoint() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    updated_heap(&mut s);
    let scan = "SELECT id, ctid FROM t";
    let before = rows(&mut s, scan);
    run(&mut s, "BEGIN;
        ALTER TABLE t ALTER COLUMN v TYPE bigint;
        SAVEPOINT p;
        ALTER TABLE t ALTER COLUMN v TYPE int;
        ROLLBACK TO p");
    let totals = "SELECT count(*), sum(v::bigint)::bigint FROM t";
    assert_eq!(rows(&mut s, totals), ["[Int8(200), Int8(20128)]"]);
    run(&mut s, "ROLLBACK");
    assert_eq!(rows(&mut s, totals), ["[Int8(200), Int8(20128)]"]);
    assert_eq!(rows(&mut s, scan), before);
}

/// Aborting the most recent TRUNCATE clears COPY FREEZE eligibility, even
/// when the parent truncated the table too. Releasing a truncation promotes
/// it, and aborting an unrelated savepoint leaves it alone.
#[test]
fn copy_freeze_after_nested_truncate() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    let copy = "COPY t FROM STDIN (FREEZE)";
    let nested = "BEGIN;
        TRUNCATE t;
        SAVEPOINT s;
        TRUNCATE t;
        ROLLBACK TO s;
        RELEASE s";
    run(&mut s, "CREATE TABLE t (i int)");
    run(&mut s, nested);
    let err = s.query_copy(copy, b"1\n").unwrap_err();
    assert_eq!(err.code, "55000");
    assert_eq!(err.message, "cannot perform COPY FREEZE because the table was not created or truncated in the current subtransaction");
    run(&mut s, "ROLLBACK;
        BEGIN;
        SAVEPOINT s;
        TRUNCATE t;
        RELEASE s;
        SAVEPOINT u;
        ROLLBACK TO u;
        RELEASE u");
    s.query_copy(copy, b"2\n").unwrap();
    run(&mut s, "COMMIT");
    assert_eq!(rows(&mut s, "SELECT i FROM t"), ["[Int4(2)]"]);

    // Replacing storage again at the original depth sets the marker anew.
    run(&mut s, nested);
    let file = "SELECT pg_relation_filenode('t')";
    let before = rows(&mut s, file);
    run(&mut s, "TRUNCATE t");
    assert_ne!(rows(&mut s, file), before);
    s.query_copy(copy, b"3\n").unwrap();
    run(&mut s, "COMMIT");
    assert_eq!(rows(&mut s, "SELECT i FROM t"), ["[Int4(3)]"]);
}

/// An error late in USING must leave the old heap in place. Beyond the
/// model some rows have their ctid only in the estimate.
#[test]
fn failed_alter_preserves_tuple_ids() {
    for (limit, lock) in [(10, false), (10, true), (1000, true)] {
        with_max_versions(limit, || {
            let dir = tempfile::tempdir().unwrap();
            let eng = open(dir.path());
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            run(&mut s, "CREATE TABLE t (id int, v int) WITH (autovacuum_enabled=off);
                INSERT INTO t SELECT i, i FROM generate_series(1, 100) i;
                CREATE UNIQUE INDEX t_i ON t (id)");
            if lock {
                run(&mut s, "SELECT * FROM t WHERE id = 12 FOR UPDATE");
            }
            let select = "SELECT ctid, xmin, xmax, v FROM t WHERE id = 12";
            let before = rows(&mut s, select);
            assert_eq!(rows(&mut s, "SELECT ctid FROM t WHERE id = 12"), ["[Tid(0, 12)]"]);
            let e = s.query("ALTER TABLE t ALTER COLUMN v TYPE bigint USING 1 / (v - 90)").unwrap_err();
            assert_eq!(e.code, "22012");
            assert_eq!(rows(&mut s, select), before, "limit {limit}");
        });
    }
}

/// A partial expression index skips rows between full entries. Check the row
/// each entry points to after a volatile default and a type conversion, and
/// that a failed conversion leaves the rebuilt indexes usable.
#[test]
fn rewrite_entries_and_constraints() {
    for limit in [500, 5000] {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        with_max_versions(limit, || {
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            run(&mut s, "CREATE SEQUENCE seq;
                CREATE TABLE rw (id int NOT NULL, a int CHECK (a > 0), b text);
                INSERT INTO rw SELECT i, i, CASE WHEN i % 2 = 0 THEN 'X' || i END FROM generate_series(1, 1200) i;
                CREATE INDEX rw_lower ON rw (lower(b)) WHERE b IS NOT NULL;
                CREATE UNIQUE INDEX rw_id ON rw (id DESC);
                CREATE UNIQUE INDEX rw_b ON rw (b);
                ALTER TABLE rw ADD COLUMN n bigint DEFAULT nextval('seq');
                BEGIN;
                SAVEPOINT p;
                ALTER TABLE rw ALTER COLUMN a TYPE bigint USING a + 1;
                COMMIT");
            assert_eq!(rows(&mut s, "SELECT count(*) FROM rw WHERE n = id AND a = id + 1"), ["[Int8(1200)]"]);
            let e = s.query("ALTER TABLE rw ALTER COLUMN a TYPE int USING -a").unwrap_err();
            assert_eq!(e.code, "23514");
            assert_eq!(e.message, r#"check constraint "rw_a_check" of relation "rw" is violated by some row"#);
            assert_eq!(e.detail, None);
            assert_eq!(e.objects.as_ref().unwrap().constraint.as_deref(), Some("rw_a_check"));
            assert_eq!(pg_engine::error_location::location(&e), ("tablecmds.c", "6502".into(), "ATRewriteTable"));
            let e = s.query("ALTER TABLE rw ALTER COLUMN id TYPE bigint USING id % 10, ALTER COLUMN a TYPE int").unwrap_err();
            assert_eq!(e.code, "23505");
            assert_eq!(e.detail.as_deref(), Some("Key (id)=(1) is duplicated."));
            assert_eq!(pg_engine::error_location::location(&e).2, "comparetup_index_btree_tiebreak");
            run(&mut s, "SET enable_seqscan = off;\nSET enable_bitmapscan = off");
            let q = "SELECT n, a FROM rw WHERE b IS NOT NULL AND lower(b) = 'x100'";
            assert!(rows(&mut s, &format!("EXPLAIN (COSTS OFF) {q}")).join("").contains("rw_lower"));
            assert_eq!(rows(&mut s, q), ["[Int8(100), Int8(101)]"]);
            assert_eq!(rows(&mut s, "SELECT n, a FROM rw WHERE id = 99"), ["[Int8(99), Int8(100)]"]);
        });
    }
}

/// A rewrite that leaves the indexed values alone must produce the same
/// rows through the old indexes as a rebuild under a savepoint. Include
/// gaps in the hidden row ids, and change a rewritten row before commit.
#[test]
fn alter_unindexed_column() {
    let rewritten = |savepoint| with_max_versions(500, || {
        let dir = tempfile::tempdir().unwrap();
        let eng = with_txn_spill_bytes(1 << 16, || open(dir.path()));
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE uq (id int NOT NULL, k int, v float8, payload text) WITH (autovacuum_enabled=off);
            INSERT INTO uq SELECT i, CASE WHEN i % 11 <> 0 THEN i % 7 END, i / 2.0,
                repeat('v', CASE WHEN i % 91 = 0 THEN 5000 ELSE i % 100 END) FROM generate_series(1, 1500) i;
            CREATE UNIQUE INDEX uq_id ON uq (id);
            CREATE INDEX uq_k ON uq (k DESC NULLS LAST);
            DELETE FROM uq WHERE id % 10 = 3;
            BEGIN;
            ALTER TABLE uq ADD COLUMN f float8 DEFAULT random();
            ROLLBACK");
        assert_eq!(s.query("SELECT f FROM uq").err().unwrap().code, "42703");
        let select = "SELECT id, ctid, v, d, length(payload) FROM uq WHERE id BETWEEN 10 AND 1400 ORDER BY id";
        let mut inside = Vec::new();
        run(&mut s, "SELECT setseed(0.25)");
        for sql in ["ALTER TABLE uq ALTER COLUMN v TYPE numeric", "ALTER TABLE uq ADD COLUMN d int DEFAULT (random() * 100)::int"] {
            run(&mut s, "BEGIN");
            if savepoint {
                run(&mut s, "SAVEPOINT p");
            }
            run(&mut s, sql);
            if sql.contains("ADD COLUMN") {
                let mut other = eng.connect(2, "postgres", "postgres", "t").unwrap();
                run(&mut other, "BEGIN");
                let busy = other.query("LOCK TABLE uq IN ROW EXCLUSIVE MODE NOWAIT");
                assert_eq!(busy.err().unwrap().code, "55P03");
                run(&mut other, "ROLLBACK");
                run(&mut s, "SET LOCAL enable_seqscan = off;
                    SET LOCAL enable_bitmapscan = off");
                inside = rows(&mut s, select);
                run(&mut s, "UPDATE uq SET k = 17, d = -1 WHERE id = 91;
                    DELETE FROM uq WHERE id = 182");
            }
            run(&mut s, "COMMIT");
        }
        assert_eq!(inside.len(), 1252);
        drop(s);
        eng.shutdown();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "SET enable_seqscan = off;
            SET enable_bitmapscan = off");
        let select_k = "SELECT id, ctid, d, length(payload) FROM uq WHERE k = 17";
        assert!(rows(&mut s, &format!("EXPLAIN (COSTS OFF) {select}")).join("").contains("uq_id"));
        assert!(rows(&mut s, &format!("EXPLAIN (COSTS OFF) {select_k}")).join("").contains("uq_k"));
        let by_id = rows(&mut s, select);
        let by_k = rows(&mut s, select_k);
        run(&mut s, "RESET enable_seqscan;
            SET enable_indexscan = off;
            SET enable_indexonlyscan = off");
        assert_eq!(by_id, rows(&mut s, select));
        assert_eq!(by_k, rows(&mut s, select_k));
        assert!(s.query("INSERT INTO uq (id) VALUES (91)").is_err());
        (inside, by_id, by_k)
    });
    assert_eq!(rewritten(false), rewritten(true));
}

const ALTER_TYPE: &str = "ALTER TABLE t ALTER COLUMN v TYPE bigint";
const ALTER_ADD: &str = "ALTER TABLE t ADD COLUMN d float8 DEFAULT random()";
const LOCKED_IDS: &str = "SELECT id FROM t WHERE xmax <> '0'::xid";
const UPDATE_LOCKED: &str = "UPDATE t SET v = 99 WHERE xmax <> '0'::xid RETURNING id";

/// Lock while the heap is modelled, then grow it beyond the model.
fn locked_table(eng: &Engine) -> Session {
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, "CREATE TABLE t (id int, v int) WITH (autovacuum_enabled=off);
        INSERT INTO t VALUES (1, 1);
        SELECT * FROM t FOR UPDATE;
        INSERT INTO t SELECT i, i FROM generate_series(2, 100) i;
        CREATE UNIQUE INDEX t_i ON t (id)");
    assert_eq!(rows(&mut s, LOCKED_IDS), ["[Int4(1)]"]);
    s
}

/// The old heap's lock must not match rows in the new heap.
#[test]
fn alter_rewrite_clears_old_xmax() {
    let rewritten = |alter, pending| with_max_versions(10, || {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let mut s = locked_table(&eng);
        if pending {
            run(&mut s, "BEGIN");
            run(&mut s, alter);
            run(&mut s, "ROLLBACK");
            assert_eq!(rows(&mut s, LOCKED_IDS), ["[Int4(1)]"], "after rollback of {alter}");
            run(&mut s, "BEGIN;
                SELECT * FROM t WHERE id = 1 FOR UPDATE");
        } else {
            run(&mut s, "BEGIN");
        }
        run(&mut s, alter);
        run(&mut s, "COMMIT");
        let stale = rows(&mut s, LOCKED_IDS);
        // A pending lock is written at commit. Check the persisted state too.
        if pending {
            drop(s);
            eng.shutdown();
            let reopened = open(dir.path());
            s = reopened.connect(1, "postgres", "postgres", "t").unwrap();
        }
        let updated = rows(&mut s, UPDATE_LOCKED);
        (stale, updated)
    });
    for pending in [false, true] {
        let change = rewritten(ALTER_TYPE, pending);
        let add = rewritten(ALTER_ADD, pending);
        assert_eq!([change, add], [(vec![], vec![]), (vec![], vec![])]);
    }
}

/// A savepoint rollback keeps the first rewrite, which has no old locks.
#[test]
fn alter_lock_savepoint() {
    with_max_versions(10, || {
        for (first, second) in [(ALTER_TYPE, ALTER_ADD), (ALTER_ADD, ALTER_TYPE), (ALTER_TYPE, "TRUNCATE t")] {
            let dir = tempfile::tempdir().unwrap();
            let eng = open(dir.path());
            let mut s = locked_table(&eng);
            run(&mut s, "BEGIN");
            run(&mut s, first);
            run(&mut s, "SAVEPOINT p");
            run(&mut s, second);
            run(&mut s, "ROLLBACK TO p");
            assert!(rows(&mut s, UPDATE_LOCKED).is_empty(), "{first}, {second}");
            run(&mut s, "COMMIT");
            assert!(rows(&mut s, LOCKED_IDS).is_empty());
        }
    });
}

/// An error in a later subcommand or trigger leaves the old heap with its lock.
#[test]
fn alter_lock_failed_command() {
    with_max_versions(10, || {
        for trigger in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let eng = open(dir.path());
            let mut s = locked_table(&eng);
            let (sql, code) = if trigger {
                run(&mut s, "CREATE FUNCTION stop_rewrite() RETURNS event_trigger LANGUAGE plpgsql
                    AS $$ BEGIN RAISE EXCEPTION 'stop rewrite'; END $$;
                    CREATE EVENT TRIGGER stop_rewrite ON table_rewrite EXECUTE FUNCTION stop_rewrite()");
                (ALTER_TYPE, "P0001")
            } else {
                ("ALTER TABLE t ALTER COLUMN v TYPE bigint, DROP COLUMN nonexistent", "42703")
            };
            run(&mut s, "BEGIN");
            assert_eq!(s.query(sql).unwrap_err().code, code);
            run(&mut s, "ROLLBACK");
            assert_eq!(rows(&mut s, UPDATE_LOCKED), ["[Int4(1)]"]);
        }
    });
}

/// A lock written against the discarded heap cannot supersede the
/// original version's committed lock record on disk.
#[test]
fn alter_lock_rollback_reopen() {
    with_max_versions(10, || {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let mut s = locked_table(&eng);
        let q = "SELECT xmax FROM t WHERE id = 1";
        let before = rows(&mut s, q);
        run(&mut s, "BEGIN");
        run(&mut s, ALTER_TYPE);
        run(&mut s, "SELECT * FROM t WHERE id = 1 FOR UPDATE;
            ROLLBACK");
        drop(s);
        eng.shutdown();
        let reopened = open(dir.path());
        let mut s = reopened.connect(1, "postgres", "postgres", "t").unwrap();
        assert_eq!(rows(&mut s, q), before);
    });
}

/// A rewrite followed by TRUNCATE must recover the empty heap and index.
/// Nine tables before t and six after placed the former two markers
/// on opposite sides of a restart in the commit's SST.
#[test]
fn alter_recovery_after_truncate() {
    const CHILD: &str = "ALTER_TRUNCATE_CRASH_DIR";
    if let Some(dir) = std::env::var_os(CHILD) {
        with_max_versions(10, || {
            let eng = Engine::open(EngineOptions { sync: true, ..options(std::path::Path::new(&dir)) }).unwrap();
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            for i in 0..15 {
                if i == 9 {
                    run(&mut s, "CREATE TABLE t (id int, v int) WITH (autovacuum_enabled=off);
                        INSERT INTO t SELECT g, g FROM generate_series(1, 100) g;
                        CREATE UNIQUE INDEX t_id ON t (id)");
                }
                run(&mut s, &format!("CREATE TABLE pad{i} (id int)"));
            }
            // Keep the old versions and markers from being collected.
            let _pin = s.state.db.store.pin_visible();
            // Reversing the order across transactions must not replace a
            // still-needed table deletion with a narrower heap deletion.
            run(&mut s, "CREATE TABLE prev (id int, v int);
                CREATE UNIQUE INDEX prev_id ON prev (id);
                INSERT INTO prev VALUES (101, 101);
                TRUNCATE prev;
                INSERT INTO prev SELECT g, g FROM generate_series(1, 100) g;
                ALTER TABLE prev ALTER COLUMN v TYPE bigint");
            let pads = (0..15).map(|i| format!("pad{i}")).collect::<Vec<_>>().join(", ");
            run(&mut s, &format!("BEGIN;
                ALTER TABLE t ALTER COLUMN v TYPE bigint;
                TRUNCATE t, {pads};
                COMMIT"));
            assert_eq!(rows(&mut s, "SELECT count(*) FROM t"), ["[Int8(0)]"]);
            std::process::exit(0); // Reopen without a clean shutdown.
        });
    }
    let dir = tempfile::tempdir().unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "alter_recovery_after_truncate", "--nocapture", "--test-threads=1"])
        .env(CHILD, dir.path()).status().unwrap();
    assert!(status.success());
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    assert_eq!(rows(&mut s, "SELECT count(*) FROM t"), ["[Int8(0)]"]);
    run(&mut s, "INSERT INTO prev VALUES (101, 101)");
    run(&mut s, "INSERT INTO t VALUES (1, 2)");
}

/// Logical decoding includes rewrites even when ALTER is the first write.
#[test]
fn alter_rewrite_decoding() {
    with_max_versions(10, || {
        let dir = tempfile::tempdir().unwrap();
        let eng = Engine::open(EngineOptions { settings: vec![("wal_level".into(), "logical".into())], ..options(dir.path()) }).unwrap();
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE t (id int, v int);
            INSERT INTO t SELECT i, i FROM generate_series(1, 100) i;
            CREATE UNIQUE INDEX t_id ON t (id);
            SELECT 'init' FROM pg_create_logical_replication_slot('td', 'test_decoding');
            BEGIN;
            ALTER TABLE t ALTER COLUMN v TYPE bigint;
            COMMIT");
        let changes = rows(&mut s, "SELECT data FROM pg_logical_slot_get_changes('td', NULL, NULL, 'include-rewrites', '1', 'include-xids', '0', 'skip-empty-xacts', '1')");
        assert_eq!(changes.iter().filter(|r| r.contains("INSERT:")).count(), 100, "{changes:?}");
    });
}

/// After waiting for a writer, ddl_command_end must see the writer's
/// row through both an index lookup and a sequential scan.
#[test]
fn alter_rewrite_after_lock_wait() {
    with_max_versions(10, || {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE t (id int, v int) WITH (autovacuum_enabled=off);
            INSERT INTO t SELECT i, i FROM generate_series(1, 100) i;
            CREATE UNIQUE INDEX t_id ON t (id);
            CREATE TABLE seen (by_index bigint, by_heap bigint);
            CREATE FUNCTION observe() RETURNS event_trigger LANGUAGE plpgsql AS $$ BEGIN
                INSERT INTO seen SELECT (SELECT count(*) FROM t WHERE id = 101), (SELECT count(*) FROM t WHERE id + 0 = 101); END $$;
            CREATE EVENT TRIGGER observe ON ddl_command_end WHEN TAG IN ('ALTER TABLE') EXECUTE FUNCTION observe();
            BEGIN;
            INSERT INTO t VALUES (101, 101)");
        let other = eng.clone();
        let alter = std::thread::spawn(move || with_max_versions(10, || {
            let mut ddl = other.connect(2, "postgres", "postgres", "t").unwrap();
            run(&mut ddl, "SET enable_seqscan = off;
                SET enable_bitmapscan = off;
                SET enable_indexonlyscan = off;
                ALTER TABLE t ALTER COLUMN v TYPE bigint");
        }));
        let wait = "SELECT count(*) FROM pg_locks WHERE NOT granted AND pid = 2";
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while rows(&mut s, wait) != ["[Int8(1)]"] {
            assert!(std::time::Instant::now() < deadline && !alter.is_finished(), "ALTER never waited");
            std::thread::sleep(Duration::from_millis(10));
        }
        run(&mut s, "COMMIT");
        alter.join().unwrap();
        assert_eq!(rows(&mut s, "SELECT count(*) FROM t WHERE id = 101"), ["[Int8(1)]"]);
        assert_eq!(rows(&mut s, "SELECT * FROM seen"), ["[Int8(1), Int8(1)]"]);
    });
}

/// After ALTER, the same btree built with an always-true predicate under
/// a savepoint goes through the general write and measure paths. Compare
/// its pages, TIDs, duplicate keys and included NULLs after a restart.
#[test]
fn rewrite_index_pages_and_entries() {
    let rewritten = |general| with_max_versions(500, || {
        let dir = tempfile::tempdir().unwrap();
        let eng = with_txn_spill_bytes(1 << 16, || open(dir.path()));
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE rw (id int NOT NULL, k text, b text, payload text) WITH (fillfactor=60, autovacuum_enabled=off);
            INSERT INTO rw SELECT i, CASE WHEN i % 11 <> 0 THEN repeat('x', 32) || (i % 7)::text END,
                CASE WHEN i % 3 <> 0 THEN repeat('b', i % 180) END,
                repeat('v', CASE WHEN i % 91 = 0 THEN 5000 ELSE i % 100 END) FROM generate_series(1, 1500) i;
            CREATE UNIQUE INDEX rw_id ON rw (id DESC)");
        let predicate = if general { "WHERE id > 0" } else { "" };
        run(&mut s, &format!("CREATE INDEX rw_k ON rw (k DESC NULLS LAST) INCLUDE (b) {predicate}"));
        run(&mut s, "BEGIN");
        if general {
            run(&mut s, "SAVEPOINT p");
        }
        run(&mut s, "ALTER TABLE rw ALTER COLUMN id TYPE bigint USING 1501 - id;
            COMMIT");
        let stats = rows(&mut s, "SELECT relname, relpages, reltuples FROM pg_class WHERE relname IN ('rw', 'rw_k', 'rw_id') ORDER BY 1");
        drop(s);
        eng.shutdown();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "SET enable_seqscan = off;
            SET enable_bitmapscan = off");
        let q = "SELECT id, ctid, length(b), length(payload) FROM rw WHERE id > 0 AND k = 'xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx2'";
        assert!(rows(&mut s, &format!("EXPLAIN (COSTS OFF) {q}")).join("").contains("rw_k"));
        let mut by_index = rows(&mut s, q);
        by_index.sort();
        run(&mut s, "RESET enable_seqscan;
            SET enable_indexscan = off;
            SET enable_indexonlyscan = off");
        let mut by_heap = rows(&mut s, q);
        by_heap.sort();
        assert_eq!(by_index, by_heap);
        assert!(by_index.len() > 100);
        (stats, by_index)
    });
    assert_eq!(rewritten(false), rewritten(true));
}

/// VACUUM FULL packs a heap in key order during its measurement scan.
/// A partial index matching every row forces the separate rewrite.
#[test]
fn vacuum_full_repack() {
    let rewrite = |partial| with_max_versions(100, || {
        let dir = tempfile::tempdir().unwrap();
        let eng = with_txn_spill_bytes(16 << 10, || open(dir.path()));
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE vf (id int NOT NULL, a int, v text) WITH (fillfactor=60, autovacuum_enabled=off);
            CREATE UNIQUE INDEX vf_id ON vf (id)");
        let predicate = if partial { " WHERE id > 0" } else { "" };
        run(&mut s, &format!("CREATE INDEX vf_a ON vf (a){predicate}"));
        let data: String = (1..=3000).map(|i| {
            let v = "x".repeat(if i % 53 == 0 { 9000 } else { i % 100 });
            format!("{i}\t{}\t{v}\n", i % 19)
        }).collect();
        s.query_copy("COPY vf FROM STDIN", data.as_bytes()).unwrap();
        run(&mut s, "DELETE FROM vf WHERE id % 7 = 3");
        let values = "SELECT id, xmin, md5(v) FROM vf ORDER BY id";
        let before = rows(&mut s, values);
        let linked = pg_engine::storage::LINKED_RUNS.load(Ordering::Relaxed);
        run(&mut s, "VACUUM FULL vf");
        if !partial {
            assert!(pg_engine::storage::LINKED_RUNS.load(Ordering::Relaxed) > linked);
        }
        let locations = "SELECT id, ctid, a FROM vf WHERE id > 0 ORDER BY id";
        let packed = rows(&mut s, locations);
        let stats = rows(&mut s, "SELECT relname, relpages, reltuples, relallvisible FROM pg_class WHERE relname IN ('vf','vf_id','vf_a') ORDER BY 1");
        drop(s);
        eng.shutdown();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        assert_eq!(rows(&mut s, values), before);
        run(&mut s, "SET enable_seqscan = off;\nSET enable_bitmapscan = off");
        assert_eq!(rows(&mut s, locations), packed);
        (packed, stats)
    });
    assert_eq!(rewrite(false), rewrite(true));
}

/// CLUSTER of a table past the model, some of its values out of line: its rows stored once,
/// with the places the rewritten heap gives them (`sizing::clustered_estimate`); debug builds lay
/// the heap out again after it and check that no row moves (`measure_rewritten_laid`). The rows
/// come back in the index's order and through either index alike.
#[test]
fn cluster_past_the_model() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    with_max_versions(500, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE cl (id int NOT NULL, a int, b text);\nCREATE UNIQUE INDEX cl_id ON cl (id);\nCREATE INDEX cl_a ON cl (a)");
        let data: String = (1..=3000).map(|i| format!("{i}\t{}\t{}\n", (i * 7919) % 97, "y".repeat(if i % 50 == 0 { 4000 } else { i % 40 }))).collect();
        s.query_copy("COPY cl FROM STDIN", data.as_bytes()).unwrap();
        run(&mut s, "DELETE FROM cl WHERE id % 10 = 3");
        run(&mut s, "BEGIN;\nSET LOCAL min_parallel_table_scan_size = 0;\nSET LOCAL max_parallel_maintenance_workers = 1;\nCREATE TEMP TABLE before_cl AS SELECT seq_scan, seq_tup_read FROM pg_stat_xact_user_tables WHERE relname = 'cl'");
        let builds = pg_engine::exec::parscan::index_builds();
        let spills = pg_engine::exec::parscan::index_build_spills();
        pg_engine::exec::parscan::with_build_spill_bytes(4096, || run(&mut s, "CLUSTER cl USING cl_a"));
        assert_eq!(pg_engine::exec::parscan::index_builds() - builds, 2);
        assert!(pg_engine::exec::parscan::index_build_spills() > spills);
        assert_eq!(
            rows(&mut s, "SELECT t.seq_scan - b.seq_scan, t.seq_tup_read - b.seq_tup_read FROM pg_stat_xact_user_tables t, before_cl b WHERE relname = 'cl'"),
            ["[Int8(2), Int8(5400)]"]
        );
        run(&mut s, "COMMIT");
        let expected = rows(&mut s, "SELECT id FROM cl ORDER BY a, id");
        assert_eq!(rows(&mut s, "SELECT id FROM cl ORDER BY ctid"), expected, "equal keys in row id order");
        assert_eq!(rows(&mut s, "SELECT count(*), sum(length(b)) FROM cl"), rows(&mut s, "SELECT 2700::int8, sum(length(b)) FROM cl WHERE id > 0"));
        // (Through each index: nothing is all-visible after CLUSTER, so as index scans.)
        let kept = || (1..=3000i64).filter(|i| i % 10 != 3);
        let at7 = kept().filter(|i| (i * 7919) % 97 == 7).count();
        let past100: i64 = kept().filter(|i| *i > 100).sum();
        run(&mut s, "SET enable_seqscan = off;\nSET enable_bitmapscan = off");
        assert_eq!(rows(&mut s, "SELECT count(*) FROM cl WHERE a = 7"), [format!("[Int8({at7})]")]);
        assert_eq!(rows(&mut s, "SELECT sum(id) FROM cl WHERE id > 100"), [format!("[Int8({past100})]")]);
    });
}

/// More than one batch of inline tuples. Compare a spilled index-order
/// rewrite with a forced sort, including after undo and reopen. A wider
/// last row makes the copy switch to decoded rows after a compact prefix.
#[test]
fn cluster_inline_batches() {
    let copy = |scan, wide| with_max_versions(100, || {
        let dir = tempfile::tempdir().unwrap();
        let eng = with_txn_spill_bytes(16 << 10, || open(dir.path()));
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE cl (id int, k int, v text) WITH (fillfactor=65, autovacuum_enabled=off);
            CREATE UNIQUE INDEX cl_id ON cl (id);
            CREATE INDEX cl_k ON cl (k DESC NULLS LAST, id)");
        let data: String = (1..=4500).map(|i| {
            let k = if i % 23 == 0 { "\\N".into() } else { (i % 31).to_string() };
            format!("{i}\t{k}\tvalue {i}\n")
        }).collect();
        s.query_copy("COPY cl FROM STDIN", data.as_bytes()).unwrap();
        if wide {
            run(&mut s, "INSERT INTO cl VALUES (4501, 13, repeat('w', 200))");
        }
        run(&mut s, "DELETE FROM cl WHERE id % 17 = 0;
            SET min_parallel_table_scan_size = 0;
            SET max_parallel_maintenance_workers = 1");
        let all = "SELECT id, k, v, xmin FROM cl WHERE id > 0 ORDER BY id";
        let before = rows(&mut s, all);
        run(&mut s, &format!("SET enable_indexscan = {scan};\nBEGIN;\nSAVEPOINT p;\nCLUSTER cl USING cl_k;\nROLLBACK TO p;\nCOMMIT"));
        assert_eq!(rows(&mut s, all), before);
        drop(s);
        eng.shutdown();
        let eng = with_txn_spill_bytes(16 << 10, || open(dir.path()));
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, &format!("SET enable_indexscan = {scan};
            SET min_parallel_table_scan_size = 0;
            SET max_parallel_maintenance_workers = 1"));
        let builds = pg_engine::exec::parscan::index_builds();
        run(&mut s, "CLUSTER cl USING cl_k");
        assert_eq!(pg_engine::exec::parscan::index_builds() - builds, 2);
        let places = rows(&mut s, "SELECT id, ctid FROM cl ORDER BY ctid");
        let stats = rows(&mut s, "SELECT relname, relpages, reltuples FROM pg_class WHERE relname IN ('cl','cl_id','cl_k') ORDER BY 1");
        drop(s);
        eng.shutdown();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "SET enable_seqscan = off;\nSET enable_bitmapscan = off");
        assert_eq!(rows(&mut s, all), before);
        assert_eq!(rows(&mut s, "SELECT id, ctid FROM cl ORDER BY k DESC NULLS LAST, id"), places);
        (places, stats)
    });
    for wide in [false, true] {
        assert_eq!(copy("on", wide), copy("off", wide));
    }
}

/// Keys whose first 16 bytes tie, with NULLs and mixed directions. The index-order
/// copy past the model must give each row the same TID as the modelled heap sort.
#[test]
fn cluster_long_keys_and_fillfactor() {
    let copy = |limit, scan| with_max_versions(limit, || {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE cl (id int, k text, a int) WITH (fillfactor=65)");
        run(&mut s, "INSERT INTO cl SELECT i, CASE WHEN i % 13 <> 0 THEN repeat('x', 32) || (i % 7)::text END, i % 11 FROM generate_series(1, 1200) i");
        run(&mut s, "CREATE INDEX cl_k ON cl (k DESC NULLS LAST, a, id DESC)");
        run(&mut s, &format!("SET enable_indexscan = {scan};\nCLUSTER cl USING cl_k"));
        rows(&mut s, "SELECT id, ctid FROM cl ORDER BY ctid")
    });
    let expected = copy(5000, "off");
    let actual = copy(500, "on");
    assert_eq!(actual.len(), 1200);
    for (a, e) in actual.iter().zip(&expected) {
        assert_eq!(a, e);
    }
}

/// A COPY whose rows past its first few wait for its end (or, its rows held, their index
/// entries) and take the table past the model gives the btree estimates their entries knowing
/// which keys the index holds already (`sizing::est_entries_of`). 20,000 rows over 2,000 keys repeating every 2,000 rows (each key's 10 heap
/// TIDs in posting lists): PostgreSQL 18.6's `ix_a` is 303,104 bytes (37 pages), as the model
/// has it. The estimate took each key's first repeats for new keys (3.7x PostgreSQL's size
/// at 1M rows).
#[test]
fn copy_past_the_model_repeated_keys() {
    let pages = |limit: usize| {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        with_max_versions(limit, || {
            pg_engine::exec::sizing::with_defer_after(100, || {
                let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
                run(&mut s, "CREATE TABLE ix (id int PRIMARY KEY, a int NOT NULL, b text) WITH (autovacuum_enabled = off);\nCREATE INDEX ix_a ON ix (a)");
                let data: String = (1..=20000).map(|i| format!("{i}\t{}\tv{i}\n", (i * 7919) % 2000)).collect();
                s.query_copy("COPY ix FROM STDIN", data.as_bytes()).unwrap();
                rows(&mut s, "SELECT pg_relation_size('ix_a') / 8192")[0].clone()
            })
        })
    };
    assert_eq!(pages(100_000), "[Int8(37)]");
    let est = pages(5000);
    let n: i64 = est.trim_start_matches("[Int8(").trim_end_matches(")]").parse().unwrap();
    assert!((35..=39).contains(&n), "estimated pages {est}");
}

/// COPY through the transaction's sink (`Txn::open_sink`): rows and entries written as
/// sorted runs and linked at commit, into a table with an index; a cursor declared before
/// doesn't see them, statements after do; a failed COPY leaves nothing; writes over the
/// linked keys later in the transaction; a restart.
#[test]
fn copy_through_the_sink() {
    let dir = tempfile::tempdir().unwrap();
    // (A buffer that holds the load's first batch until its TIDs are stamped, as the usual
    // 64 MB one does: stamped after a spill, those rows are rewritten, and the spilled run
    // with them, whose entries span the index's range, keeps the sink's runs from linking.)
    let eng = with_txn_spill_bytes(1 << 20, || open(dir.path()));
    let queries = ["SELECT count(*), sum(a) FROM cs", "SELECT a, count(*) FROM cs WHERE a < 9 GROUP BY a ORDER BY a"];
    let data = |from: i32, to: i32| -> String { (from..=to).map(|i| format!("{i}\t{}\tt{i}\n", i % 37)).collect() };
    let before = with_max_versions(500, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE cs (id int NOT NULL, a int, t text);\nCREATE INDEX cs_a ON cs (a)");
        let linked = pg_engine::storage::LINKED_RUNS.load(Ordering::Relaxed);
        let sunk = pg_engine::txn::SINK_RUNS.load(Ordering::Relaxed);
        s.query_copy("COPY cs FROM STDIN", data(1, 20000).as_bytes()).unwrap();
        assert!(pg_engine::txn::SINK_RUNS.load(Ordering::Relaxed) > sunk, "runs from the sink");
        assert!(pg_engine::storage::LINKED_RUNS.load(Ordering::Relaxed) > linked, "runs linked");
        same_both_ways(&mut s, &queries);
        run(&mut s, "BEGIN;\nDECLARE c CURSOR FOR SELECT count(*) FROM cs");
        s.query_copy("COPY cs FROM STDIN", data(20001, 30000).as_bytes()).unwrap();
        assert_eq!(rows(&mut s, "FETCH c"), ["[Int8(20000)]"]);
        assert_eq!(rows(&mut s, "SELECT count(*) FROM cs WHERE id > 20000"), ["[Int8(10000)]"]);
        run(&mut s, "UPDATE cs SET a = a + 100 WHERE id % 1000 = 7;\nDELETE FROM cs WHERE id % 1000 = 8;\nCOMMIT");
        same_both_ways(&mut s, &queries);
        // (VACUUM's measure finds the TOAST table's oldest xmin too: no value is out of line,
        // so its relfrozenxid passes the table's, held back by the rows' xmins.)
        run(&mut s, "VACUUM cs");
        let q = "SELECT c.relfrozenxid::text::bigint < t.relfrozenxid::text::bigint FROM pg_class c JOIN pg_class t ON t.oid = c.reltoastrelid WHERE c.relname = 'cs'";
        assert_eq!(rows(&mut s, q), ["[Bool(true)]"]);
        let bad = format!("{}x\t1\tbad\n", data(30001, 39000));
        assert!(s.query_copy("COPY cs FROM STDIN", bad.as_bytes()).is_err());
        assert_eq!(rows(&mut s, "SELECT count(*), max(id) FROM cs"), ["[Int8(29970), Int4(30000)]"]);
        let r = (rows(&mut s, queries[0]), rows(&mut s, queries[1]));
        eng.shutdown();
        r
    });
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    assert_eq!((rows(&mut s, queries[0]), rows(&mut s, queries[1])), before);
}

/// A sink of a few kilobytes (`txn::sink`): a COPY of 3,000 rows flushes it about a hundred
/// times; the rows' and the primary key's entries go to runs as they came, the secondary
/// index's (in no order) wait in chunks, more than 32 of them merged into one on the way, and
/// go into runs as the sink closes. Index-only scans read what the rows give; a COPY failing
/// on its last line leaves nothing.
#[test]
fn copy_sink_chunks() {
    let dir = tempfile::tempdir().unwrap();
    let eng = with_txn_spill_bytes(4096, || open(dir.path()));
    // (Past the model, as `copy_through_the_sink`: its index-only scans read the entries.)
    with_max_versions(500, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE ck (id int PRIMARY KEY, a int NOT NULL, t text);\nCREATE INDEX ck_a ON ck (a);\nCREATE TABLE ck2 (LIKE ck INCLUDING INDEXES)");
        let data: String = (1..=3000).map(|i| format!("{i}\t{}\tt{i}\n", (i * 7919) % 1000)).collect();
        let sunk = pg_engine::txn::SINK_RUNS.load(Ordering::Relaxed);
        s.query_copy("COPY ck FROM STDIN", data.as_bytes()).unwrap();
        let runs = pg_engine::txn::SINK_RUNS.load(Ordering::Relaxed) - sunk;
        assert!(runs > 100, "{runs} runs from the sink");
        same_both_ways(&mut s, &["SELECT count(*), sum(a) FROM ck WHERE a >= 0", "SELECT a, count(*) FROM ck WHERE a < 5 GROUP BY a ORDER BY a", "SELECT count(*), sum(id) FROM ck WHERE id > 1500"]);
        assert_eq!(rows(&mut s, "SELECT count(*), sum(a), sum(id) FROM ck"), ["[Int8(3000), Int8(1498500), Int8(4501500)]"]);
        let bad = format!("{data}3001\tx\tbad\n");
        assert!(s.query_copy("COPY ck2 FROM STDIN", bad.as_bytes()).is_err());
        assert_eq!(rows(&mut s, "SELECT count(*) FROM ck2"), ["[Int8(0)]"]);
    });
}

/// Parallel btree builds (`session::ddl::parbuild`) give what the serial build gives: the
/// same entries (index-only scans against the rows), pg_class numbers, and unique errors;
/// also when each participant spills its sorted runs to files every 1,024 rows.
#[test]
fn parallel_index_builds() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    with_max_versions(500, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE pb (id int NOT NULL, a int, t text);
             INSERT INTO pb SELECT g, CASE WHEN g % 97 = 0 THEN NULL ELSE g % 211 END, 'v' || (g % 50) FROM generate_series(1, 6000) g;
             VACUUM pb;
             SET min_parallel_table_scan_size = 0");
        let mut stats = Vec::new();
        for (workers, spill) in [(0, None), (2, None), (2, Some(4096))] {
            let spills = pg_engine::exec::parscan::index_build_spills();
            let mut round = || {
                run(&mut s, &format!("SET max_parallel_maintenance_workers = {workers}"));
                let before = pg_engine::exec::parscan::index_builds();
                run(&mut s, "CREATE INDEX pb_a ON pb (a) INCLUDE (t);\nCREATE UNIQUE INDEX pb_id ON pb (id);\nCREATE INDEX pb_t ON pb (t, a);\nVACUUM pb");
                assert_eq!(pg_engine::exec::parscan::index_builds() - before, if workers > 0 { 3 } else { 0 });
                // (Each query through the indexes and through the rows: the same answers.)
                for q in ["SELECT a, count(*) FROM pb WHERE a < 20 GROUP BY a ORDER BY a", "SELECT count(*) FROM pb WHERE id > 100", "SELECT t, a FROM pb WHERE t < 'v2' ORDER BY t, a LIMIT 30"] {
                    run(&mut s, "SET enable_seqscan = off;\nSET enable_bitmapscan = off");
                    let plan = rows(&mut s, &format!("EXPLAIN (COSTS OFF) {q}")).join("\n");
                    assert!(plan.contains("Index"), "{q}: {plan}");
                    let by_index = rows(&mut s, q);
                    run(&mut s, "RESET enable_seqscan;\nSET enable_indexscan = off;\nSET enable_indexonlyscan = off");
                    assert_eq!(by_index, rows(&mut s, q), "{q}");
                    run(&mut s, "RESET enable_bitmapscan;\nRESET enable_indexscan;\nRESET enable_indexonlyscan");
                }
                stats.push(rows(&mut s, "SELECT relname, relpages, reltuples FROM pg_class WHERE relname LIKE 'pb\\_%' ORDER BY relname"));
                let mut errs = Vec::new();
                for sql in ["CREATE UNIQUE INDEX pb_bad ON pb (a)", "CREATE UNIQUE INDEX pb_bad ON pb (t)", "CREATE UNIQUE INDEX pb_bad ON pb (a) NULLS NOT DISTINCT"] {
                    let e = s.query(sql).unwrap_err();
                    errs.push((e.code, e.message.clone(), e.detail.clone()));
                }
                run(&mut s, "UPDATE pb SET a = -id WHERE a IS NULL OR id > 211;\nCREATE UNIQUE INDEX pb_ok ON pb (a) NULLS NOT DISTINCT");
                stats.push(errs.iter().map(|e| format!("{e:?}")).collect());
                run(&mut s, "DROP INDEX pb_a, pb_id, pb_t, pb_ok;\nUPDATE pb SET a = CASE WHEN id % 97 = 0 THEN NULL ELSE id % 211 END;\nVACUUM pb");
            };
            match spill {
                Some(n) => pg_engine::exec::parscan::with_build_spill_bytes(n, round),
                None => round(),
            }
            let spilled = pg_engine::exec::parscan::index_build_spills() - spills;
            assert_eq!(spilled > 10, spill.is_some(), "{spilled} runs spilled");
        }
        assert_eq!(stats[0], stats[2]);
        assert_eq!(stats[1], stats[3]);
        assert_eq!(stats[0], stats[4]);
        assert_eq!(stats[1], stats[5]);
    });
}

/// A key longer than 64 KB (a text that compresses below a btree's limit) goes into a parallel
/// build's index as the others do, from memory and from a spilled run, and so does an entry of a
/// row kept by such a key.
#[test]
fn parallel_builds_take_long_keys() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    with_max_versions(500, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE lk (id int NOT NULL, t text, u text);
             INSERT INTO lk SELECT g, md5(g::text) || CASE WHEN g % 700 < 3 THEN repeat('long ', 13100 + g % 700 * 20) ELSE '' END, CASE WHEN g <= 150 THEN repeat('k', 65500 + g % 60) || g / 60 ELSE 'm' || g END FROM generate_series(1, 3000) g;
             VACUUM lk;
             CREATE TABLE lp (t text PRIMARY KEY, n int, u text) WITH (roll_pk_clustered);
             INSERT INTO lp SELECT md5(g::text) || CASE WHEN g % 300 = 0 THEN repeat('long ', 5000 + g * 3) ELSE '' END, g, 'u' || g FROM generate_series(1, 3000) g;
             VACUUM lp;
             SET min_parallel_table_scan_size = 0");
        let long = rows(&mut s, "SELECT count(*), sum(length(t)) FROM lp");
        for spill in [None, Some(4096)] {
            let mut round = || {
                let before = pg_engine::exec::parscan::index_builds();
                run(&mut s, "CREATE INDEX lk_t ON lk (t);\nCREATE UNIQUE INDEX lk_u ON lk (u, id);\nSET enable_seqscan = off");
                assert_eq!(pg_engine::exec::parscan::index_builds() - before, 2);
                assert_eq!(rows(&mut s, "SELECT count(*), sum(id) FROM lk WHERE t > ''"), ["[Int8(3000), Int8(4501500)]"]);
                assert_eq!(rows(&mut s, "SELECT id, length(t) FROM lk WHERE t = md5('1401') || repeat('long ', 13120)"), ["[Int4(1401), Int4(65632)]"]);
                assert_eq!(rows(&mut s, "SELECT count(*), sum(id) FROM lk WHERE u > ''"), ["[Int8(3000), Int8(4501500)]"]);
                run(&mut s, "DROP INDEX lk_t, lk_u;\nCREATE INDEX lp_n ON lp (n);\nCREATE UNIQUE INDEX lp_u ON lp (u);\nCREATE INDEX lp_d ON lp ((n % 50))");
                assert_eq!(rows(&mut s, "SELECT count(*), sum(length(t)) FROM lp WHERE n > 0"), long);
                assert_eq!(rows(&mut s, "SELECT n FROM lp WHERE u = 'u700'"), ["[Int4(700)]"]);
                assert_eq!(rows(&mut s, "SELECT count(*), sum(length(t)) FROM lp WHERE n % 50 = 0"), ["[Int8(60), Int8(499420)]"]);
                run(&mut s, "RESET enable_seqscan;\nDROP INDEX lp_n, lp_u, lp_d");
                let e = s.query("CREATE UNIQUE INDEX lk_bad ON lk ((left(u, 65535)))").unwrap_err();
                assert!(e.message.contains("could not create unique index"), "{e:?}");
            };
            match spill {
                Some(n) => pg_engine::exec::parscan::with_build_spill_bytes(n, round),
                None => round(),
            }
        }
    });
}

/// A parallel build's integer and date keys are made from the stored rows (`parbuild::Plan::
/// int_entry`), and its write pass compares key values in the entries' sort words: the serial
/// build's entries, pg_class numbers and unique errors for int2, int8, date and two-column
/// keys with negative values and NULLs, a column added after the first rows (its missing
/// value: a row the general way), key columns out of the table's order, and duplicates of
/// each kind; also when the participants spill their runs.
#[test]
fn integer_key_builds_read_stored_rows() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    with_max_versions(500, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE ik (id int NOT NULL, s smallint, b bigint, d date, n int, t text);
             INSERT INTO ik SELECT g, (g % 300 - 150)::smallint, (g::bigint - 3000) * 5000000000, date '2000-01-01' + (g % 700), CASE WHEN g % 89 = 0 THEN NULL ELSE 6000 - g END, 'v' || g FROM generate_series(1, 6000) g;
             ALTER TABLE ik ADD COLUMN late int DEFAULT 7;
             INSERT INTO ik SELECT g, 1, g, date '2024-02-29', -g, 'w', g FROM generate_series(6001, 6400) g;
             VACUUM ik;
             SET min_parallel_table_scan_size = 0");
        let builds = [
            "CREATE UNIQUE INDEX ik_id ON ik (id)",
            "CREATE INDEX ik_s ON ik (s)",
            "CREATE UNIQUE INDEX ik_b ON ik (b)",
            "CREATE INDEX ik_d ON ik (d, id)",
            "CREATE UNIQUE INDEX ik_n ON ik (n)",
            "CREATE INDEX ik_sb ON ik (s, b)",
            "CREATE INDEX ik_bs ON ik (b, s)",
            "CREATE INDEX ik_late ON ik (late, id)",
        ];
        let queries = [
            "SELECT count(*), sum(id) FROM ik WHERE id > 100",
            "SELECT s, count(*) FROM ik WHERE s < -140 GROUP BY s ORDER BY s",
            "SELECT b FROM ik WHERE b < -14900000000000 ORDER BY b",
            "SELECT d, id FROM ik WHERE d < date '2000-01-03' ORDER BY d, id",
            "SELECT n FROM ik WHERE n < -6390 OR n IS NULL ORDER BY n NULLS FIRST LIMIT 80",
            "SELECT s, b FROM ik WHERE s = -150 ORDER BY b",
            "SELECT b, s FROM ik WHERE b BETWEEN 1 AND 6010 ORDER BY b",
            "SELECT late, id FROM ik WHERE late <> 7 AND id < 6010 OR late = 7 AND id < 5 ORDER BY late, id",
        ];
        let bad = [
            "CREATE UNIQUE INDEX ik_bad ON ik (s)",
            "CREATE UNIQUE INDEX ik_bad ON ik (d)",
            "CREATE UNIQUE INDEX ik_bad ON ik (late)",
            "CREATE UNIQUE INDEX ik_bad ON ik (n) NULLS NOT DISTINCT",
            "CREATE UNIQUE INDEX ik_bad ON ik (s, d)",
        ];
        let mut stats = Vec::new();
        for (workers, spill) in [(0, None), (2, None), (2, Some(4096))] {
            let mut round = || {
                run(&mut s, &format!("SET max_parallel_maintenance_workers = {workers}"));
                let before = pg_engine::exec::parscan::index_builds();
                run(&mut s, &builds.join(";\n"));
                assert_eq!(pg_engine::exec::parscan::index_builds() - before, if workers > 0 { builds.len() as u64 } else { 0 });
                run(&mut s, "VACUUM ik");
                let mut got = Vec::new();
                for q in queries {
                    run(&mut s, "SET enable_seqscan = off;\nSET enable_bitmapscan = off");
                    let plan = rows(&mut s, &format!("EXPLAIN (COSTS OFF) {q}")).join("\n");
                    assert!(plan.contains("Index"), "{q}: {plan}");
                    let by_index = rows(&mut s, q);
                    run(&mut s, "RESET enable_seqscan;\nSET enable_indexscan = off;\nSET enable_indexonlyscan = off");
                    assert_eq!(by_index, rows(&mut s, q), "{q}");
                    run(&mut s, "RESET enable_bitmapscan;\nRESET enable_indexscan;\nRESET enable_indexonlyscan");
                    got.push(by_index.join(" "));
                }
                got.extend(rows(&mut s, "SELECT relname, relpages, reltuples FROM pg_class WHERE relname LIKE 'ik\\_%' ORDER BY relname"));
                for sql in bad {
                    let e = s.query(sql).unwrap_err();
                    assert!(e.message.contains("could not create unique index"), "{sql}: {e:?}");
                    got.push(format!("{:?}", (e.code, e.message.clone(), e.detail.clone())));
                }
                stats.push(got);
                run(&mut s, "DROP INDEX ik_id, ik_s, ik_b, ik_d, ik_n, ik_sb, ik_bs, ik_late");
            };
            match spill {
                Some(n) => pg_engine::exec::parscan::with_build_spill_bytes(n, round),
                None => round(),
            }
        }
        assert_eq!(stats[0], stats[1]);
        assert_eq!(stats[0], stats[2]);
    });
}

/// A build that reads the rows by itself keeps no more of them than its share of
/// maintenance_work_mem: its entries, a btree's measure keys and a unique index's keys go through
/// sorted runs. The same indexes, pg_class numbers and unique errors as from memory: expressions,
/// predicates, INCLUDE, DESC, collations, long values, a hash index, REINDEX, and entries that
/// can't go in as a run (a savepoint is open).
#[test]
fn serial_builds_spill() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    with_max_versions(500, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', deterministic = false);
             CREATE TABLE sb (id int NOT NULL, a int, t text, u text COLLATE ci, c char(9), n numeric);
             INSERT INTO sb SELECT g, CASE WHEN g % 97 = 0 THEN NULL ELSE g % 211 END, md5(g::text) || CASE WHEN g % 1500 = 0 THEN repeat('long ', 15000) ELSE '' END, CASE WHEN g % 2 = 0 THEN 'Ab' ELSE 'aB' END || g / 3, 'c' || g % 40, g / 7.0 FROM generate_series(1, 6000) g;
             VACUUM sb;
             SET max_parallel_maintenance_workers = 0");
        let builds = [
            "CREATE UNIQUE INDEX sb_1 ON sb ((id * 2))",
            "CREATE INDEX sb_2 ON sb ((a % 10), t)",
            "CREATE INDEX sb_3 ON sb ((t || '-' || a)) INCLUDE (n) WHERE a > 5",
            "CREATE INDEX sb_4 ON sb ((lower(u)) DESC NULLS LAST, id)",
            "CREATE INDEX sb_5 ON sb (u, c)",
            "CREATE INDEX sb_6 ON sb (t)",
            "CREATE INDEX sb_7 ON sb USING hash ((id % 1000))",
            "CREATE UNIQUE INDEX sb_8 ON sb (n, (a IS NULL))",
            "CREATE INDEX sb_9 ON sb ((c || ''))",
        ];
        let queries = [
            "SELECT count(*), sum(id) FROM sb WHERE id * 2 BETWEEN 100 AND 9000",
            "SELECT a % 10, md5(t) FROM sb WHERE a % 10 = 3 AND t < '3' ORDER BY a % 10, t COLLATE \"C\", id",
            "SELECT id FROM sb WHERE a > 5 AND t || '-' || a < '08' ORDER BY id",
            "SELECT count(*), min(id) FROM sb WHERE lower(u) = 'ab77'",
            "SELECT count(*), max(id) FROM sb WHERE u = 'AB500'",
            "SELECT count(*), sum(length(t)) FROM sb WHERE t > 'a'",
            "SELECT id FROM sb WHERE id % 1000 = 7 ORDER BY id",
            "SELECT id, n FROM sb WHERE n < 3 AND a IS NOT NULL ORDER BY n, id",
        ];
        let bad = [
            "CREATE UNIQUE INDEX sb_bad ON sb ((a % 10))",
            "CREATE UNIQUE INDEX sb_bad ON sb (u)",
            "CREATE UNIQUE INDEX sb_bad ON sb ((c || 'x'))",
            "CREATE UNIQUE INDEX sb_bad ON sb ((CASE WHEN id < 5990 THEN id END)) NULLS NOT DISTINCT",
            "CREATE UNIQUE INDEX sb_bad ON sb ((left(t, 1) || repeat('w', 40)))",
        ];
        let mut stats = Vec::new();
        for (spill, savepoint) in [(None, false), (Some(4096), false), (Some(4096), true)] {
            let spills = pg_engine::exec::parscan::index_build_spills();
            let mut round = || {
                if savepoint {
                    run(&mut s, "BEGIN;\nSAVEPOINT a");
                }
                run(&mut s, &builds.join(";\n"));
                if savepoint {
                    run(&mut s, "COMMIT");
                } else {
                    run(&mut s, "REINDEX INDEX sb_2;\nREINDEX INDEX sb_4");
                }
                let mut got = Vec::new();
                for q in queries {
                    run(&mut s, "SET enable_seqscan = off");
                    let plan = rows(&mut s, &format!("EXPLAIN (COSTS OFF) {q}")).join("\n");
                    assert!(plan.contains("Index"), "{q}: {plan}");
                    let by_index = rows(&mut s, q);
                    run(&mut s, "RESET enable_seqscan;\nSET enable_indexscan = off;\nSET enable_indexonlyscan = off;\nSET enable_bitmapscan = off");
                    assert_eq!(by_index, rows(&mut s, q), "{q}");
                    run(&mut s, "RESET enable_bitmapscan;\nRESET enable_indexscan;\nRESET enable_indexonlyscan");
                    got.push(by_index.join(" "));
                }
                got.extend(rows(&mut s, "SELECT relname, relpages, reltuples FROM pg_class WHERE relname LIKE 'sb\\_%' ORDER BY relname"));
                for sql in bad {
                    let e = s.query(sql).unwrap_err();
                    assert!(e.message.contains("could not create unique index"), "{sql}: {e:?}");
                    got.push(format!("{:?}", (e.code, e.message.clone(), e.detail.clone())));
                }
                stats.push(got);
                run(&mut s, "DROP INDEX sb_1, sb_2, sb_3, sb_4, sb_5, sb_6, sb_7, sb_8, sb_9;\nVACUUM sb");
            };
            match spill {
                Some(n) => pg_engine::exec::parscan::with_build_spill_bytes(n, round),
                None => round(),
            }
            let spilled = pg_engine::exec::parscan::index_build_spills() - spills;
            assert_eq!(spilled > 100, spill.is_some(), "{spilled} runs spilled");
        }
        assert_eq!(stats[0], stats[1]);
        assert_eq!(stats[0], stats[2]);
    });
}

/// An outer sink can already be open when a nested operation starts a
/// subtransaction. Both fresh-write entry points must honor its rollback,
/// including across a spill. A released subtransaction keeps its writes.
#[test]
fn sink_savepoint_rollback() {
    use pg_engine::txn::Isolation;
    use std::sync::atomic::AtomicBool;
    let dir = tempfile::tempdir().unwrap();
    let eng = with_txn_spill_bytes(64 << 10, || open(dir.path()));
    let s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    let db = &s.state.db;
    let mut txn = db.begin(Isolation::ReadCommitted, false, std::sync::Arc::new(AtomicBool::new(false)));
    txn.begin_statement(true).unwrap();
    assert!(txn.open_sink());
    txn.sink_runs_ok();
    txn.put_fresh(b"zzzzzzzz0".to_vec(), b"before".to_vec()).unwrap();
    txn.savepoint("sub");
    txn.put_fresh(b"zzzzzzzz1".to_vec(), b"discard".to_vec()).unwrap();
    txn.put_fresh_parts(b"zzzzzzzz2", b"di", b"scard").unwrap();
    txn.put_fresh(b"zzzzzzzz3".to_vec(), vec![1; 128 << 10]).unwrap();
    txn.rollback_to("sub").unwrap();
    txn.put_fresh_parts(b"zzzzzzzz4", b"ke", b"pt").unwrap();
    txn.release_savepoint("sub").unwrap();
    txn.put_fresh(b"zzzzzzzz5".to_vec(), b"after".to_vec()).unwrap();
    txn.close_sink().unwrap();
    let ts = txn.commit().unwrap();
    for k in [b"zzzzzzzz1", b"zzzzzzzz2", b"zzzzzzzz3"] {
        assert!(db.store.get(k, ts).unwrap().is_none(), "committed rolled-back key {k:?}");
    }
    for (k, v) in [(b"zzzzzzzz0", "before"), (b"zzzzzzzz4", "kept"), (b"zzzzzzzz5", "after")] {
        assert_eq!(db.store.get(k, ts).unwrap().as_deref(), Some(v.as_bytes()));
    }
}

/// An IMMUTABLE index function can call a volatile helper. Its second
/// INSERT must find the first one's primary key even during a bulk load.
#[test]
fn generated_load_index_callback_checks_unique_keys() {
    let dir = tempfile::tempdir().unwrap();
    let eng = with_txn_spill_bytes(64 << 10, || open(dir.path()));
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, "CREATE TABLE audit(i int PRIMARY KEY);
        CREATE TABLE r(i int, pad text);
        CREATE FUNCTION audit_key(x int) RETURNS int LANGUAGE plpgsql VOLATILE AS $$
            BEGIN IF x IN (1,2) THEN INSERT INTO audit VALUES (7); END IF; RETURN x; END $$;
        CREATE FUNCTION k(x int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN audit_key(x); END $$");
    let insert = "INSERT INTO r SELECT i, repeat('x',100) FROM generate_series(1,10000) i";
    for (setup, sql) in [
        ("CREATE INDEX r_i ON r (k(i))", insert),
        ("DROP INDEX r_i;\nCREATE INDEX r_i ON r(i) WHERE k(i) > 0", insert),
        ("ALTER FUNCTION k(int) VOLATILE", insert),
        // A collision after the original delayed opening and several spills.
        ("DROP INDEX r_i;\nALTER FUNCTION k(int) IMMUTABLE;\nCREATE INDEX r_i ON r(k(i-10000))",
            "INSERT INTO r SELECT i, repeat('x',100) FROM generate_series(1,11000) i"),
        // The first source row runs before the sink would open. Make
        // the second and third source rows collide.
        ("DROP INDEX r_i",
            "INSERT INTO r SELECT k(i-1), 'x' FROM generate_series(1,10000) i"),
        ("ALTER TABLE r ADD CHECK (k(i-1) >= 0)", insert),
    ] {
        run(&mut s, setup);
        let err = s.query(sql).unwrap_err();
        assert_eq!(err.code, "23505", "{setup}");
        assert_eq!(rows(&mut s, "SELECT count(*) FROM audit"), ["[Int8(0)]"]);
        assert_eq!(rows(&mut s, "SELECT count(*) FROM r"), ["[Int8(0)]"]);
    }
    let err = s.query_copy("COPY r(i) FROM STDIN", b"1\n2\n3\n").unwrap_err();
    assert_eq!(err.code, "23505");
    assert_eq!(rows(&mut s, "SELECT count(*) FROM audit"), ["[Int8(0)]"]);
    assert_eq!(rows(&mut s, "SELECT count(*) FROM r"), ["[Int8(0)]"]);
}

/// Check that safe defaults, casts, IN comparisons and AFTER events can
/// still use the sink. Both triggers must see even the last buffered row.
#[test]
fn generated_load_safe_after_events() {
    let dir = tempfile::tempdir().unwrap();
    let eng = with_txn_spill_bytes(64 << 10, || open(dir.path()));
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, "CREATE TABLE audit(n int);
        CREATE TABLE t(id serial PRIMARY KEY, ts timestamptz DEFAULT now(), v int CHECK (v % 3 IN (0,1,2)));
        CREATE FUNCTION last_row() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN INSERT INTO audit SELECT max(id) FROM t; RETURN NULL; END $$;
        CREATE TRIGGER first AFTER INSERT ON t FOR EACH ROW WHEN (NEW.v = 1) EXECUTE FUNCTION last_row();
        CREATE FUNCTION batch() RETURNS trigger LANGUAGE plpgsql AS $$
            BEGIN INSERT INTO audit SELECT count(*) FROM added; RETURN NULL; END $$;
        CREATE TRIGGER batch AFTER INSERT ON t REFERENCING NEW TABLE AS added FOR EACH STATEMENT EXECUTE FUNCTION batch()");
    let data: String = (1..=3000).map(|i| format!("{i}\n")).collect();
    let sunk = pg_engine::txn::SINK_RUNS.load(Ordering::Relaxed);
    s.query_copy("COPY t(v) FROM STDIN", data.as_bytes()).unwrap();
    assert!(pg_engine::txn::SINK_RUNS.load(Ordering::Relaxed) > sunk, "COPY runs from the sink");
    assert_eq!(rows(&mut s, "SELECT count(DISTINCT ts), count(*) FROM t WHERE id = v"), ["[Int8(1), Int8(3000)]"]);
    assert_eq!(rows(&mut s, "SELECT n FROM audit"), ["[Int4(3000)]", "[Int4(3000)]"]);
    run(&mut s, "TRUNCATE t, audit;
        ALTER TABLE t ADD COLUMN u uuid;
        ALTER TABLE t ADD COLUMN j jsonb");
    let sunk = pg_engine::txn::SINK_RUNS.load(Ordering::Relaxed);
    run(&mut s, "INSERT INTO t(v, ts, u, j) SELECT i, current_timestamp::text::timestamptz,
        md5(i::text)::uuid, i::text::jsonb FROM generate_series(1,10000) i");
    assert!(pg_engine::txn::SINK_RUNS.load(Ordering::Relaxed) > sunk, "INSERT runs from the sink");
    assert_eq!(rows(&mut s, "SELECT count(*) FROM t WHERE id = v + 3000 AND u = md5(v::text)::uuid AND j = v::text::jsonb"), ["[Int8(10000)]"]);
    assert_eq!(rows(&mut s, "SELECT n FROM audit ORDER BY 1"), ["[Int4(10000)]", "[Int4(13000)]"]);
}

/// LANGUAGE internal can expose a built-in under another built-in's
/// name. Both of these aliases invoke a writer while evaluating a CHECK.
#[test]
fn generated_load_internal_alias() {
    for setup in [
        "CREATE DOMAIN dpos AS int CHECK (w(VALUE) > 0);
         CREATE FUNCTION md5(text, text) RETURNS boolean LANGUAGE internal STABLE PARALLEL SAFE AS 'pg_input_is_valid';
         CREATE TABLE t(i int CHECK (md5(i::text, 'dpos')))",
        "CREATE FUNCTION md5(text, boolean, boolean, text) RETURNS xml LANGUAGE internal STABLE PARALLEL SAFE AS 'query_to_xml';
         CREATE TABLE t(i int CHECK (md5('SELECT ins(' || i || ')', false, false, '') IS NOT NULL))",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let eng = with_txn_spill_bytes(64 << 10, || open(dir.path()));
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE audit(k int PRIMARY KEY);
            CREATE FUNCTION ins(x int) RETURNS int LANGUAGE plpgsql VOLATILE AS $$
                BEGIN INSERT INTO audit VALUES (CASE WHEN x IN (5000,6000,9998) THEN -1 ELSE x END); RETURN 1; END $$;
            CREATE FUNCTION w(x int) RETURNS int LANGUAGE sql STABLE AS 'SELECT ins(x)'");
        run(&mut s, setup);
        let err = s.query("INSERT INTO t SELECT g FROM generate_series(1,10000) g").unwrap_err();
        assert_eq!(err.code, "23505", "{setup}");
        assert_eq!(rows(&mut s, "SELECT count(*) FROM audit"), ["[Int8(0)]"]);
        assert_eq!(rows(&mut s, "SELECT count(*) FROM t"), ["[Int8(0)]"]);
    }
}

/// A SQL wrapper's STABLE declaration says nothing about the volatile
/// helper it calls. Duplicate keys must abort both tables' writes.
#[test]
fn generated_load_stable_wrapper_writes() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, "CREATE TABLE audit(k int PRIMARY KEY);
        CREATE FUNCTION ins(x int) RETURNS int LANGUAGE plpgsql VOLATILE AS $$
            BEGIN INSERT INTO audit VALUES (CASE WHEN x IN (5000,6000,9998) THEN -1 ELSE x END); RETURN 1; END $$;
        CREATE FUNCTION w(x int) RETURNS int LANGUAGE sql STABLE AS 'SELECT ins(x)';
        CREATE TABLE t(i int CHECK (w(i) > 0))");
    let err = s.query("INSERT INTO t SELECT g FROM generate_series(1,10000) g").unwrap_err();
    assert_eq!(err.code, "23505");
    assert_eq!(rows(&mut s, "SELECT count(*) FROM audit"), ["[Int8(0)]"]);
    assert_eq!(rows(&mut s, "SELECT count(*) FROM t"), ["[Int8(0)]"]);
}

/// A volatile helper called through a STABLE PL/pgSQL wrapper sees
/// previous rows of the statement, including before the first spill.
#[test]
fn generated_load_stable_wrapper_reads() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, "CREATE FUNCTION f(x int) RETURNS boolean LANGUAGE plpgsql VOLATILE AS $$
            BEGIN IF x = 2 THEN RETURN EXISTS (SELECT 1 FROM t WHERE i = 1); END IF; RETURN true; END $$;
        CREATE FUNCTION sw(x int) RETURNS boolean LANGUAGE plpgsql STABLE AS $$ BEGIN RETURN f(x); END $$;
        CREATE TABLE t(i int);
        ALTER TABLE t ADD CHECK (sw(i));
        INSERT INTO t SELECT g FROM generate_series(1,10000) g");
    assert_eq!(rows(&mut s, "SELECT count(*) FROM t"), ["[Int8(10000)]"]);
}

/// A domain function's EXCEPTION block rolls its own INSERT back, including
/// when the outer statement is large enough to use the bulk sink.
#[test]
fn generated_load_domain_rollback() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, "CREATE TABLE audit(i int PRIMARY KEY);
        CREATE FUNCTION f(x int) RETURNS boolean LANGUAGE plpgsql VOLATILE AS $$
            BEGIN IF x = 2 THEN BEGIN INSERT INTO audit VALUES (x); RAISE EXCEPTION 'discard'; EXCEPTION WHEN raise_exception THEN NULL; END; END IF; RETURN true; END $$;
        CREATE DOMAIN checked AS int CHECK(f(VALUE));
        CREATE TABLE r(i checked);
        INSERT INTO r SELECT i FROM generate_series(1,10000) i");
    assert_eq!(rows(&mut s, "SELECT count(*) FROM audit"), ["[Int8(0)]"]);
    assert_eq!(rows(&mut s, "SELECT count(*) FROM r"), ["[Int8(10000)]"]);
}

#[test]
fn generated_load_domain_sees_previous_rows() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, "CREATE FUNCTION f(x int) RETURNS boolean LANGUAGE plpgsql VOLATILE AS $$
            BEGIN IF x = 2 THEN RETURN EXISTS (SELECT 1 FROM r WHERE i = 1); END IF; RETURN true; END $$;
        CREATE DOMAIN checked AS int CHECK(f(VALUE));
        CREATE TABLE r(i checked);
        INSERT INTO r SELECT i FROM generate_series(1,10000) i");
    assert_eq!(rows(&mut s, "SELECT count(*) FROM r"), ["[Int8(10000)]"]);
}

/// PostgreSQL assigns the transaction ID on the first write, after evaluating
/// the first row's default and constraints.
#[test]
fn generated_load_first_row_xid() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, "CREATE TABLE r(i int, missing boolean DEFAULT (pg_current_xact_id_if_assigned() IS NULL));
        INSERT INTO r(i) SELECT i FROM generate_series(1,10000) i");
    assert_eq!(rows(&mut s, "SELECT i FROM r WHERE missing"), ["[Int4(1)]"]);
    run(&mut s, "CREATE TABLE c(i int CHECK(i <> 1 OR pg_current_xact_id_if_assigned() IS NULL));
        INSERT INTO c SELECT i FROM generate_series(1,10000) i");
    assert_eq!(rows(&mut s, "SELECT count(*) FROM c"), ["[Int8(10000)]"]);
}

/// Compare generated numeric values with the numeric_out / float8in path,
/// including display zeros and values past exact binary64 operands.
#[test]
fn generated_load_expressions() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    // Unknown literals take their target types. Exercise a partial final
    // batch and a primary key built from the staged heap's row ids.
    run(&mut s, "CREATE TABLE lit(i int, bucket int, n int, pad char(9));
        INSERT INTO lit SELECT i, (i - 1) / 100 + 1, '007', 'abc' FROM generate_series(1, 1031) i;
        ALTER TABLE lit ADD PRIMARY KEY (i)");
    assert_eq!(rows(&mut s, "SELECT count(*) FROM lit WHERE bucket = (i - 1) / 100 + 1
        AND n = 7 AND octet_length(pad) = 9 AND pad = 'abc'"), ["[Int8(1031)]"]);
    assert_eq!(rows(&mut s, "SELECT bucket FROM lit WHERE i = 1031"), ["[Int4(11)]"]);
    run(&mut s, "CREATE TABLE gen (i int, x float8, y numeric(12,2), h text);
        INSERT INTO gen SELECT i, (i::bigint * 2654435761 % 1000003) / 1000.0,
            i::bigint / 8.0, md5(i::text) FROM generate_series(-100, 100) i");
    assert_eq!(rows(&mut s, "SELECT count(*) FROM gen
        WHERE x = ((i::bigint * 2654435761 % 1000003) / 1000.0)::text::float8
          AND y = round(i::numeric / 8.0, 2)
          AND length(h) = 32 AND h = encode(decode(h, 'hex'), 'hex')"), ["[Int8(201)]"]);
    assert_eq!(rows(&mut s, "SELECT count(*) FROM gen WHERE i = 1 AND h = 'c4ca4238a0b923820dcc509a6f75849b'"), ["[Int8(1)]"]);
    assert_eq!(rows(&mut s, "SELECT count(*) FROM (VALUES (900719925474099.3), (-900719925474099.2),
        (0.00000000000000000000001), (0.0000000000000000000001), (12.12500000000000000000)) v(n)
        WHERE n::float8 = n::text::float8"), ["[Int8(5)]"]);
    // Both assignment casts discard the division's display scale. Compare
    // with an unbounded quotient sent through text, including halfway cases.
    run(&mut s, "INSERT INTO gen (i,x,y) SELECT i, i / -100.00, i / 1000.0 FROM generate_series(-125,125) i");
    assert_eq!(rows(&mut s, "SELECT count(*) FROM gen WHERE h IS NULL
        AND x = (i / -100.00)::text::float8 AND y::text = ((i / 1000.0)::text::numeric(12,2))::text"), ["[Int8(251)]"]);
    for sql in ["SELECT ((i + 1) / 100.0)::float8 FROM generate_series(2147483646,2147483647) i",
                "SELECT (i / 100.0)::numeric(3,1) FROM generate_series(9994,9995) i"] {
        assert_eq!(s.query(sql).unwrap_err().code, "22003");
    }
    let err = s.query("INSERT INTO gen (x) SELECT 3.0 / i FROM generate_series(-2, 1) i").unwrap_err();
    assert_eq!(err.code, "22012");
    let err = s.query("SELECT (i + 1)::bigint * 2 FROM generate_series(2147483646,2147483647) i").unwrap_err();
    assert_eq!(err.code, "22003");
}

#[test]
fn analyze_after_load_counts_indexes_without_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, "CREATE TABLE loaded (k int PRIMARY KEY, v int) WITH (autovacuum_enabled = off);
        CREATE INDEX loaded_v ON loaded (v);
        INSERT INTO loaded SELECT k, k % 7 FROM generate_series(1, 2000) k;
        VACUUM ANALYZE loaded");
    for (n, vacuum) in [(2000, ""), (1900, "DELETE FROM loaded WHERE k <= 100;\nVACUUM (ANALYZE, INDEX_CLEANUP OFF) loaded")] {
        run(&mut s, vacuum);
        let q = format!("SELECT count(*) FROM pg_class WHERE relname IN ('loaded_pkey','loaded_v')
            AND reltuples = {n} AND relpages > 1 AND relpages * 8192 = pg_relation_size(oid)");
        assert_eq!(rows(&mut s, &q), ["[Int8(2)]"]);
    }
}

/// Rows of an INSERT .. SELECT are staged under CHECKs that only the row decides, their constant calls computed; not under one
/// that calls a function for each row.
#[test]
fn checked_rows_are_staged() {
    use pg_engine::exec::dml::stored_inserts;
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, "CREATE FUNCTION zero() RETURNS int LANGUAGE plpgsql IMMUTABLE AS 'begin return 0; end';
        CREATE FUNCTION same(int) RETURNS int LANGUAGE plpgsql IMMUTABLE AS 'begin return $1; end';
        CREATE FUNCTION over(int) RETURNS boolean LANGUAGE sql IMMUTABLE AS 'select $1 > zero()';
        CREATE TABLE a (i int, CHECK (i > 0), CHECK (i % 1000 < 999 OR i IS NULL));
        CREATE TABLE b (i int, CHECK (over(i)));
        CREATE TABLE c (i int, CHECK (same(i) > 0));
        CREATE TABLE src AS SELECT g AS i FROM generate_series(1, 900) g");
    for (t, staged) in [("a", 1800), ("b", 1800), ("c", 0)] {
        let before = stored_inserts();
        run(&mut s, &format!("INSERT INTO {t} SELECT g FROM generate_series(1, 900) g;\nINSERT INTO {t} SELECT i FROM src"));
        assert_eq!(stored_inserts() - before, staged, "{t}");
        assert_eq!(rows(&mut s, &format!("SELECT count(*), sum(i) FROM {t}")), ["[Int8(1800), Int8(810900)]"]);
    }
}

/// Generated rows can cross the model limit or fall back between batches. A
/// reordered target always takes the ordinary insertion path as a reference.
#[test]
fn generated_heap_runs() {
    use pg_engine::exec::dml::stored_inserts;
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    with_max_versions(500, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE gen (i int, q int NOT NULL, v numeric(8,2), s text) WITH (fillfactor=75, autovacuum_enabled=off);
            CREATE TABLE slow (LIKE gen INCLUDING ALL) WITH (fillfactor=75, autovacuum_enabled=off)");
        let tail = "CASE WHEN i % 11 <> 0 THEN i / 8.0 END, CASE WHEN i = 29 THEN repeat('x', 500) ELSE 'ok' END FROM generate_series(-400, 400) i";
        let before = stored_inserts();
        run(&mut s, &format!("INSERT INTO gen SELECT i, i / 3, {tail}"));
        assert_eq!(stored_inserts() - before, 800);
        run(&mut s, &format!("INSERT INTO slow(q,i,v,s) SELECT i / 3, i, {tail}"));
        let read = |s: &mut Session, t| rows(s, &format!("SELECT ctid, i, q, v, s FROM {t} ORDER BY i"));
        assert_eq!(read(&mut s, "gen"), read(&mut s, "slow"));
        assert_eq!(rows(&mut s, "SELECT q FROM gen WHERE i = -4"), ["[Int4(-1)]"]);
        for (expr, code) in [("1 / (i - 277)", "22012"), ("CASE WHEN i <> 277 THEN i END", "23502")] {
            for sql in [format!("INSERT INTO gen SELECT i, {expr}, NULL, ''"),
                        format!("INSERT INTO slow(q,i,v,s) SELECT {expr}, i, NULL, ''")] {
                let err = s.query(&format!("{sql} FROM generate_series(1, 300) i")).unwrap_err();
                assert_eq!(err.code, code);
            }
            run(&mut s, "SELECT pg_stat_force_next_flush()");
            assert_eq!(rows(&mut s, "SELECT pg_relation_size('gen') = pg_relation_size('slow'),
                (SELECT n_tup_ins FROM pg_stat_user_tables WHERE relname = 'gen') =
                (SELECT n_tup_ins FROM pg_stat_user_tables WHERE relname = 'slow')"), ["[Bool(true), Bool(true)]"]);
        }
        run(&mut s, "CREATE TABLE xid_rows(i int, missing boolean);
            INSERT INTO xid_rows SELECT i, pg_current_xact_id_if_assigned() IS NULL FROM generate_series(1, 300) i");
        assert_eq!(rows(&mut s, "SELECT i FROM xid_rows WHERE missing"), ["[Int4(1)]"]);
        // A declared immutable wrapper can still consult the target.
        run(&mut s, "CREATE TABLE wrapped(i int, seen boolean);
            CREATE FUNCTION seen(x int) RETURNS boolean LANGUAGE plpgsql VOLATILE AS $$
                BEGIN IF x=2 THEN RETURN EXISTS (SELECT 1 FROM wrapped WHERE i = 1); END IF; RETURN false; END $$;
            CREATE FUNCTION iseen(x int) RETURNS boolean LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN seen(x); END $$;
            INSERT INTO wrapped SELECT i, iseen(i) FROM generate_series(1,300) i");
        assert_eq!(rows(&mut s, "SELECT i FROM wrapped WHERE seen"), ["[Int4(2)]"]);
        // Even a built-in name with an internal implementation can call
        // a domain CHECK that expects to see the preceding row.
        run(&mut s, "CREATE TABLE aliased(i int, valid boolean);
            CREATE FUNCTION earlier(x int) RETURNS boolean LANGUAGE plpgsql VOLATILE AS $$
                BEGIN IF x=2 THEN RETURN EXISTS (SELECT 1 FROM aliased WHERE i=1); END IF; RETURN true; END $$;
            CREATE DOMAIN checked AS int CHECK (earlier(VALUE));
            CREATE FUNCTION md5(text, text) RETURNS boolean LANGUAGE internal IMMUTABLE AS 'pg_input_is_valid';
            INSERT INTO aliased SELECT i, md5(i::text, 'checked') FROM generate_series(1,10000) i");
        assert_eq!(rows(&mut s, "SELECT count(*) FROM aliased WHERE valid"), ["[Int8(10000)]"]);
        let err = s.query("SELECT i / (-1) FROM generate_series('-9223372036854775808'::bigint, '-9223372036854775807'::bigint) i").unwrap_err();
        assert_eq!(err.code, "22003");
    });
}

/// A savepoint forces the row-at-a-time build. Compare its entire btree image
/// (prefix sizes, postings and TIDs included) with both sorted-run builds.
#[test]
fn modelled_integer_builds_match_the_serial_tree() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, "CREATE TABLE mi (id int, a smallint, b bigint, d date, pad text) WITH (autovacuum_enabled = off);
         INSERT INTO mi SELECT i, CASE WHEN i % 53 <> 0 THEN (i % 23 - 11)::smallint END,
            (i::bigint - 3000) * 5000000000, date '1990-01-01' + i % 31, repeat('x', 200)
            FROM generate_series(1, 6000) i;
         ALTER TABLE mi ADD COLUMN late int DEFAULT 7;
         UPDATE mi SET late = -1 WHERE id % 17 = 0;
         SET min_parallel_table_scan_size = 0");
    let table = table_oid(&mut s, "mi");
    let mut reference = None;
    for (workers, savepoint) in [(0, true), (0, false), (2, false)] {
        run(&mut s, &format!("SET max_parallel_maintenance_workers = {workers}"));
        if savepoint {
            run(&mut s, "BEGIN;\nSAVEPOINT build");
        }
        run(&mut s, "CREATE INDEX mi_ad ON mi (a, d);
             CREATE UNIQUE INDEX mi_ab ON mi (a, b);
             CREATE INDEX mi_late ON mi (id, late)");
        if savepoint {
            run(&mut s, "COMMIT");
        }
        let mut image = Vec::new();
        for name in ["mi_ad", "mi_ab", "mi_late"] {
            let index = table_oid(&mut s, name);
            pg_engine::exec::sizing::with_btree(table, index, &s.state.db, |b| b.write_image(&mut image)).unwrap();
        }
        run(&mut s, "SET enable_seqscan = off");
        let matches = rows(&mut s, "SELECT id, late FROM mi WHERE id BETWEEN 10 AND 35 ORDER BY id");
        run(&mut s, "RESET enable_seqscan");
        let e = s.query("CREATE UNIQUE INDEX mi_bad ON mi (a, d) NULLS NOT DISTINCT").unwrap_err();
        let result = (image, matches, e.code, e.detail.clone());
        assert!(reference.get_or_insert_with(|| result.clone()) == &result, "{workers} workers");
        run(&mut s, "DROP INDEX mi_ad, mi_ab, mi_late");
    }
}

/// Sorting by the variable-width primary key within a group of equal
/// secondary keys gives a different order than sorting by heap TID. A
/// group spans several postings, including the NULL group.
#[test]
fn modelled_index_groups_follow_heap_tids() {
    use pg_engine::exec::parscan::index_builds;
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, "CREATE TABLE mg (id text PRIMARY KEY, v int) WITH (roll_pk_clustered = true, autovacuum_enabled = off);
        INSERT INTO mg SELECT (4097-i)::text, CASE WHEN i % 4 <> 0 THEN i % 4 END FROM generate_series(1,4096) i;
        UPDATE mg SET v = -1 WHERE id::int % 11 = 0;
        SET min_parallel_table_scan_size = 0");
    let table = table_oid(&mut s, "mg");
    let mut images = Vec::new();
    for (workers, expected_builds) in [(0, 0), (2, 2)] {
        run(&mut s, &format!("SET max_parallel_maintenance_workers = {workers}"));
        let before = index_builds();
        run(&mut s, "CREATE INDEX mg_post ON mg (v) WITH (fillfactor=75);
            CREATE INDEX mg_plain ON mg (v) WITH (deduplicate_items=off)");
        assert_eq!(index_builds() - before, expected_builds);
        let mut image = Vec::new();
        for name in ["mg_post", "mg_plain"] {
            let index = table_oid(&mut s, name);
            pg_engine::exec::sizing::with_btree(table, index, &s.state.db, |b| b.write_image(&mut image)).unwrap();
        }
        images.push(image);
        run(&mut s, "DROP INDEX mg_post, mg_plain");
    }
    assert!(images[0] == images[1]);
}

/// What bulk statements leave in the heap model when their rows past the first few are
/// modelled at the end (`sizing::with_defer_after`): the same TIDs and sizes as modelled row
/// by row, for COPY and INSERT … SELECT, a failed COPY, and loads past the model's size
/// (whose sizes are estimates either way).
#[test]
fn deferred_model_matches() {
    let script = |s: &mut Session| -> Vec<String> {
        run(s, "CREATE TABLE src (id int, a int, b text);\nCREATE TABLE dc (id int NOT NULL, a int, b text);\nCREATE INDEX dc_a ON dc (a);\nCREATE TABLE di (id int, a int, b text);\nCREATE UNIQUE INDEX di_id ON di (id);\nCREATE TABLE dbig (id int, a int)");
        run(s, "INSERT INTO src SELECT g, g % 37, repeat('x', g % 50) FROM generate_series(1, 3000) g");
        let data: String = (1..=3000).map(|i| format!("{i}\t{}\tv{}\n", i % 37, "y".repeat(i % 40))).collect();
        s.query_copy("COPY dc FROM STDIN", data.as_bytes()).unwrap();
        run(s, "INSERT INTO di SELECT * FROM src;\nDELETE FROM di WHERE id % 3 = 0;\nVACUUM di;\nINSERT INTO di SELECT id + 5000, a, b FROM src");
        // A COPY failing past its first rows, in a savepoint.
        run(s, "BEGIN;\nSAVEPOINT a");
        let dup: String = (1..=2500).map(|i| format!("{}\t1\tz\n", if i == 2400 { 7 } else { 10_000 + i })).collect();
        assert!(s.query_copy("COPY di FROM STDIN", dup.as_bytes()).is_err());
        run(s, "ROLLBACK TO a;\nCOMMIT");
        with_max_versions(2000, || {
            let big: String = (1..=5000).map(|i| format!("{i}\t{}\n", i % 11)).collect();
            s.query_copy("COPY dbig FROM STDIN", big.as_bytes()).unwrap();
            run(s, "INSERT INTO dbig SELECT g, g FROM generate_series(1, 3000) g");
        });
        run(s, "ANALYZE");
        let mut out = Vec::new();
        for q in [
            "SELECT ctid, id FROM dc ORDER BY id",
            "SELECT ctid, id FROM di ORDER BY id",
            "SELECT relname, relpages, reltuples FROM pg_class WHERE relname IN ('dc', 'dc_a', 'di', 'di_id', 'dbig') ORDER BY 1",
            "SELECT pg_relation_size('dc'), pg_relation_size('dc_a'), pg_relation_size('di'), pg_relation_size('di_id'), pg_relation_size('dbig')",
            "SELECT count(*), sum(id) FROM dbig",
        ] {
            out.extend(rows(s, q));
        }
        out
    };
    let mut results = Vec::new();
    for n in [usize::MAX, 0, 50] {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        results.push(pg_engine::exec::sizing::with_defer_after(n, || script(&mut s)));
    }
    for (i, what) in [(1, "deferred from the first row"), (2, "deferred past 50 rows")] {
        let (a, b) = (&results[0], &results[i]);
        let first = a.iter().zip(b).position(|(x, y)| x != y);
        assert!(
            first.is_none() && a.len() == b.len(),
            "{what}: at {first:?} of {}/{}: {:?} against {:?}",
            a.len(),
            b.len(),
            first.map(|k| &a[k]),
            first.map(|k| &b[k])
        );
    }
}

/// VACUUM, ANALYZE and CREATE INDEX measuring a table too big to model size most rows from
/// their stored bytes (`storage::row::stored_tuple_len`); debug builds check every such size
/// against the decoded row's. Here over each kind of value it reads or leaves to decoding:
/// nulls, booleans, numbers, dates, timestamps, ASCII and other text, varchar, char(n),
/// numeric, a virtual generated column and rows from before an added column.
#[test]
fn measured_sizes_from_stored_rows() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    with_max_versions(300, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE m (i int, b bool, s smallint, l bigint, f real, d float8, dt date, ts timestamp, tz timestamptz, t text, v varchar(20), c char(5), n numeric, g int GENERATED ALWAYS AS (i * 2) VIRTUAL)");
        run(&mut s, "INSERT INTO m (i, b, s, l, f, d, dt, ts, tz, t, v, c, n) SELECT g, g % 2 = 0, g % 100, g * 1000, g / 3.0, g / 7.0, date '2000-01-01' + g, timestamp '2000-01-01' + g * interval '1 hour', timestamptz '2000-01-01 00:00+00' + g * interval '1 minute', CASE WHEN g % 5 = 0 THEN NULL WHEN g % 7 = 0 THEN 'é' || g ELSE repeat('x', g % 200) END, 'v' || g, 'c' || (g % 10), g / 3.0 FROM generate_series(1, 1500) g");
        run(&mut s, "ALTER TABLE m ADD COLUMN extra int DEFAULT 7");
        run(&mut s, "INSERT INTO m (i, t, extra) SELECT g, repeat('y', 300), g FROM generate_series(1501, 1700) g");
        run(&mut s, "CREATE INDEX m_i ON m (i);\nCREATE INDEX m_t ON m (t) INCLUDE (l);\nANALYZE m;\nVACUUM m");
        let pages = rows(&mut s, "SELECT relpages > 0, reltuples FROM pg_class WHERE relname = 'm'");
        assert_eq!(pages, ["[Bool(true), Float4(1700.0)]"]);
        // Only kinds sized from the stored bytes (and nulls), so every row goes that way.
        run(&mut s, "CREATE TABLE m2 (i int, b bool, s smallint, l bigint, f real, d float8, dt date, ts timestamp, tz timestamptz, t text, v varchar(20), g int GENERATED ALWAYS AS (i * 2) VIRTUAL)");
        run(&mut s, "INSERT INTO m2 SELECT g, g % 2 = 0, g % 100, g * 1000, g / 3.0, g / 7.0, date '2000-01-01' + g, timestamp '2000-01-01' + g * interval '1 hour', timestamptz '2000-01-01 00:00+00' + g * interval '1 minute', CASE WHEN g % 5 = 0 THEN NULL ELSE repeat('x', g % 300) END, CASE WHEN g % 3 = 0 THEN NULL ELSE 'v' || g END FROM generate_series(1, 1500) g");
        let sized = pg_engine::storage::row::STORED_SIZES.load(Ordering::Relaxed);
        run(&mut s, "CREATE INDEX m2_i ON m2 (i);\nCREATE UNIQUE INDEX m2_l ON m2 (l) INCLUDE (t);\nANALYZE m2;\nVACUUM m2");
        // (VACUUM measures the rows; the builds take the heap's estimated pages and size only
        // the rows at the table's start, and ANALYZE of a table too big to model samples them.)
        // (Counted in debug builds only.)
        if cfg!(debug_assertions) {
            assert!(pg_engine::storage::row::STORED_SIZES.load(Ordering::Relaxed) >= sized + 1500, "sized from the stored bytes");
        }
        let pages = rows(&mut s, "SELECT relpages > 0, reltuples FROM pg_class WHERE relname = 'm2'");
        assert_eq!(pages, ["[Bool(true), Float4(1500.0)]"]);
    });
}

/// External text and bytea values have a chunk id matching the chunks
/// readable through pg_toast. Compressed inline values and expressions don't.
#[test]
fn toast_chunk_ids_past_the_model() {
    with_max_versions(10, || {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE c(id int, v text, other bytea, n int) WITH (autovacuum_enabled=off);
            INSERT INTO c SELECT i, 'tiny', NULL, 0 FROM generate_series(1,11) i;
            INSERT INTO c SELECT 12, string_agg(md5(i::text),'' ORDER BY i),
                decode(string_agg(md5(i::text),'' ORDER BY i),'hex'), 0 FROM generate_series(1,400) i;
            INSERT INTO c SELECT 13, repeat('x', 12800), NULL, 0");
        s.query("CREATE FUNCTION c_chunks(OUT chunk_id oid, OUT chunk_seq int, OUT len int)
            RETURNS SETOF record LANGUAGE plpgsql AS $$
            BEGIN
              RETURN QUERY EXECUTE format('SELECT chunk_id, chunk_seq, length(chunk_data) FROM %s ORDER BY 2',
                (SELECT reltoastrelid::regclass FROM pg_class WHERE relname = 'c'));
            END $$").unwrap();
        let check = |s: &mut Session, phase: &str| {
            assert_eq!(rows(s, "SELECT id, pg_column_toast_chunk_id(v) IS NOT NULL,
                pg_column_toast_chunk_id(other) IS NOT NULL, pg_column_toast_chunk_id(v || '') IS NULL
                FROM c WHERE id >= 11 ORDER BY id"), [
                "[Int4(11), Bool(false), Bool(false), Bool(true)]",
                "[Int4(12), Bool(true), Bool(true), Bool(true)]",
                "[Int4(13), Bool(false), Bool(false), Bool(true)]"
            ], "{phase}");
            assert_eq!(rows(s, "SELECT sum(len), count(*) FROM c_chunks() GROUP BY chunk_id ORDER BY 1"),
                ["[Int8(6400), Int8(4)]", "[Int8(12800), Int8(7)]"], "{phase}");
            assert_eq!(rows(s, "SELECT pg_column_toast_chunk_id(v) IN (SELECT chunk_id FROM c_chunks())
                FROM c WHERE id=12"), ["[Bool(true)]"], "{phase}");
        };
        check(&mut s, "original");
        let id = "SELECT pg_column_toast_chunk_id(v) FROM c WHERE id=12";
        let saved = rows(&mut s, id);
        run(&mut s, "UPDATE c SET n=123 WHERE id=12");
        assert_eq!(rows(&mut s, id), saved);
        run(&mut s, "ALTER TABLE c ALTER COLUMN n TYPE bigint");
        check(&mut s, "rewritten");
        let rewritten = rows(&mut s, id);
        assert_ne!(rewritten, saved);
        drop(s);
        eng.shutdown();
        let reopened = open(dir.path());
        let mut s = reopened.connect(1, "postgres", "postgres", "t").unwrap();
        check(&mut s, "reopened");
        assert_eq!(rows(&mut s, id), rewritten);

        // Both values fit inline separately. PostgreSQL moves the larger
        // one out, with a different id on each row even for equal bytes.
        run(&mut s, "CREATE TABLE c2(id int, v text STORAGE EXTERNAL, other text STORAGE EXTERNAL);
            INSERT INTO c2 SELECT i, 'tiny', NULL FROM generate_series(1,11) i;
            INSERT INTO c2 SELECT i, repeat('x',1500), repeat('y',1400) FROM generate_series(12,13) i");
        assert_eq!(rows(&mut s, "SELECT count(DISTINCT pg_column_toast_chunk_id(v)),
            count(pg_column_toast_chunk_id(other)) FROM c2"), ["[Int8(2), Int8(0)]"]);
    });
}

/// The TOAST relation's RowExclusiveLock (toast_save_datum / toast_delete_datum) comes with
/// the same statements whether the table is modelled or too big to be: a delete or update
/// of a row with an out-of-line value takes it, one of a row without or keeping the value
/// doesn't.
#[test]
fn toast_locks_past_the_model() {
    let steps = [
        ("delete a small row", "DELETE FROM tt WHERE id = 1"),
        ("delete a row stored out of line", "DELETE FROM tt WHERE id = 1001"),
        ("update keeping the value", "UPDATE tt SET n = n + 1 WHERE id = 1002"),
        ("update replacing the value", "UPDATE tt SET v = 'short' WHERE id = 1003"),
        ("insert a value out of line", "INSERT INTO tt SELECT 2000, 0, string_agg(md5(g::text), '') FROM generate_series(1, 400) g"),
    ];
    let toast_locked = "SELECT count(*) FROM pg_locks WHERE pid = pg_backend_pid() AND mode = 'RowExclusiveLock' \
                        AND relation = (SELECT reltoastrelid FROM pg_class WHERE relname = 'tt')";
    let run_all = |big: bool| -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let go = || {
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            run(&mut s, "CREATE TABLE tt (id int PRIMARY KEY, n int, v text);\n\
                INSERT INTO tt SELECT g, 0, 'small ' || g FROM generate_series(1, 1000) g;\n\
                INSERT INTO tt SELECT 1000 + i, 0, string_agg(md5((i * 1000 + g)::text), '') FROM generate_series(1, 3) i, generate_series(1, 400) g GROUP BY i");
            steps
                .iter()
                .map(|(name, sql)| {
                    run(&mut s, &format!("BEGIN;\n{sql}"));
                    let n = rows(&mut s, toast_locked).join("");
                    run(&mut s, "ROLLBACK");
                    format!("{name}: {n}")
                })
                .collect()
        };
        if big { with_max_versions(500, go) } else { go() }
    };
    let modelled = run_all(false);
    assert_eq!(
        modelled,
        [
            "delete a small row: [Int8(0)]",
            "delete a row stored out of line: [Int8(1)]",
            "update keeping the value: [Int8(0)]",
            "update replacing the value: [Int8(1)]",
            "insert a value out of line: [Int8(1)]",
        ]
    );
    assert_eq!(run_all(true), modelled);
}

/// CREATE INDEX of a table too big to model measures the table and the index in its own
/// pass over the rows (`Ddl::measures_in_build`): the same pages and tuples as measuring
/// them apart (ANALYZE's pass, with nothing written between), for plain, expression,
/// partial, INCLUDE and unique indexes.
#[test]
fn index_build_measures_as_analyze() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    with_max_versions(400, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE ib (id int NOT NULL, a int, t text, pad text);
             INSERT INTO ib SELECT g, g % 61, CASE WHEN g % 9 = 0 THEN NULL ELSE repeat('k', g % 40) END, repeat('p', g % 90) FROM generate_series(1, 4000) g");
        let indexes = [
            "CREATE INDEX ib_a ON ib (a)",
            "CREATE INDEX ib_t ON ib (t) INCLUDE (a)",
            "CREATE INDEX ib_e ON ib ((a * 2 + 1), lower(t))",
            "CREATE INDEX ib_p ON ib (id) WHERE a < 20",
            "CREATE UNIQUE INDEX ib_id ON ib (id DESC)",
        ];
        let stats = "SELECT relname, relpages, reltuples FROM pg_class WHERE relname LIKE 'ib%' ORDER BY relname";
        for ix in indexes {
            run(&mut s, ix);
            let built = rows(&mut s, stats);
            run(&mut s, "ANALYZE ib");
            assert_eq!(rows(&mut s, stats), built, "{ix}");
        }
        // A duplicate found by the build's pass still fails it.
        let e = s.query("CREATE UNIQUE INDEX ib_dup ON ib (a)").unwrap_err();
        assert!(format!("{e:?}").contains("is duplicated"), "{e:?}");
    });
}

/// BRIN and GIN builds of a table too big to model measure the index as their access method
/// lays it out (`am_measure`): PostgreSQL 18.6's relpages (and pg_relation_size) for the same
/// table, after the build and after a VACUUM (whose kept measure the next build reads); built
/// in parallel too (`parbuild::measure_am_parallel`; PostgreSQL's parallel builds of this table,
/// with min_parallel_table_scan_size 0, give the same pages), first and after the VACUUM.
#[test]
fn brin_gin_builds_measure_as_postgres() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    with_max_versions(400, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE am (id int NOT NULL, ts timestamptz, t text, tags int[], doc tsvector, j jsonb);
             INSERT INTO am SELECT g, timestamptz '2026-01-01' + g * interval '1 min', CASE WHEN g % 11 = 0 THEN NULL ELSE md5(g::text) END,
               ARRAY[g % 50, g % 300, 1000 + g % 3], to_tsvector('simple', 'w' || (g % 700) || ' x' || (g % 9) || ' common'),
               jsonb_build_object('u', g % 400, 'k', 'k' || (g % 5)) FROM generate_series(1, 4000) g");
        let build = "CREATE INDEX am_b ON am USING brin (ts) WITH (pages_per_range = 1);
             CREATE INDEX am_bt ON am USING brin (t, id) WITH (pages_per_range = 2);
             CREATE INDEX am_g ON am USING gin (tags);
             CREATE INDEX am_d ON am USING gin (doc);
             CREATE INDEX am_j ON am USING gin (j);
             CREATE INDEX am_jp ON am USING gin (j jsonb_path_ops)";
        let stats = "SELECT string_agg(relname || ' ' || relpages, ', ' ORDER BY relname) FROM pg_class WHERE relname LIKE 'am%' AND relpages = pg_relation_size(oid) / 8192";
        let want = [r#"[Text("am 91, am_b 3, am_bt 3, am_d 11, am_g 8, am_j 10, am_jp 8")]"#];
        let drop = "DROP INDEX am_b, am_bt, am_g, am_d, am_j, am_jp";
        // (Workers for a table this small, two as PostgreSQL's 256 MB allows; am_bt's text
        // summaries are measured serially.)
        let parallel = |s: &mut Session| {
            run(s, "SET min_parallel_table_scan_size = 0;\nSET maintenance_work_mem = '256MB'");
            let before = pg_engine::exec::parscan::index_builds();
            run(s, build);
            assert!(pg_engine::exec::parscan::index_builds() - before >= 5, "parallel builds");
            assert_eq!(rows(s, stats), want);
            run(s, &format!("{drop};\nRESET min_parallel_table_scan_size;\nRESET maintenance_work_mem"));
        };
        parallel(&mut s);
        run(&mut s, build);
        assert_eq!(rows(&mut s, stats), want);
        run(&mut s, &format!("{drop};\nVACUUM am"));
        run(&mut s, build);
        assert_eq!(rows(&mut s, stats), want);
        run(&mut s, drop);
        parallel(&mut s);
    });
}

/// A DELETE's index entries go in together at its end (`Txn::defer_entry_delete`): within
/// its transaction, index scans, index-only scans from the entries, unique keys inserted
/// again and savepoints see what deleting them one at a time gives; so do DELETEs of rows
/// their transaction wrote itself.
#[test]
fn deferred_entry_deletes() {
    let dir = tempfile::tempdir().unwrap();
    // (A 1 MB buffer: a DELETE of more than 16 kB of keys writes them as runs.)
    let eng = with_txn_spill_bytes(1 << 20, || open(dir.path()));
    let runs = || pg_engine::txn::DELETE_RUNS.load(Ordering::Relaxed);
    with_max_versions(500, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE dd (id int PRIMARY KEY, a int, t text);
             CREATE INDEX dd_a ON dd (a);
             INSERT INTO dd SELECT g, g % 50, 'v' || g FROM generate_series(1, 3000) g;
             VACUUM ANALYZE dd");
        let queries = ["SELECT count(*) FROM dd", "SELECT a, count(*) FROM dd WHERE a < 10 GROUP BY a ORDER BY a"];
        run(&mut s, "BEGIN;\nDELETE FROM dd WHERE a % 3 = 0;\nINSERT INTO dd VALUES (3, 3, 'again'), (6, 6, 'again')");
        // (By rows, the count is a parallel scan's: its chunks' bounds once let rows the
        // transaction deleted come back, `scan::keyed_cuts`.)
        let started = pg_engine::exec::parscan::started();
        same_both_ways(&mut s, &queries);
        assert!(pg_engine::exec::parscan::started() > started, "a parallel scan");
        same_inline(&mut s, queries[1]);
        run(&mut s, "SET enable_seqscan = off;\nSET enable_bitmapscan = off");
        assert_eq!(rows(&mut s, "SELECT id, t FROM dd WHERE a = 6 ORDER BY id"), ["[Int4(6), Text(\"again\")]"]);
        run(&mut s, "SAVEPOINT p;\nDELETE FROM dd WHERE a = 1;\nROLLBACK TO p;\nDELETE FROM dd WHERE a = 2");
        assert_eq!(rows(&mut s, "SELECT count(*) FROM dd WHERE a IN (1, 2)"), ["[Int8(60)]"]);
        run(&mut s, "RESET enable_seqscan;\nRESET enable_bitmapscan;\nCOMMIT");
        same_both_ways(&mut s, &queries);
        run(&mut s, "BEGIN;\nINSERT INTO dd SELECT g, g % 50, 'n' FROM generate_series(10001, 12000) g;\nDELETE FROM dd WHERE id > 10000 AND a < 25;\nCOMMIT");
        same_both_ways(&mut s, &queries);
        same_inline(&mut s, queries[1]);
        let e = s.query("INSERT INTO dd VALUES (10030, 0, 'dup')").unwrap_err();
        assert!(format!("{e:?}").contains("duplicate key"), "{e:?}");
        run(&mut s, "INSERT INTO dd VALUES (10001, 0, 'ok')");
        run(&mut s, "UPDATE dd SET t = (SELECT string_agg(md5(g::text), '') FROM generate_series(1, 400) g) WHERE id = 7");
        // A cursor declared just before a DELETE whose rows and entries go in as runs reads
        // what its snapshot saw, through the index too; the statements after see them gone.
        run(&mut s, "SET enable_seqscan = off;\nSET enable_bitmapscan = off;\nBEGIN");
        let want = rows(&mut s, "SELECT count(*), sum(id) FROM dd WHERE a = 7");
        let want2 = rows(&mut s, "SELECT id, md5(t) FROM dd WHERE a = 7 ORDER BY id");
        assert!(want2.len() > 10);
        run(&mut s, "DECLARE c CURSOR FOR SELECT count(*), sum(id) FROM dd WHERE a = 7;\nDECLARE c2 CURSOR FOR SELECT id, md5(t) FROM dd WHERE a = 7 ORDER BY id");
        let before = runs();
        run(&mut s, "DELETE FROM dd WHERE a >= 0");
        assert!(runs() > before, "the deletes went in as runs");
        assert_eq!(rows(&mut s, "FETCH ALL FROM c"), want);
        assert_eq!(rows(&mut s, "FETCH ALL FROM c2"), want2);
        assert_eq!(rows(&mut s, "SELECT count(*) FROM dd WHERE a = 7"), ["[Int8(0)]"]);
        run(&mut s, "COMMIT;\nRESET enable_seqscan;\nRESET enable_bitmapscan");
        assert_eq!(rows(&mut s, "SELECT count(*) FROM dd"), ["[Int8(0)]"]);
    });
}

/// VACUUM of a big table nothing changed since its last measure takes that measure again
/// (`txn::unchanged`) instead of reading the rows: VACUUM's own, or a COPY's into a table its
/// transaction TRUNCATEd (measured as it went in). The pg_class numbers are a full read's: a
/// table loaded the same way without the TRUNCATE is read, and gives the same.
#[test]
fn vacuum_skips_unchanged_tables() {
    use pg_engine::txn::unchanged::skips as skipped;
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    with_max_versions(500, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        let data: String = (1..=6000).map(|i| format!("{i}\t{}\n", "x".repeat(i % 70))).collect();
        run(&mut s, "CREATE TABLE vu_a (id int, t text);\nCREATE TABLE vu_b (id int, t text)");
        let load = |s: &mut Session, t: &str, truncate: bool| -> String {
            run(s, if truncate { "BEGIN;\nTRUNCATE vu_a" } else { "BEGIN" });
            let x = rows(s, "SELECT pg_current_xact_id()::text")[0].clone();
            s.query_copy(&format!("COPY {t} FROM STDIN"), data.as_bytes()).unwrap();
            run(s, "COMMIT");
            x.trim_start_matches("[Text(\"").trim_end_matches("\")]").to_string()
        };
        let (xa, xb) = (load(&mut s, "vu_a", true), load(&mut s, "vu_b", false));
        let stats = |s: &mut Session, t: &str, x: &str| {
            rows(s, &format!("SELECT relpages, reltuples, relallvisible, relfrozenxid::text = '{x}' FROM pg_class WHERE relname = '{t}'"))
        };
        let skips = |n| assert_eq!(skipped(), n);
        let base = skipped();
        run(&mut s, "VACUUM vu_a");
        skips(base + 1);
        run(&mut s, "VACUUM vu_b");
        skips(base + 1);
        let a = stats(&mut s, "vu_a", &xa);
        assert_eq!(a, stats(&mut s, "vu_b", &xb));
        assert!(a[0].ends_with("Bool(true)]"), "{a:?}");
        // Again: both skip, with the same numbers; an index changes no row.
        run(&mut s, "CREATE INDEX vu_b_id ON vu_b (id);\nVACUUM vu_a;\nVACUUM vu_b");
        skips(base + 3);
        assert_eq!(stats(&mut s, "vu_a", &xa), a);
        assert_eq!(stats(&mut s, "vu_b", &xb), a);
        // A change to the rows: read again, then kept again.
        run(&mut s, "UPDATE vu_b SET t = t || 'y' WHERE id % 7 = 0;\nDELETE FROM vu_a WHERE id % 5 = 0;\nVACUUM vu_a;\nVACUUM vu_b");
        skips(base + 3);
        let (a2, b2) = (stats(&mut s, "vu_a", &xa), stats(&mut s, "vu_b", &xb));
        run(&mut s, "VACUUM vu_a;\nVACUUM vu_b");
        skips(base + 5);
        assert_eq!((stats(&mut s, "vu_a", &xa), stats(&mut s, "vu_b", &xb)), (a2, b2));
        // A second COPY in the TRUNCATE's transaction, or a write after the load in it: read.
        run(&mut s, "BEGIN;\nTRUNCATE vu_a");
        s.query_copy("COPY vu_a FROM STDIN", data.as_bytes()).unwrap();
        run(&mut s, "INSERT INTO vu_a VALUES (0, 'z');\nCOMMIT;\nVACUUM vu_a");
        skips(base + 5);
        assert_eq!(rows(&mut s, "SELECT reltuples FROM pg_class WHERE relname = 'vu_a'"), ["[Float4(6001.0)]"]);
    });
}

/// A reload past the model limit must recover the previous layout on
/// rollback, whether the old heap was modelled or estimated.
#[test]
fn truncate_reload_rollback_layout() {
    with_max_versions(500, || {
        for (old, blocks) in [(100, 2), (7000, 108)] {
            let dir = tempfile::tempdir().unwrap();
            let check = |s: &mut Session| {
                run(s, "VACUUM dst");
                let r = rows(s, "SELECT relpages, reltuples, relallvisible, pg_relation_size('dst'), (SELECT count(*) FROM dst)
                    FROM pg_class WHERE relname = 'dst'");
                assert_eq!(r, [format!("[Int4({blocks}), Float4({old}.0), Int4({blocks}), Int8({}), Int8({old})]", blocks * 8192)]);
            };
            let e = open(dir.path());
            let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
            run(&mut s, &format!("CREATE TABLE dst(i int NOT NULL, pad text) WITH (autovacuum_enabled=off);
                CREATE TABLE other(i int);
                INSERT INTO dst SELECT i,repeat('p',90) FROM generate_series(1,{old}) i"));
            check(&mut s);
            run(&mut s, "BEGIN;
                TRUNCATE dst;
                INSERT INTO dst SELECT i,repeat('p',90) FROM generate_series(1,12000) i");
            // Another writer must not make the new file's estimate durable.
            run(&mut e.connect(2, "postgres", "postgres", "t").unwrap(), "INSERT INTO other VALUES (1)");
            run(&mut s, "ROLLBACK");
            check(&mut s);
            drop(s);
            e.shutdown();
            let e = open(dir.path());
            let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
            // The first use after reopen may need to recover a cold estimate.
            run(&mut s, "BEGIN;
                SAVEPOINT p;
                TRUNCATE dst;
                INSERT INTO dst SELECT i,repeat('p',90) FROM generate_series(1,12000) i;
                ROLLBACK TO p;
                COMMIT");
            check(&mut s);
        }
    });
}

/// PostgreSQL 18.6 keeps 170 pages with TRUNCATE FALSE, then removes all
/// of them. The next insert takes the first line pointer of page zero.
#[test]
fn vacuum_failed_load_removes_empty_tail() {
    with_max_versions(500, || {
        let dir = tempfile::tempdir().unwrap();
        let e = open(dir.path());
        let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE dst(i int NOT NULL, pad text) WITH (autovacuum_enabled=off);
            TRUNCATE dst");
        let err = s.query("INSERT INTO dst SELECT nullif(i,11000),repeat('p',90) FROM generate_series(1,12000) i").unwrap_err();
        assert_eq!(err.code, "23502");
        let stats = "SELECT relpages, reltuples, relallvisible, pg_relation_size('dst') FROM pg_class WHERE relname = 'dst'";
        let kept = ["[Int4(170), Float4(0.0), Int4(170), Int8(1392640)]"];
        run(&mut s, "VACUUM (TRUNCATE false) dst");
        assert_eq!(rows(&mut s, stats), kept);
        let mut reader = e.connect(2, "postgres", "postgres", "t").unwrap();
        run(&mut reader, "BEGIN;\nLOCK TABLE dst IN ACCESS SHARE MODE");
        run(&mut s, "VACUUM dst");
        assert_eq!(rows(&mut s, stats), kept);
        run(&mut reader, "COMMIT");
        run(&mut s, "VACUUM dst");
        assert_eq!(rows(&mut s, stats), ["[Int4(0), Float4(0.0), Int4(0), Int8(0)]"]);
        drop(reader);
        drop(s);
        e.shutdown();
        let e = open(dir.path());
        let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
        assert_eq!(rows(&mut s, "INSERT INTO dst VALUES (1,'x') RETURNING ctid"), ["[Tid(0, 1)]"]);
        assert_eq!(rows(&mut s, "SELECT ctid FROM dst"), ["[Tid(0, 1)]"]);
    });
}

/// Reload a truncated heap with staged rows, crossing the model limit and
/// falling back to an ordinary insert for a long value between batches.
/// VACUUM can skip this heap and must agree with reading an identical one.
#[test]
fn vacuum_after_staged_reload() {
    use pg_engine::txn::unchanged::skips;
    let dir = tempfile::tempdir().unwrap();
    let eng = with_txn_spill_bytes(64 << 10, || open(dir.path()));
    with_max_versions(500, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE src(i int, pad text, n bigint);
            CREATE TABLE dst(LIKE src);
            BEGIN;
            TRUNCATE dst");
        let before = pg_engine::exec::dml::stored_inserts();
        run(&mut s, "INSERT INTO dst SELECT i, CASE WHEN i = 6100 THEN repeat('x', 500) ELSE repeat('p', i % 91) END,
            CASE WHEN i % 3 <> 0 THEN i::bigint END FROM generate_series(1,12000) i");
        assert_eq!(pg_engine::exec::dml::stored_inserts() - before, 11999);
        run(&mut s, "INSERT INTO src SELECT * FROM dst;
            COMMIT");
        let n = skips();
        run(&mut s, "VACUUM src");
        assert_eq!(skips(), n);
        run(&mut s, "VACUUM dst");
        assert_eq!(skips(), n + 1);
        let stats = |s: &mut Session, t| rows(s, &format!(
            "SELECT relpages, reltuples, relallvisible, relfrozenxid FROM pg_class WHERE relname = '{t}'"
        ));
        assert_eq!(stats(&mut s, "dst"), stats(&mut s, "src"));
    });
}

/// VACUUM of a modelled table nothing changed in since the last reads no row for its frozen
/// xid: it takes the xmins that read kept (`txn::unchanged`), and gives the same relfrozenxid.
#[test]
fn vacuum_keeps_xmins_of_unchanged_tables() {
    use pg_engine::txn::unchanged::XMIN_SKIPS;
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, "CREATE TABLE vx (id int, t text);\nINSERT INTO vx SELECT g, 'v' || g FROM generate_series(1, 3000) g");
    let q = "SELECT relfrozenxid::text, (SELECT relfrozenxid::text FROM pg_class WHERE oid = c.reltoastrelid) FROM pg_class c WHERE relname = 'vx'";
    let n = || XMIN_SKIPS.load(Ordering::Relaxed);
    // (Other tests' VACUUMs count too: only increases are checked.)
    run(&mut s, "VACUUM vx");
    let first = rows(&mut s, q);
    let base = n();
    run(&mut s, "VACUUM vx");
    assert!(n() > base);
    assert_eq!(rows(&mut s, q), first);
    run(&mut s, "UPDATE vx SET t = t || 'x' WHERE id % 10 = 0;\nVACUUM vx");
    let third = rows(&mut s, q);
    let base = n();
    run(&mut s, "VACUUM vx");
    assert!(n() > base);
    assert_eq!(rows(&mut s, q), third);

    // PG 18.6: a TOAST-only pass must reach the first out-of-line
    // value even when there are several batches of small rows first.
    run(&mut s, "INSERT INTO vx SELECT 3001, string_agg(md5(i::text), '') FROM generate_series(1,400) i;\n\
                 INSERT INTO vx VALUES (3002, 'tail');\n\
                 VACUUM (PROCESS_MAIN false) vx");
    let toast = "SELECT c.relfrozenxid = (SELECT xmin FROM vx WHERE id = 3001) FROM pg_class c WHERE c.oid = (SELECT reltoastrelid FROM pg_class WHERE relname = 'vx')";
    assert_eq!(rows(&mut s, toast), ["[Bool(true)]"]);
}

/// A modelled table keeps its pages across a restart (`heapsim::restored`: each row back at
/// the TID it was stored with): the planner's page counts and pg_relation_size are what they
/// were, with rows deleted from the middle of it.
#[test]
fn heap_pages_kept_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let queries = [
        "SELECT pg_relation_size('hp')",
        "EXPLAIN SELECT * FROM hp WHERE a > 3",
        "SELECT relpages FROM pg_class WHERE relname = 'hp'",
    ];
    let before: Vec<Vec<String>> = {
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE hp (id int, a int, t text);
             INSERT INTO hp SELECT g, g % 7, repeat('x', 40 + g % 60) FROM generate_series(1, 3000) g;
             DELETE FROM hp WHERE id BETWEEN 500 AND 1500 AND id % 3 <> 0;
             UPDATE hp SET t = t || 'y' WHERE id % 11 = 0;
             VACUUM hp");
        let r = queries.iter().map(|q| rows(&mut s, q)).collect();
        drop(s);
        eng.shutdown();
        r
    };
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    for (q, b) in queries.iter().zip(&before) {
        assert_eq!(&rows(&mut s, q), b, "{q}");
    }
}

/// A table too big to model that was never measured keeps its estimated size across a
/// restart (`sizing::persist_estimates`): its first plan after one needn't read it whole.
#[test]
fn estimate_kept_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    let explain = "EXPLAIN SELECT * FROM est WHERE a = 1";
    let (before, size) = {
        let eng = open(dir.path());
        let r = with_max_versions(500, || {
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            run(&mut s, "CREATE TABLE est (id int, a int, t text)");
            let data: String = (1..=3000).map(|i| format!("{i}\t{}\tsome text {i}\n", i % 37)).collect();
            s.query_copy("COPY est FROM STDIN", data.as_bytes()).unwrap();
            run(&mut s, "INSERT INTO est SELECT g, 1, 'more' FROM generate_series(1, 200) g");
            (rows(&mut s, explain), rows(&mut s, "SELECT pg_relation_size('est')"))
        });
        eng.shutdown();
        r
    };
    let eng = open(dir.path());
    with_max_versions(500, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        assert_eq!(rows(&mut s, explain), before);
        assert_eq!(rows(&mut s, "SELECT pg_relation_size('est')"), size);
    });
}

/// The bulk script's history (an UPDATE of half the rows, a DELETE of a quarter, VACUUM) on
/// a table too big to model: its btrees grow as PostgreSQL's (`sizing::btest`), the new
/// versions are placed where PostgreSQL puts them, and a serial scan returns the rows in its
/// heap order (a float sum's order). Expected values recorded from PostgreSQL 18.6. The same
/// after a restart and after a crash (`sizing::estkeep`), and a later UPDATE places its
/// versions alike after either.
#[test]
fn sizes_and_heap_order_past_the_model() {
    let dir = tempfile::tempdir().unwrap();
    let dropped = tempfile::tempdir().unwrap();
    let (after, dropped_after) = with_max_versions(2000, || {
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        past_model_history(&mut s);
        past_model_checks(&mut s, "before a restart");
        drop(s);
        eng.shutdown();
        // (A copy reopened without the pages record its close kept, as a crash leaves none.)
        copy_dir(dir.path(), dropped.path());
        let dropped_after = kept::with_kept_pages_dropped(|| {
            let eng = open(dropped.path());
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            let r = past_model_update(&mut s);
            drop(s);
            eng.shutdown();
            r
        });
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        past_model_checks(&mut s, "after a restart");
        let after = past_model_update(&mut s);
        ordered_aggregates_as_serial(&mut s, "after a restart and an UPDATE");
        drop(s);
        eng.shutdown();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        assert_eq!(past_model_state(&mut s), after, "after an UPDATE and a restart");
        drop(s);
        eng.shutdown();
        (after, dropped_after)
    });
    // A clean restart keeps the pages updates changed (`estpages`): the UPDATE after it places
    // its versions as on an engine that never restarted.
    let never = with_max_versions(2000, || {
        let d = tempfile::tempdir().unwrap();
        let eng = open(d.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        past_model_history(&mut s);
        past_model_checks(&mut s, "never restarted");
        let r = past_model_update(&mut s);
        drop(s);
        eng.shutdown();
        r
    });
    assert_eq!(after, never, "an UPDATE after a clean restart and without one");
    let tmp = tempfile::tempdir().unwrap();
    let st = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "past_model_crash_child", "--nocapture", "--test-threads=1"])
        .env("PAST_MODEL_CRASH_DIR", tmp.path())
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(!st.success(), "the child wasn't killed");
    with_max_versions(2000, || {
        let eng = open(tmp.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        past_model_checks(&mut s, "after a crash");
        ordered_aggregates_as_serial(&mut s, "after a crash");
        // (A crash leaves no pages record: as a clean restart without it, everything else
        // restored alike; HANDOFF "Tables past the model: the pages updates changed kept".)
        assert_eq!(past_model_update(&mut s), dropped_after, "an UPDATE after a crash");
        ordered_aggregates_as_serial(&mut s, "after a crash and an UPDATE");
        drop(s);
        eng.shutdown();
    });
}

/// Aggregations that see their rows' order (a float sum, a hashed grouping's groups) with
/// workers off: whichever way the scan takes (its chunks with the rows out of place moved to
/// their places, `ScanNode::est_displaced`, or the heap-order stream, with or without that
/// pass's ranks), the serial path's rows, row for row. After a crash the estimate's places
/// are those its records restored: a row the estimate can't place makes the scan read as
/// stored, never by ranks short of a row.
fn ordered_aggregates_as_serial(s: &mut Session, when: &str) {
    run(s, "SET max_parallel_workers_per_gather = 0");
    for q in ["SELECT sum(c), count(*) FROM t", "SELECT a % 100, count(*), sum(c) FROM t GROUP BY 1", "SELECT a, max(id), sum(c) FROM t GROUP BY a"] {
        let serial = pg_engine::exec::parscan::without_serial_inline(|| rows(s, q));
        assert_eq!(rows(s, q), serial, "{q} {when}");
    }
    run(s, "RESET max_parallel_workers_per_gather");
}

/// `sizing::estimated_ranks` ranks a batch's rows as `estimated_rank` ranks them one at a
/// time, the state between rows as it leaves it: over a table that crossed the model's size
/// (its first rows written with their TIDs, the rest placed by the estimate, some updated),
/// in storage order and with rows that have a TID put among those that don't (each ends the
/// run of estimated places before it), in batches that end inside a hold of the lock. At a
/// row the estimate has no place for it says so, with the ranks of the rows before it and
/// nothing for that row or any after.
#[test]
fn a_batchs_ranks_are_its_rows_ranks() {
    use pg_engine::exec::scan::stored_tid;
    use pg_engine::exec::sizing::{estimated_rank, estimated_ranks};
    use pg_engine::storage::batch::RowBatch;
    use pg_engine::storage::keys;
    let dir = tempfile::tempdir().unwrap();
    with_max_versions(2000, || {
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE m (id int, c float8) WITH (autovacuum_enabled = off)");
        run(&mut s, "INSERT INTO m SELECT i, i / 7.0 FROM generate_series(1, 1500) i");
        run(&mut s, "INSERT INTO m SELECT i, i / 7.0 FROM generate_series(1501, 9000) i");
        run(&mut s, "UPDATE m SET c = c + 1 WHERE id % 500 = 3");
        let oid = table_oid(&mut s, "m");
        let db = s.state.db.clone();
        let cat = db.catalog();
        let t = cat.table(oid).unwrap().clone();
        let mut prefix = Vec::new();
        keys::put_u32(&mut prefix, oid);
        let store = db.store.clone();
        let all: Vec<_> = store
            .scan_raw(&prefix, &keys::prefix_end(&prefix), store.visible_ts())
            .map(|r| r.unwrap())
            .filter(|(k, _)| keys::rowid_of(k).is_some())
            .collect();
        assert_eq!(all.len(), 9000);
        let (with_tid, placed): (Vec<_>, Vec<_>) = all.iter().cloned().partition(|(_, v)| stored_tid(v).is_some());
        assert!(with_tid.len() > 1000 && placed.len() > 7000, "{} rows with a TID, {} without", with_tid.len(), placed.len());
        // (Rows with a TID among the placed ones, every third.)
        let mut mixed = Vec::new();
        for (i, r) in placed.iter().enumerate() {
            mixed.push(r.clone());
            if i % 3 == 0 {
                mixed.push(with_tid[i % with_tid.len()].clone());
            }
        }
        for (what, rows) in [("in storage order", &all), ("rows with a TID among the others", &mixed)] {
            let mut last = None;
            let one: Vec<u64> = rows.iter().map(|(k, v)| estimated_rank(&t, k, v, &mut last, &db).expect("a place for every row")).collect();
            let (mut last_b, mut ranks) = (None, Vec::new());
            for part in rows.chunks(700) {
                let mut b = RowBatch::default();
                for (k, v) in part {
                    b.push_in(k, v, 0, v.len());
                }
                assert!(estimated_ranks(&t, &b, &mut last_b, &db, &mut ranks), "{what}");
            }
            assert_eq!(ranks, one, "{what}");
            assert_eq!(last_b, last, "{what}: the state after the last row");
        }
        // (A key before the table's first row: no place.)
        let low = keys::index_prefix(oid, 0);
        assert_eq!(estimated_rank(&t, &low, &placed[0].1, &mut None, &db), None);
        let mut b = RowBatch::default();
        for (k, v) in [(&placed[0].0, &placed[0].1), (&placed[1].0, &placed[1].1), (&low, &placed[2].1), (&placed[3].0, &placed[3].1)] {
            b.push_in(k, v, 0, v.len());
        }
        let mut ranks = Vec::new();
        assert!(!estimated_ranks(&t, &b, &mut None, &db, &mut ranks), "a row without a place");
        assert_eq!(ranks.len(), 2, "the ranks of the rows before it, none for it or after");
        drop(s);
        eng.shutdown();
    });
}

/// A copy of a closed engine's directory `from` into `to`.
fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dest = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            std::fs::create_dir_all(&dest).unwrap();
            copy_dir(&e.path(), &dest);
        } else {
            std::fs::copy(e.path(), dest).unwrap();
        }
    }
}

/// `sizes_and_heap_order_past_the_model`'s crash: the history committed, then `kill -9`.
#[test]
fn past_model_crash_child() {
    let Ok(dir) = std::env::var("PAST_MODEL_CRASH_DIR") else {
        return;
    };
    with_max_versions(2000, || {
        let eng = Engine::open(EngineOptions { sync: true, ..options(std::path::Path::new(&dir)) }).unwrap();
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        past_model_history(&mut s);
        let me = std::process::id().to_string();
        std::process::Command::new("kill").args(["-9", &me]).status().unwrap();
        unreachable!("still alive after SIGKILL");
    });
}

/// (The heap's and t_a's pages exactly; t_id's within a page of PostgreSQL's 167: the
/// summary estimates where its leaves split.)
const PAST_MODEL_SIZES: &str = "SELECT concat_ws(' ', pg_relation_size('t') / 8192, pg_relation_size('t_a') / 8192, abs(pg_relation_size('t_id') / 8192 - 167) <= 1)";

fn past_model_history(s: &mut Session) {
    run(s, "CREATE TABLE t (id int NOT NULL, a int NOT NULL, b text, c float8) WITH (autovacuum_enabled = off);
         INSERT INTO t SELECT g, g * 7919 % 3000, 'some text value ' || g, g / 7.0 FROM generate_series(1, 30000) g;
         CREATE INDEX t_a ON t (a);
         CREATE UNIQUE INDEX t_id ON t (id);
         UPDATE t SET c = c + 1 WHERE id % 2 = 0");
    assert_eq!(rows(s, PAST_MODEL_SIZES).join("\n"), r#"[Text("375 71 t")]"#);
    run(s, "DELETE FROM t WHERE id % 4 = 1;\nVACUUM t");
}

fn past_model_checks(s: &mut Session, when: &str) {
    let mut one = |q: &str| rows(s, q).join("\n");
    assert_eq!(one(PAST_MODEL_SIZES), r#"[Text("375 71 t")]"#, "{when}");
    assert_eq!(
        one("SELECT string_agg(concat_ws(' ', relname, CASE WHEN relname = 't_id' THEN abs(relpages - 167) <= 1 ELSE relpages > 0 END, relpages * (relname <> 't_id')::int, reltuples, relallvisible), ', ' ORDER BY relname) FROM pg_class WHERE relname IN ('t', 't_a', 't_id')"),
        r#"[Text("t t 375 22500 375, t_a t 71 22500 0, t_id t 0 22500 0")]"#,
        "{when}"
    );
    one("SET max_parallel_workers_per_gather = 0");
    assert_eq!(one("SELECT sum(c)::text || ' ' || avg(c)::text FROM t"), r#"[Text("48232500 2143.6666666666665")]"#, "{when}");
    assert_eq!(one("SELECT string_agg(id::text, ',') FROM (SELECT id FROM t LIMIT 6) s"), r#"[Text("3,7,11,15,19,23")]"#, "{when}");
    assert_eq!(one("SELECT md5(string_agg(id::text, ',')) FROM t"), r#"[Text("dac6087b4c96233c6601d1779252870e")]"#, "{when}");
    assert_eq!(one("EXPLAIN (COSTS OFF) SELECT count(*) FROM t"), "[Text(\"Aggregate\")]\n[Text(\"  ->  Seq Scan on t\")]", "{when}");
}

/// An UPDATE after the history (into the space VACUUM freed and past it), and the state it
/// leaves (`past_model_state`).
fn past_model_update(s: &mut Session) -> String {
    run(s, "UPDATE t SET c = c + 0.5 WHERE id % 3 = 0");
    past_model_state(s)
}

/// The table's sizes, serial row order and float sum.
fn past_model_state(s: &mut Session) -> String {
    run(s, "SET max_parallel_workers_per_gather = 0");
    let q = format!("SELECT concat_ws(' ', ({PAST_MODEL_SIZES}), pg_relation_size('t_id') / 8192, (SELECT md5(string_agg(id::text, ',')) FROM t), (SELECT sum(c) FROM t))");
    rows(s, &q).join("\n")
}

/// One-row UPDATEs after the history, each a commit: past the model, change records after
/// the table's full one (`sizing::estkeep`), none folded; a modelled table beside it.
fn change_records_history(s: &mut Session) {
    past_model_history(s);
    // (Without autovacuum: past its first minute a loaded run's child had m analyzed before it was killed.)
    run(s, "CREATE TABLE m (id int PRIMARY KEY, b text) WITH (autovacuum_enabled = off);
         INSERT INTO m SELECT g, 'row ' || g FROM generate_series(1, 1000) g");
    for i in 0..120 {
        // (40 rows three times each: a version placed again after one placed before.)
        run(s, &format!("UPDATE t SET b = b || repeat('z', 150) WHERE id = {}", 2 + (i % 40) * 241 % 29_000));
        if i % 3 == 0 {
            run(s, &format!("UPDATE m SET b = b || repeat('y', 300) WHERE id = {}", 1 + i * 7));
        }
    }
}

fn table_oid(s: &mut Session, name: &str) -> u32 {
    match s.query(&format!("SELECT '{name}'::regclass::oid")).unwrap()[0].rows[0][0] {
        pg_engine::types::Value::Oid(oid) => oid,
        ref v => panic!("{v:?}"),
    }
}

/// An UPDATE of rows that outgrow their pages, past the model: where its versions go follows
/// the estimate's fill, room and tail page (what a change record applied twice would move).
fn change_records_update(s: &mut Session) -> String {
    run(s, "UPDATE t SET b = b || repeat('w', 120) WHERE id % 97 = 0");
    rows(s, "SELECT concat_ws(' ', pg_relation_size('t'), pg_relation_size('t_a'), pg_relation_size('t_id'), (SELECT md5(string_agg(id::text, ',')) FROM t), (SELECT sum(c) FROM t))").join("\n")
}

/// What the estimates give: sizes, pg_class, plans' row counts, a serial scan's order and
/// float sum; then pg_stat's counts.
fn change_records_state(s: &mut Session) -> Vec<String> {
    // (The session's counts reported, however recent its last report.)
    run(s, "SELECT pg_stat_force_next_flush();\nSET max_parallel_workers_per_gather = 0");
    [
        "SELECT pg_relation_size('t'), pg_relation_size('t_a'), pg_relation_size('t_id'), pg_relation_size('m'), pg_relation_size('m_pkey')",
        "SELECT string_agg(concat_ws(' ', relname, relpages, reltuples), ', ' ORDER BY relname) FROM pg_class WHERE relname IN ('t', 't_a', 't_id', 'm', 'm_pkey')",
        "EXPLAIN SELECT * FROM t WHERE a < 100",
        "EXPLAIN SELECT * FROM t",
        "EXPLAIN SELECT * FROM m",
        "SELECT md5(string_agg(id::text, ',')), sum(c) FROM t",
        "SELECT md5(string_agg(id::text, ',')) FROM m",
        "SELECT string_agg(concat_ws(' ', relname, n_live_tup, n_dead_tup, n_tup_upd, n_tup_hot_upd), ', ' ORDER BY relname) FROM pg_stat_user_tables",
    ]
    .iter()
    .map(|q| rows(s, q).join("\n"))
    .collect()
}

/// A table past the model, killed with only change records after its estimate's full record:
/// after reopening, its sizes, pg_class, plans, serial order and float sum are those of the
/// same statements run without a crash, and after a clean restart; a modelled table's too.
/// pg_stat's counts are gone after the crash, as PostgreSQL discards them
/// (pgstat_discard_stats), and kept across the restart. (Agent 341: the full record's key was
/// a prefix of the change records', so the store held it after them, `restore` refused the
/// records, and the table was estimated afresh: another serial order and sum.) Then the same
/// with the change records folded every kilobyte (`estkeep::with_fold_after`): each fold's
/// range deletion takes the change records before it, those after the last fold remain.
#[test]
fn change_records_restored_after_a_crash() {
    change_records_case(None);
    change_records_case(Some(1024));
}

fn change_records_case(fold: Option<usize>) {
    let go = |f: &mut dyn FnMut()| match fold {
        Some(n) => estkeep::with_fold_after(n, f),
        None => f(),
    };
    // (Read twice without a restart: the restart's reading is the second, after the first's
    // scans pruned.)
    let (mut live, mut again, mut restarted) = (Vec::new(), Vec::new(), Vec::new());
    let dropped = tempfile::tempdir().unwrap();
    let mut dropped_updated = String::new();
    let (mut kept, mut written_live) = (Vec::new(), None);
    with_max_versions(2000, || {
        go(&mut || {
            let dir = tempfile::tempdir().unwrap();
            let eng = open(dir.path());
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            change_records_history(&mut s);
            let oid = table_oid(&mut s, "t");
            let (held, written) = estkeep::kept_records(&s.state.db, oid);
            // (The full record and the change records since the last fold: none a fold dropped.)
            assert_eq!(Some(held.clone()), written.map(|n| (0..=n).collect()), "records, folds {fold:?}");
            assert!(held.len() > 1, "{held:?}");
            kept = held;
            written_live = written;
            live = change_records_state(&mut s);
            again = change_records_state(&mut s);
            drop(s);
            eng.shutdown();
            // (A copy reopened without the pages record its close kept, as a crash leaves none.)
            copy_dir(dir.path(), dropped.path());
            dropped_updated = kept::with_kept_pages_dropped(|| {
                let eng = open(dropped.path());
                let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
                change_records_state(&mut s);
                let r = change_records_update(&mut s);
                drop(s);
                eng.shutdown();
                r
            });
            let eng = open(dir.path());
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            restarted = change_records_state(&mut s);
            change_records_update(&mut s);
            drop(s);
            eng.shutdown();
        })
    });
    assert_eq!(restarted, again, "after a restart, folds {fold:?}");
    let tmp = tempfile::tempdir().unwrap();
    let st = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "change_records_crash_child", "--nocapture", "--test-threads=1"])
        .env("CHANGE_RECORDS_CRASH_DIR", tmp.path())
        .env("CHANGE_RECORDS_FOLD", fold.map_or(String::new(), |n| n.to_string()))
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(!st.success(), "the child wasn't killed");
    let crashed = with_max_versions(2000, || {
        let eng = open(tmp.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        let oid = table_oid(&mut s, "t");
        assert_eq!(estkeep::kept_records(&s.state.db, oid).0, kept, "records after a crash, folds {fold:?}");
        let state = change_records_state(&mut s);
        // (Restored: every change record since the last fold, none other.)
        assert_eq!(estkeep::kept_records(&s.state.db, oid).1, written_live, "change records restored, folds {fold:?}");
        let r = (state, change_records_update(&mut s));
        drop(s);
        eng.shutdown();
        r
    });
    let (crashed, crashed_updated) = crashed;
    let n = live.len() - 1;
    assert_eq!(crashed[..n], live[..n], "after a crash, folds {fold:?}");
    // (The per-page record of updates past the model, `estpages`, is kept across a clean
    // restart only: a crash's UPDATE is a clean restart's without it.)
    assert_eq!(crashed_updated, dropped_updated, "an UPDATE after a crash and after a restart without the pages record, folds {fold:?}");
    assert_eq!(crashed[n], r#"[Text("m 0 0 0 0, t 0 0 0 0")]"#, "pg_stat after a crash");
}

/// A table created and grown past the model in a transaction still open when another
/// session's commit takes the estimates: it is left for its own commit (not in the
/// catalog that commit publishes), and that commit writes its records (`estkeep::take` sets
/// its shard's bit again).
#[test]
fn an_estimate_left_by_one_commit_is_taken_by_its_own() {
    with_max_versions(2000, || {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let mut a = eng.connect(1, "postgres", "postgres", "t").unwrap();
        let mut b = eng.connect(2, "postgres", "postgres", "t").unwrap();
        run(&mut b, "CREATE TABLE kb (id int NOT NULL, v int) WITH (autovacuum_enabled = off);
             INSERT INTO kb SELECT g, g FROM generate_series(1, 6000) g");
        run(&mut a, "BEGIN; CREATE TABLE ka (id int NOT NULL, v int) WITH (autovacuum_enabled = off);
             INSERT INTO ka SELECT g, g FROM generate_series(1, 6000) g");
        let ka = table_oid(&mut a, "ka");
        run(&mut b, "UPDATE kb SET v = v + 1 WHERE id % 10 = 0");
        assert_eq!(estkeep::kept_records(&b.state.db, ka).1, None, "taken before its table was committed");
        run(&mut a, "COMMIT");
        assert!(estkeep::kept_records(&a.state.db, ka).1.is_some(), "not taken by its own commit");
        drop((a, b));
        eng.shutdown();
    });
}

/// One transaction writing two tables too big to model whose estimates are in different
/// shards (`sizing::Models::of`): its commit writes a change record of each (`estkeep::take`
/// takes every shard whose bit is set, and only those).
#[test]
fn change_records_of_two_tables_in_one_commit() {
    with_max_versions(2000, || {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE ka (id int NOT NULL, v int) WITH (autovacuum_enabled = off);
             CREATE TABLE kb (id int NOT NULL, v int) WITH (autovacuum_enabled = off);
             INSERT INTO ka SELECT g, g FROM generate_series(1, 6000) g;
             INSERT INTO kb SELECT g, g FROM generate_series(1, 6000) g");
        let (a, b) = (table_oid(&mut s, "ka"), table_oid(&mut s, "kb"));
        assert_ne!(a % 64, b % 64, "the tables' estimates in one shard");
        let written = |s: &Session| (estkeep::kept_records(&s.state.db, a).1, estkeep::kept_records(&s.state.db, b).1);
        let before = written(&s);
        assert!(before.0.is_some() && before.1.is_some(), "{before:?}");
        run(&mut s, "BEGIN; UPDATE ka SET v = v + 1 WHERE id % 10 = 0; UPDATE kb SET v = v + 1 WHERE id % 10 = 0; COMMIT");
        assert_eq!(written(&s), (before.0.map(|n| n + 1), before.1.map(|n| n + 1)), "a change record of each");
        drop(s);
        eng.shutdown();
    });
}

/// `change_records_restored_after_a_crash`'s crash: the history committed, then `kill -9`.
#[test]
fn change_records_crash_child() {
    let Ok(dir) = std::env::var("CHANGE_RECORDS_CRASH_DIR") else {
        return;
    };
    let fold = std::env::var("CHANGE_RECORDS_FOLD").ok().and_then(|v| v.parse().ok());
    with_max_versions(2000, || {
        let f = || {
            let eng = Engine::open(EngineOptions { sync: true, ..options(std::path::Path::new(&dir)) }).unwrap();
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            change_records_history(&mut s);
            let me = std::process::id().to_string();
            std::process::Command::new("kill").args(["-9", &me]).status().unwrap();
            unreachable!("still alive after SIGKILL");
        };
        match fold {
            Some(n) => estkeep::with_fold_after(n, f),
            None => f(),
        }
    });
}

#[test]
fn estimate_rebuilt_with_higher_model_limit() {
    let dir = tempfile::tempdir().unwrap();
    let before = {
        let eng = open(dir.path());
        let r = with_max_versions(500, || {
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            run(&mut s, "CREATE TABLE est_upgrade (id int PRIMARY KEY, k int);
                 INSERT INTO est_upgrade SELECT g, g % 17 FROM generate_series(1, 1200) g;
                 CREATE INDEX est_upgrade_k ON est_upgrade (k);
                 DELETE FROM est_upgrade WHERE id % 5 = 0");
            let result = rows(&mut s, "SELECT id, k FROM est_upgrade ORDER BY id");
            let oid = s.query("SELECT 'est_upgrade'::regclass::oid").unwrap()[0].rows[0][0].clone();
            let pg_engine::types::Value::Oid(oid) = oid else { panic!("expected oid") };
            rows(&mut s, "SELECT pg_relation_size('est_upgrade')");
            assert!(pg_engine::exec::sizing::is_estimated(oid, &s.state.db));
            result
        });
        eng.shutdown();
        r
    };
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    rows(&mut s, "SELECT pg_relation_size('est_upgrade')");
    let oid = s.query("SELECT 'est_upgrade'::regclass::oid").unwrap()[0].rows[0][0].clone();
    let pg_engine::types::Value::Oid(oid) = oid else { panic!("expected oid") };
    assert!(!pg_engine::exec::sizing::is_estimated(oid, &s.state.db));
    assert_eq!(rows(&mut s, "SELECT id, k FROM est_upgrade ORDER BY id"), before);
    for q in ["SELECT id FROM est_upgrade ORDER BY id", "SELECT k FROM est_upgrade WHERE k BETWEEN 3 AND 8 ORDER BY k"] {
        run(&mut s, "SET enable_seqscan = off;\nSET enable_bitmapscan = off");
        let indexed = rows(&mut s, q);
        run(&mut s, "RESET enable_seqscan;\nRESET enable_bitmapscan;\nSET enable_indexscan = off;\nSET enable_indexonlyscan = off");
        assert_eq!(rows(&mut s, q), indexed, "{q}");
        run(&mut s, "RESET enable_indexscan;\nRESET enable_indexonlyscan");
    }
}

/// ANALYZE of a table too big to model, with more pages than its sample takes: only the
/// sampled pages' rows are read (`Ddl::rowid_blocks`), its tuples estimated from them as
/// PostgreSQL estimates them, near the count; its pages are the estimate it had; the
/// statistics come from the sample.
#[test]
fn analyze_samples_pages_of_big_tables() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    with_max_versions(500, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE sa (id int, a int, t text);
             INSERT INTO sa SELECT g, g % 10, repeat('x', 100) FROM generate_series(1, 40000) g;
             DELETE FROM sa WHERE id % 4 = 0;
             SET default_statistics_target = 1;
             ANALYZE sa");
        let r = rows(&mut s, "SELECT relpages, reltuples FROM pg_class WHERE relname = 'sa'");
        let v: Vec<f64> = r[0]
            .trim_matches(|c| c == '[' || c == ']')
            .split(", ")
            .map(|x| x.trim_end_matches(')').rsplit('(').next().unwrap().parse().unwrap())
            .collect();
        assert!(v[0] > 300.0, "{r:?}");
        assert!((v[1] - 30000.0).abs() < 3000.0, "{r:?}");
        assert_eq!(rows(&mut s, "SELECT n_distinct FROM pg_stats WHERE tablename = 'sa' AND attname = 'a'"), ["[Float4(10.0)]"]);
    });
}

/// INCLUDE size checks on the measured serial callback, with its actual unmodelled
/// heap state asserted. Error sizes are the PG18.6 a163_review_sizes fixture's.
#[test]
fn measured_serial_include_size() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    with_max_versions(500, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        s.query("SET max_parallel_maintenance_workers=0").unwrap();
        s.query("CREATE FUNCTION mi_text(n int) RETURNS text LANGUAGE sql IMMUTABLE AS $$ SELECT left(string_agg(md5(g::text), ''), n) FROM generate_series(1, (n+31)/32) g $$").unwrap();
        run(&mut s, "CREATE TABLE limits(k int, payload text);
            CREATE UNIQUE INDEX limits_k ON limits(k) INCLUDE(payload);
            INSERT INTO limits VALUES (1, ''), (2, '')");
        // Tuple formation precedes the duplicate check, the page limit follows it.
        for (len, code) in [(2800, "23505"), (8300, "54000")] {
            for sql in [format!("INSERT INTO limits VALUES (1, mi_text({len}))"),
                        format!("UPDATE limits SET k = 1, payload = mi_text({len}) WHERE k = 2")] {
                assert_eq!(s.query(&sql).unwrap_err().code, code, "{sql}");
            }
        }
        for (len, expected) in [(2800, "index row size 2816 exceeds btree version 4 maximum 2704"), (8300, "index row requires 8320 bytes, maximum size is 8191")] {
            s.query("CREATE TABLE mi (k int, payload text)").unwrap();
            s.query(&format!("INSERT INTO mi SELECT g, CASE WHEN g=6000 THEN mi_text({len}) ELSE 'small' END FROM generate_series(1,6000) g")).unwrap();
            // The bulk insert already leaves this heap unmodelled. VACUUM of the
            // 8300-byte raw row hits a separately recorded HeapPacker overflow before
            // CREATE INDEX; it is not needed to enter the measured build callback.
            let result = s.query("SELECT oid FROM pg_class WHERE relname='mi'").unwrap();
            let pg_engine::types::Value::Oid(oid) = result[0].rows[0][0] else { panic!("table oid") };
            assert!(pg_engine::exec::sizing::is_estimated(oid, &s.state.db));
            assert!(pg_engine::exec::sizing::heap_writes(oid, &s.state.db).is_none());
            let e = s.query("CREATE INDEX mi_i ON mi(k) INCLUDE(payload)").unwrap_err();
            assert_eq!(e.code, "54000");
            assert!(e.message.starts_with(expected), "{e:?}");
            eprintln!("measured serial INCLUDE: estimated=true heap_model=false workers=0: {}", e.message);
            s.query("DROP TABLE mi").unwrap();
        }
    });
}

/// Hash, GIN and BRIN indexes of a table too big to model have the relpages and
/// pg_relation_size PostgreSQL 18.6's build gives them (its numbers below), as those of a
/// modelled table do: a build's pass over the rows lays them out (hash: `sizing::BigIndex`;
/// GIN and BRIN: `am_measure`), and a modelled table's relpages are its models' sizes.
#[test]
fn hash_gin_brin_sizes_past_the_model() {
    let want = [
        "[Text(\"bx_b\"), Int4(3), Int8(3)]",
        "[Text(\"bx_g\"), Int4(44), Int8(44)]",
        "[Text(\"bx_h\"), Int4(136), Int8(136)]",
        "[Text(\"bx_hid\"), Int4(130), Int8(130)]",
    ];
    let sizes = "SELECT c.relname::text, c.relpages, pg_relation_size(c.oid) / 8192 FROM pg_class c WHERE relname LIKE 'bx_%' ORDER BY 1";
    for big in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let go = || {
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            run(&mut s, "CREATE TABLE bx (id int, a int, tags int[], doc text);
                 INSERT INTO bx SELECT g, g % 997, ARRAY[g % 50, g % 7, g % 1000], 'w' || (g % 300) || ' x' || (g % 11) FROM generate_series(1, 30000) g;
                 CREATE INDEX bx_h ON bx USING hash (a);
                 CREATE INDEX bx_hid ON bx USING hash (id);
                 CREATE INDEX bx_g ON bx USING gin (tags);
                 CREATE INDEX bx_b ON bx USING brin (id)");
            assert_eq!(rows(&mut s, sizes), want, "built, too big to model: {big}");
            run(&mut s, "VACUUM bx");
            assert_eq!(rows(&mut s, sizes), want, "vacuumed, too big to model: {big}");
        };
        if big { with_max_versions(5000, go) } else { go() }
    }
}

/// INSERT … SELECT of a table's rows into a table, modelled or past the model, copies their
/// stored values (`dml::StoredInsert`): the same rows, counts, ctids and size estimate as the
/// decoded path takes (a filtered source); rows it can't copy so (a long value, one stored before a column was
/// added) go in decoded, and a NULL for a NOT NULL column fails as it does.
#[test]
fn insert_select_from_stored_rows() {
    use pg_engine::exec::dml::stored_inserts;
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    with_max_versions(500, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(
            &mut s,
            "CREATE TABLE src (id int NOT NULL, a int, b text, c float8, v varchar(20));
INSERT INTO src SELECT g, CASE WHEN g = 2500 THEN NULL ELSE g % 7 END, CASE WHEN g % 500 = 0 THEN repeat('x', 300) ELSE 'text ' || g END, g / 3.0, 'v' || (g % 11) FROM generate_series(1, 3000) g;
CREATE TABLE src2 (id int, a int);
INSERT INTO src2 SELECT g, g FROM generate_series(1, 1000) g;
ALTER TABLE src2 ADD COLUMN d int DEFAULT 5;
INSERT INTO src2 SELECT g, g, g FROM generate_series(1001, 1100) g;
CREATE TABLE dst3 (LIKE src2);
CREATE TABLE dst (LIKE src);
CREATE TABLE dst2 (LIKE src);
CREATE TABLE dnn (LIKE src);
ALTER TABLE dnn ALTER COLUMN a SET NOT NULL",
        );
        let before = stored_inserts();
        run(&mut s, "BEGIN;\nINSERT INTO dst SELECT * FROM src");
        let copied = stored_inserts() - before;
        assert!(copied > 2900 && copied < 3000, "{copied} rows copied as stored");
        assert_eq!(rows(&mut s, "SELECT n_tup_ins FROM pg_stat_xact_user_tables WHERE relname = 'dst'"), ["[Int8(3000)]"]);
        run(&mut s, "COMMIT;\nINSERT INTO dst2 SELECT * FROM src WHERE id > 0");
        let all = |s: &mut Session, t: &str| rows(s, &format!("SELECT * FROM {t} ORDER BY id"));
        assert_eq!(all(&mut s, "dst"), all(&mut s, "src"));
        assert_eq!(all(&mut s, "dst2"), all(&mut s, "src"));
        // (The rows the model placed, stored with their TIDs either way, and those past it.)
        let ctids = |s: &mut Session, t: &str| rows(s, &format!("SELECT ctid, id FROM {t} ORDER BY id"));
        assert_eq!(ctids(&mut s, "dst"), ctids(&mut s, "dst2"));
        run(&mut s, "INSERT INTO dst3 SELECT * FROM src2");
        assert_eq!(all(&mut s, "dst3"), all(&mut s, "src2"));
        assert_eq!(
            rows(&mut s, "SELECT pg_relation_size('dst') = pg_relation_size('dst2'), pg_relation_size('dst') > 0"),
            ["[Bool(true), Bool(true)]"]
        );
        let e = s.query("INSERT INTO dnn SELECT * FROM src").unwrap_err();
        assert!(format!("{e:?}").contains("violates not-null constraint"), "{e:?}");
        assert_eq!(rows(&mut s, "SELECT count(*) FROM dnn"), ["[Int8(0)]"]);
        // (The rows before the failing one went in, as dead tuples, as the decoded path's.)
        run(&mut s, "CREATE TABLE dnn2 (LIKE dnn INCLUDING ALL)");
        assert!(s.query("INSERT INTO dnn2 SELECT * FROM src WHERE id > 0").is_err());
        // (pg_stat_user_tables shows what the session has flushed, at most once a second, as
        // PostgreSQL's does (PGSTAT_MIN_INTERVAL): the two statements' counts, one flushed
        // and one still pending, differed now and then.)
        run(&mut s, "SELECT pg_stat_force_next_flush()");
        assert_eq!(
            rows(&mut s, "SELECT pg_relation_size('dnn') = pg_relation_size('dnn2'), pg_relation_size('dnn') > 0, (SELECT n_tup_ins FROM pg_stat_user_tables WHERE relname = 'dnn') = (SELECT n_tup_ins FROM pg_stat_user_tables WHERE relname = 'dnn2')"),
            ["[Bool(true), Bool(true), Bool(true)]"]
        );
    });
}

/// A plain COPY's lines without escapes go in as stored rows (`CopyRow::Stored`,
/// `dml::StoredInsert`), modelled and past the model: the same rows, ctids, counts and size as
/// the same values through the decoded path (each line with an escape); a long value and a
/// NULL go the general way, and a bad value fails with its line and column.
#[test]
fn copy_stored_rows() {
    use pg_engine::exec::dml::stored_copy_rows;
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    with_max_versions(500, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE cst (id int NOT NULL, a smallint, b text, c float8, d bigint, e date);\nCREATE TABLE csd (LIKE cst INCLUDING ALL)");
        // (`esc`: the text's last byte as a \x escape, the line read through the general path.)
        let data = |esc: bool| -> String {
            (1..=3000)
                .map(|i| {
                    let b = if i % 500 == 0 { "x".repeat(300) } else { format!("text {i}") };
                    let b = if esc { format!("{}\\x{:02x}", &b[..b.len() - 1], b.as_bytes()[b.len() - 1]) } else { b };
                    let a = if i == 2500 { "\\N".to_string() } else { (i % 7 - 3).to_string() };
                    format!("{i}\t{a}\t{b}\t{}\t{}\t2026-11-{:02}\n", i as f64 / 3.0, i as i64 * -1_000_003, 1 + i % 28)
                })
                .collect()
        };
        let before = stored_copy_rows();
        run(&mut s, "BEGIN");
        s.query_copy("COPY cst FROM STDIN", data(false).as_bytes()).unwrap();
        let stored = stored_copy_rows() - before;
        assert!(stored > 2900 && stored < 3000, "{stored} rows stored");
        s.query_copy("COPY csd FROM STDIN", data(true).as_bytes()).unwrap();
        assert_eq!(stored_copy_rows() - before, stored);
        assert_eq!(rows(&mut s, "SELECT n_tup_ins FROM pg_stat_xact_user_tables WHERE relname IN ('cst', 'csd') ORDER BY relname"), ["[Int8(3000)]", "[Int8(3000)]"]);
        run(&mut s, "COMMIT");
        let all = |s: &mut Session, t: &str| rows(s, &format!("SELECT ctid, * FROM {t} ORDER BY id"));
        assert_eq!(all(&mut s, "cst"), all(&mut s, "csd"));
        assert_eq!(rows(&mut s, "SELECT count(*), count(a) FROM cst"), ["[Int8(3000), Int8(2999)]"]);
        assert_eq!(rows(&mut s, "SELECT pg_relation_size('cst') = pg_relation_size('csd'), pg_relation_size('cst') > 0"), ["[Bool(true), Bool(true)]"]);
        let bad = "3001\t1\tt\t0.5\t1\t2026-11-01\n3002\t1\tt\tx1\t1\t2026-11-01\n";
        let e = s.query_copy("COPY cst FROM STDIN", bad.as_bytes()).unwrap_err();
        let e = format!("{e:?}");
        assert!(e.contains("invalid input syntax for type double precision: \\\"x1\\\"") && e.contains("COPY cst, line 2, column c: \\\"x1\\\""), "{e}");
        assert_eq!(rows(&mut s, "SELECT count(*) FROM cst"), ["[Int8(3000)]"]);
    });
}

/// Plain fields stored directly and the same fields through COPY's escape
/// decoder. Include values that need the input function even on plain lines.
#[test]
fn copy_stored_dates_decimals_and_chars() {
    use pg_engine::exec::dml::stored_copy_rows;
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, "SET datestyle = 'ISO, DMY';
        CREATE TABLE direct (id int, d date, n numeric(6,2), u numeric, c char(3), v varchar(3));
        CREATE TABLE decoded (LIKE direct)");
    let data = "1\t0001-01-02\t-0.00\t-999999999999999999\t界\téa\n\
                2\t2000-02-29\t-12.34\t.005\tabc\t界界界\n\
                3\t9999-12-31\t9999.99\t1234567890123456789\tabc  \ta   \n\
                4\t28/02/1900\t1.235\t1e3\t\t\n\
                5\t0044-03-15 BC\t2\tNaN\té界x\txt\n\
                6\t1996-07-14\t-37.25\t-0.007\ta\tab\n";
    let before = stored_copy_rows();
    s.query_copy("COPY direct FROM STDIN", data.as_bytes()).unwrap();
    // The heap sizes the three rows with non-ASCII text after decoding.
    let stored = stored_copy_rows() - before;
    assert_eq!(stored, 3);
    let escaped = data.lines().map(|line| format!("\\x3{line}\n")).collect::<String>();
    s.query_copy("COPY decoded FROM STDIN", escaped.as_bytes()).unwrap();
    assert_eq!(stored_copy_rows() - before, stored);
    let select = |s: &mut Session, t: &str| rows(s, &format!("SELECT ctid, *, octet_length(c) FROM {t} ORDER BY id"));
    assert_eq!(select(&mut s, "direct"), select(&mut s, "decoded"));
    // SQLSTATEs from PostgreSQL 18.6, full errors from the general path.
    for (col, value, code) in [
        (0, "0000-01-01", "22008"),
        (0, "1900-02-29", "22008"),
        (0, "2024-0x-12", "22007"),
        (1, "10000.00", "22003"),
        (3, "éabc", "22001"),
        (4, "abcd", "22001"),
    ] {
        let copy = |s: &mut Session, id: &str| {
            let mut fields = ["2000-01-01", "1.00", "1", "abc", "abc"];
            fields[col] = value;
            let input = format!("{id}\t{}\n", fields.join("\t"));
            s.query_copy("COPY direct FROM STDIN", input.as_bytes()).unwrap_err()
        };
        let (a, b) = (copy(&mut s, "1"), copy(&mut s, "\\x31"));
        assert_eq!(a.code, code, "{value}");
        assert_eq!(a, b, "{value}");
    }
}

/// Rewrites of a table too big to model (VACUUM FULL, CLUSTER, ALTER TABLE's rewrite, a
/// materialized view's load) store each row's TID with it, as a modelled heap's rows have
/// theirs: the ctids, heap order and sizes PostgreSQL 18.6 gives (its answers below), in the
/// heap order the rows had (a VACUUM FULL after an update: the new version last), the skipped
/// free space map's new pages left out (the update after ALTER TABLE goes past them).
#[test]
fn rewrites_place_rows_past_the_model() {
    let steps: [(&str, &[&str]); 7] = [
        (
            "CREATE TABLE rk (id int PRIMARY KEY, v int, t text) WITH (autovacuum_enabled = off);
INSERT INTO rk SELECT g, (g * 7919) % 3001, 'x' || g FROM generate_series(1, 3000) g;
DELETE FROM rk WHERE id % 7 = 0;
VACUUM FULL rk;
SELECT ctid, id FROM rk WHERE id IN (1, 13, 2000, 2999) ORDER BY id",
            &["[Tid(0, 1), Int4(1)]", "[Tid(0, 12), Int4(13)]", "[Tid(9, 50), Int4(2000)]", "[Tid(13, 166), Int4(2999)]"],
        ),
        (
            "UPDATE rk SET t = 'u' WHERE id = 5;
VACUUM FULL rk;
SELECT ctid, id FROM rk WHERE id IN (1, 5, 6, 2999) ORDER BY id",
            &["[Tid(0, 1), Int4(1)]", "[Tid(13, 167), Int4(5)]", "[Tid(0, 5), Int4(6)]", "[Tid(13, 165), Int4(2999)]"],
        ),
        (
            "CREATE INDEX rk_v ON rk (v);
CLUSTER rk USING rk_v;
SELECT ctid, id, v FROM rk ORDER BY v LIMIT 2",
            &["[Tid(0, 1), Int4(1088), Int4(1)]", "[Tid(0, 2), Int4(2176), Int4(2)]"],
        ),
        ("SELECT ctid, id FROM rk LIMIT 2", &["[Tid(0, 1), Int4(1088)]", "[Tid(0, 2), Int4(2176)]"]),
        (
            "ALTER TABLE rk ALTER COLUMN t TYPE varchar(20);
SELECT ctid, id FROM rk WHERE id IN (1, 2999) ORDER BY id",
            &["[Tid(8, 164), Int4(1)]", "[Tid(10, 9), Int4(2999)]"],
        ),
        (
            "UPDATE rk SET t = 'w' WHERE id = 1;
SELECT ctid, id, pg_relation_size('rk') / 8192 FROM rk WHERE id = 1",
            &["[Tid(15, 1), Int4(1), Int8(16)]"],
        ),
        (
            "CREATE MATERIALIZED VIEW rm AS SELECT g AS id FROM generate_series(1, 3000) g;
SELECT ctid, id, pg_relation_size('rm') / 8192 FROM rm WHERE id IN (1, 3000) ORDER BY id",
            &["[Tid(0, 1), Int4(1), Int8(16)]", "[Tid(13, 62), Int4(3000), Int8(16)]"],
        ),
    ];
    for big in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let go = || {
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            for (sql, want) in steps {
                let (setup, q) = sql.rsplit_once(";\n").unwrap_or(("", sql));
                run(&mut s, setup);
                assert_eq!(rows(&mut s, q), want, "{q}, too big to model: {big}");
            }
        };
        if big { with_max_versions(1000, go) } else { go() }
    }
}

/// Rows inserted after an update's new versions went on the page being filled come after
/// them, as PostgreSQL 18.6 puts them (its answers below): a table keyed by row ids and one
/// with a primary key, modelled and past the model, each row its own ctid and the scan in
/// heap order. (Past the model the inserted rows were counted on from the page's first rows,
/// over the new versions: two rows with one ctid, and the scan interleaving them.)
#[test]
fn rows_inserted_after_new_versions_on_the_fill_page() {
    let steps: [(&str, &[&str]); 2] = [
        (
            "SELECT string_agg(ctid::text || '=' || id, ' ' ORDER BY id) FROM {t} WHERE id IN (5, 3000, 3001, 3010)",
            &["[Text(\"(13,63)=5 (13,62)=3000 (13,66)=3001 (13,75)=3010\")]"],
        ),
        (
            "SELECT string_agg(id::text, ',') FROM (SELECT id FROM {t} OFFSET 2996) s",
            &["[Text(\"3000,5,6,7,3001,3002,3003,3004,3005,3006,3007,3008,3009,3010\")]"],
        ),
    ];
    for big in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let go = || {
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            for (t, key) in [("ri", ""), ("rp", " PRIMARY KEY")] {
                run(&mut s, &format!("CREATE TABLE {t} (id int{key}, v int) WITH (autovacuum_enabled = off)"));
                for step in [
                    "INSERT INTO {t} SELECT g, g FROM generate_series(1, 3000) g",
                    "UPDATE {t} SET v = v + 1 WHERE id IN (5, 6, 7)",
                    "INSERT INTO {t} SELECT g, g FROM generate_series(3001, 3010) g",
                ] {
                    run(&mut s, &step.replace("{t}", t));
                    let dup = format!("SELECT ctid, count(*) FROM {t} GROUP BY ctid HAVING count(*) > 1");
                    assert_eq!(rows(&mut s, &dup), Vec::<String>::new(), "{step}: one ctid, two rows; too big to model: {big}");
                }
                for (q, want) in steps {
                    let q = q.replace("{t}", t);
                    assert_eq!(rows(&mut s, &q), want, "{q}, too big to model: {big}");
                }
            }
        };
        if big { with_max_versions(1000, go) } else { go() }
    }
}

/// An update on a page a DELETE left a dead tuple on stays there, as PostgreSQL 18.6's
/// heap_page_prune_opt makes the room (its answers below): a table keyed by row ids and one
/// with a primary key, one row deleted alone and three in one statement, modelled and past the
/// model. (Past the model the pages record didn't know a deleted tuple: the new versions went
/// to the end.)
#[test]
fn an_update_stays_where_a_delete_left_room() {
    let steps: [(&str, &[&str]); 2] = [
        (
            "SELECT string_agg(ctid::text || '=' || id, ' ' ORDER BY id) FROM {t} WHERE id IN (101, 501, 1501, 3000)",
            &["[Text(\"(0,227)=101 (2,227)=501 (6,227)=1501 (13,62)=3000\")]"],
        ),
        ("SELECT string_agg(id::text, ',') FROM (SELECT id FROM {t} OFFSET 2990) s", &["[Text(\"2995,2996,2997,2998,2999,3000\")]"]),
    ];
    for big in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let go = || {
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            for (t, key) in [("di", ""), ("dp", " PRIMARY KEY")] {
                run(
                    &mut s,
                    &format!(
                        "CREATE TABLE {t} (id int{key}, v int) WITH (autovacuum_enabled = off);
INSERT INTO {t} SELECT g, g FROM generate_series(1, 3000) g;
DELETE FROM {t} WHERE id = 100;
DELETE FROM {t} WHERE id % 1000 = 500;
UPDATE {t} SET v = v + 1 WHERE id IN (101, 501, 1501)"
                    ),
                );
                for (q, want) in steps {
                    let q = q.replace("{t}", t);
                    assert_eq!(rows(&mut s, &q), want, "{q}, too big to model: {big}");
                }
            }
        };
        if big { with_max_versions(1000, go) } else { go() }
    }
}

/// A table past the model whose rows went in out of key order is read in heap order by a
/// filtered scan, workers on or off, and by an UPDATE's scan: the order PostgreSQL 18.6's seq
/// scan gives, which decides where the UPDATE's new versions go and what a float sum over the
/// table adds up to with workers off (agent 362's repro, cut down; 18.6's answers below), and
/// RETURNING's order.
/// (Past the model an UPDATE's or DELETE's scan, and a filter run by the workers, took the rows
/// as stored: in key order.)
#[test]
fn a_filtered_or_updating_scan_reads_heap_order() {
    let setup = "CREATE TABLE ou (id int, k int, n int, f float8) WITH (autovacuum_enabled = off);
INSERT INTO ou SELECT i, i % 90, i % 10, CASE WHEN i % 3 = 0 THEN 0.1 * i ELSE 1e-3 / i END FROM generate_series(1, 3000) i;
UPDATE ou SET n = n + 50, f = 1e17 WHERE id % 701 = 5;
UPDATE ou SET n = n + 1 WHERE id BETWEEN 2 AND 40;
DELETE FROM ou WHERE id % 997 = 0;
INSERT INTO ou SELECT i, i % 90, i % 10, 0.5 FROM generate_series(3001, 3100) i;
UPDATE ou SET f = -1e17, n = 7 WHERE id % 1009 = 11;
UPDATE ou SET n = n + 1 WHERE id % 10 = 3";
    let order = "1005,2005,5,3005,3,1003,1013,2003,2013,13,3003,3013";
    let steps: [(&str, String); 4] = [
        ("SELECT sum(f)::text || ' ' || count(*) FROM ou", "[Text(\"1.0000000000014954e+17 3097\")]".to_string()),
        ("SELECT string_agg(id::text, ',') FROM (SELECT id FROM ou WHERE id % 1000 IN (3, 5, 13)) s", format!("[Text(\"{order}\")]")),
        (
            "SELECT string_agg(ctid::text || '=' || id, ' ' ORDER BY id) FROM ou WHERE id IN (3, 5, 13, 1003, 2003, 1011)",
            "[Text(\"(19,160)=3 (19,60)=5 (21,127)=13 (20,88)=1003 (6,69)=1011 (21,30)=2003\")]".to_string(),
        ),
        (
            "UPDATE ou SET n = n + 1 WHERE id % 1000 IN (3, 5, 13) RETURNING id",
            order.split(',').map(|i| format!("[Int4({i})]")).collect::<Vec<_>>().join("|"),
        ),
    ];
    for big in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let go = || {
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            run(&mut s, setup);
            // (The float sum in PostgreSQL's heap order with workers off; with workers on an
            // aggregation keeps them and adds in its chunks' order, so the same rows only.)
            let same = "SELECT count(*)::text || ' ' || sum(id) || ' ' || sum(n) FROM ou";
            let mut rows_were = None;
            for workers in [2, 0] {
                run(&mut s, &format!("SET max_parallel_workers_per_gather = {workers}"));
                for (q, want) in &steps[1..3] {
                    assert_eq!(rows(&mut s, q).join("|"), *want, "{q}, workers {workers}, too big to model: {big}");
                }
                let r = rows(&mut s, same);
                assert_eq!(*rows_were.get_or_insert_with(|| r.clone()), r, "the same rows, workers {workers}, too big to model: {big}");
            }
            let (q, want) = &steps[0];
            assert_eq!(rows(&mut s, q).join("|"), *want, "{q}, workers off, too big to model: {big}");
            // (Around min_parallel_table_scan_size, in pages: the table's ~21 under 64 is read
            // serially, in heap order; over 8 the workers read it, in no fixed order, as
            // PostgreSQL's Gather would.)
            let (q, want) = &steps[1];
            run(&mut s, "SET max_parallel_workers_per_gather = 2; SET min_parallel_table_scan_size = 64");
            // (This thread's count: the tests beside it start parallel scans too.)
            let started = pg_engine::exec::parscan::started_here();
            assert_eq!(rows(&mut s, q).join("|"), *want, "{q}, under the size, too big to model: {big}");
            if big {
                assert_eq!(pg_engine::exec::parscan::started_here(), started, "no parallel scan under the size");
            }
            run(&mut s, "SET min_parallel_table_scan_size = 8");
            let got = rows(&mut s, &q.replace("string_agg(id::text, ',')", "string_agg(id::text, ',' ORDER BY id)"));
            assert_eq!(got, ["[Text(\"3,5,13,1003,1005,1013,2003,2005,2013,3003,3005,3013\")]"], "over the size, too big to model: {big}");
            if big {
                let started = pg_engine::exec::parscan::started();
                rows(&mut s, q);
                assert!(pg_engine::exec::parscan::started() > started, "a parallel scan over the size");
            }
            run(&mut s, "RESET min_parallel_table_scan_size");
            let (q, want) = &steps[3];
            assert_eq!(rows(&mut s, q).join("|"), *want, "{q}, too big to model: {big}");
        };
        if big { with_max_versions(1000, go) } else { go() }
    }
}

/// A multi-insert COPY into unique indexes empty as it starts (`dml::FreshUnique`: its keys
/// checked against those it entered) still waits for another transaction writing one of its
/// keys, then fails when that one commits (a transaction has ended since the COPY began: the
/// index is read) and goes in when it rolls back, as PostgreSQL's _bt_check_unique waits and
/// looks again.
#[test]
fn copy_into_fresh_unique_index_waits_for_writers() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, "CREATE TABLE fu (id int PRIMARY KEY, a int NOT NULL);\nCREATE INDEX fu_a ON fu (a)");
    let data: String = (1..=12_000).map(|i| format!("{i}\t{}\n", i % 101)).collect();
    for commit in [true, false] {
        let mut w = eng.connect(2, "postgres", "postgres", "t").unwrap();
        run(&mut w, "BEGIN;\nINSERT INTO fu VALUES (11000, 7)");
        let (e2, d) = (eng.clone(), data.clone());
        let copy = std::thread::spawn(move || {
            let mut c = e2.connect(3, "postgres", "postgres", "t").unwrap();
            c.query_copy("COPY fu FROM STDIN", d.as_bytes()).map(|_| ()).map_err(|e| format!("{e:?}"))
        });
        // (Until the COPY waits for the key; whenever the writer ends, the answer is the same.)
        for _ in 0..200 {
            if rows(&mut s, "SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'Lock'") == ["[Int8(1)]"] {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        run(&mut w, if commit { "COMMIT" } else { "ROLLBACK" });
        let r = copy.join().unwrap();
        if commit {
            let e = r.unwrap_err();
            assert!(e.contains("duplicate key value violates unique constraint \\\"fu_pkey\\\"") && e.contains("Key (id)=(11000) already exists.") && e.contains("COPY fu, line 11000"), "{e}");
            assert_eq!(rows(&mut s, "SELECT count(*), sum(a) FROM fu"), ["[Int8(1), Int8(7)]"]);
        } else {
            r.unwrap();
            assert_eq!(rows(&mut s, "SELECT count(*), sum(id) FROM fu"), ["[Int8(12000), Int8(72006000)]"]);
            run(&mut s, "SET enable_seqscan = off");
            assert_eq!(rows(&mut s, "SELECT count(*) FROM fu WHERE id > 0"), ["[Int8(12000)]"]);
            assert_eq!(rows(&mut s, "SELECT count(*) FROM fu WHERE a >= 0"), ["[Int8(12000)]"]);
            run(&mut s, "RESET enable_seqscan");
        }
        run(&mut s, "TRUNCATE fu");
    }
}

/// An SP-GiST point index the process first meets past its root leaf page (built over more
/// rows than the page holds, or met after a restart) has its root counted once
/// (`dml::quad_insert_check`, `SPGIST_ROOT_COUNTS`), not at each insertion: counted each time,
/// a transaction of single-row inserts read 227 entries a row and copied its own buffered
/// entries with them (8,000 inserts 28.8 s, 32,000 330 s; a btree 0.6 s). A NaN point fails
/// in a split root as before, and the root stays split through VACUUM. (No other test of
/// this binary inserts into a quad_point_ops index: the counter is this test's.)
#[test]
fn a_split_spgist_root_is_counted_once() {
    let dir = tempfile::tempdir().unwrap();
    let counts = || pg_engine::exec::dml::SPGIST_ROOT_COUNTS.load(Ordering::Relaxed);
    let nan_fails = |s: &mut Session| {
        let e = s.query("INSERT INTO sr VALUES (0, '(NaN,1)')").map(|_| ()).map_err(|e| format!("{e:?}")).unwrap_err();
        assert!(e.contains("getQuadrant: impossible case"), "{e}");
    };
    {
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE sr (id int, p point);\nINSERT INTO sr SELECT g, point(g, g) FROM generate_series(1, 300) g;\nCREATE INDEX sr_p ON sr USING spgist (p)");
        let c0 = counts();
        run(&mut s, "BEGIN");
        for i in 0..40 {
            run(&mut s, &format!("INSERT INTO sr VALUES ({}, point({i}, 1))", 1000 + i));
        }
        run(&mut s, "COMMIT");
        assert_eq!(counts() - c0, 1, "one transaction's inserts into a root met split");
        nan_fails(&mut s);
        run(&mut s, "VACUUM sr;\nINSERT INTO sr VALUES (2000, point(7, 7))");
        nan_fails(&mut s);
        assert_eq!(counts() - c0, 1, "a split root stays known through VACUUM");
        assert_eq!(rows(&mut s, "SELECT count(*) FROM sr"), ["[Int8(341)]"]);
        drop(s);
        eng.shutdown();
    }
    // (A restart: met split again, counted once again.)
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    let c1 = counts();
    for i in 0..5 {
        run(&mut s, &format!("INSERT INTO sr VALUES ({}, point({i}, 2))", 3000 + i));
    }
    nan_fails(&mut s);
    assert_eq!(counts() - c1, 1, "single statements' inserts after a restart");
    assert_eq!(rows(&mut s, "SELECT count(*) FROM sr"), ["[Int8(346)]"]);
}

// The streaming test checks exact deltas of the process-wide CTAS_STORED_ROWS.
static CTAS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// CREATE TABLE AS writes its rows as its query returns them (`stream_new_rows`, its heap
/// places from `sizing::Loading`): the same ctids and size as the same rows loaded at once (a
/// materialized view's at a REFRESH, `sizing::loaded`), modelled and past the model, as stored bytes from a
/// source laid out alike and decoded from a projection. Rows that can't go in as stored go in
/// decoded: of a source with a dropped column, with a value stored out of line, with a value of
/// 128 bytes or more. A CTAS that fails past the model leaves the size model as it was, and the
/// same CTAS then goes in.
#[test]
fn create_table_as_streams_its_rows() {
    let _guard = CTAS_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    // Cross several sorted runs before updating and reopening the copy.
    let eng = with_txn_spill_bytes(1 << 13, || open(dir.path()));
    let stored = || pg_engine::exec::dml::CTAS_STORED_ROWS.load(Ordering::Relaxed);
    with_max_versions(1000, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        for n in [800, 1500] {
            run(&mut s, &format!("CREATE TABLE src{n} (id int, v text, c float8);\nINSERT INTO src{n} SELECT g, 'v' || g, g / 7.0 FROM generate_series(1, {n}) g"));
            let s0 = stored();
            run(&mut s, &format!("CREATE TABLE c{n} AS SELECT * FROM src{n};\nCREATE TABLE d{n} AS SELECT id, v || '' AS v, c FROM src{n};\nCREATE MATERIALIZED VIEW m{n} AS SELECT * FROM src{n} WITH NO DATA;\nREFRESH MATERIALIZED VIEW m{n}"));
            assert_eq!(stored() - s0, n as u64, "{n}: c{n}'s rows went in as stored, d{n}'s decoded");
            let want = rows(&mut s, &format!("SELECT ctid, id, v, c FROM m{n} ORDER BY ctid"));
            assert_eq!(want.len(), n);
            for t in ["c", "d"] {
                assert_eq!(rows(&mut s, &format!("SELECT ctid, id, v, c FROM {t}{n} ORDER BY ctid")), want, "{t}{n}");
                assert_eq!(rows(&mut s, &format!("SELECT pg_relation_size('{t}{n}') = pg_relation_size('m{n}')")), ["[Bool(true)]"], "{t}{n}");
            }
        }
        // (Fallbacks: a dropped column; a value out of line; a value of 128 bytes or more.)
        run(&mut s, "CREATE TABLE fd (id int, gone int, v text);\nINSERT INTO fd SELECT g, g, 'v' || g FROM generate_series(1, 50) g;\nALTER TABLE fd DROP COLUMN gone;
             CREATE TABLE fo (id int, v text);\nALTER TABLE fo ALTER COLUMN v SET STORAGE EXTERNAL;\nINSERT INTO fo SELECT g, repeat('x', 3000) || g FROM generate_series(1, 20) g;
             CREATE TABLE fl (id int, v text);\nINSERT INTO fl SELECT g, repeat('y', 200) || g FROM generate_series(1, 20) g");
        for (t, n) in [("fd", 50), ("fo", 20), ("fl", 20)] {
            let s0 = stored();
            run(&mut s, &format!("CREATE TABLE {t}_c AS SELECT * FROM {t}"));
            assert_eq!(stored(), s0, "{t}: no row went in as stored");
            assert_eq!(rows(&mut s, &format!("SELECT count(*) FROM {t}_c")), [format!("[Int8({n})]")]);
            assert_eq!(rows(&mut s, &format!("SELECT * FROM {t}_c ORDER BY id")), rows(&mut s, &format!("SELECT * FROM {t} ORDER BY id")), "{t}");
        }
        // A decoded row at the model limit, one on the first batch's flush,
        // then both paths again. The new heap must preserve values and TIDs.
        let s0 = stored();
        run(&mut s, "CREATE TABLE mix (id int, v text);
            INSERT INTO mix SELECT i, CASE WHEN i IN (999, 1000, 1001, 1200) THEN repeat('x', 200) ELSE repeat('b', i % 99) END || i FROM generate_series(1, 1400) i;
            BEGIN;
            CREATE TABLE copied AS SELECT * FROM mix;
            ROLLBACK;
            BEGIN;
            CREATE TABLE copied AS SELECT * FROM mix;
            SAVEPOINT sp;
            UPDATE copied SET v = 'gone' WHERE id = 1001;
            ROLLBACK TO sp;
            CREATE TABLE decoded AS SELECT id, v || '' AS v FROM mix");
        assert_eq!(stored() - s0, 2 * (1400 - 4));
        assert_eq!(rows(&mut s, "SELECT id, ctid, v FROM copied ORDER BY id"), rows(&mut s, "SELECT id, ctid, v FROM decoded ORDER BY id"));
        run(&mut s, "UPDATE copied SET v = 'changed' WHERE id = 1200;\nCOMMIT");
        // Same encoded width, different padding before the bigint. Cross
        // blocks and the model limit, with deletions and decoded rows.
        run(&mut s, "CREATE TABLE widths (id int, a text, b bigint, c text);
            INSERT INTO widths SELECT i, repeat('a', i % 2 * 7), i, repeat('c', 7 - i % 2 * 7) FROM generate_series(1, 2000) i;
            DELETE FROM widths WHERE id % 10 = 3;
            INSERT INTO widths VALUES (2001, NULL, 1, 'last'), (2002, 'ü', NULL, 'done');
            CHECKPOINT;
            BEGIN;
            CREATE TABLE fast WITH (fillfactor=75) AS SELECT * FROM widths;
            CREATE TABLE slow WITH (fillfactor=75) AS SELECT id, a || '' AS a, b, c FROM widths;
            COMMIT");
        let expected = rows(&mut s, "SELECT ctid, * FROM slow ORDER BY id");
        let actual = rows(&mut s, "SELECT ctid, * FROM fast ORDER BY id");
        assert_eq!(expected.len(), 1802);
        assert_eq!(actual.len(), expected.len());
        for (row, want) in actual.iter().zip(&expected) {
            assert_eq!(row, want);
        }
        // A later index probes the new heap by hidden row id. Look up
        // rows on both sides of key-byte boundaries and across runs.
        run(&mut s, "CREATE UNIQUE INDEX fast_id ON fast(id);
            SET enable_seqscan = off;
            SET enable_bitmapscan = off");
        let probe = "SELECT a, b, c FROM fast WHERE id = 284";
        assert!(rows(&mut s, &format!("EXPLAIN (COSTS OFF) {probe}")).join(" ").contains("Index Scan"));
        for id in [1, 284, 285, 286, 512, 1003, 1501, 2001, 2002] {
            let lookup = |t| format!("SELECT a, b, c FROM {t} WHERE id = {id}");
            assert_eq!(rows(&mut s, &lookup("fast")), rows(&mut s, &lookup("slow")));
        }
        run(&mut s, "RESET enable_seqscan;\nRESET enable_bitmapscan");
        // (A CTAS failing past the model: nothing of it in the size model.)
        let before = rows(&mut s, "SELECT pg_relation_size('src800'), pg_relation_size('c1500')");
        let e = s.query("CREATE TABLE f AS SELECT g, 1 / (g - 1200) AS x FROM generate_series(1, 1500) g").map(|_| ()).map_err(|e| format!("{e:?}")).unwrap_err();
        assert!(e.contains("division by zero"), "{e}");
        assert_eq!(rows(&mut s, "SELECT pg_relation_size('src800'), pg_relation_size('c1500')"), before);
        run(&mut s, "CREATE TABLE f AS SELECT * FROM src1500");
        assert_eq!(rows(&mut s, "SELECT pg_relation_size('f') = pg_relation_size('m1500'), count(*) FROM f"), ["[Bool(true), Int8(1500)]"]);
    });
    eng.shutdown();
    drop(eng);
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, "SET enable_seqscan = off;\nSET enable_bitmapscan = off");
    assert_eq!(rows(&mut s, "SELECT a, b, c FROM fast WHERE id = 2002"), rows(&mut s, "SELECT a, b, c FROM slow WHERE id = 2002"));
    assert_eq!(rows(&mut s, "SELECT id, v FROM copied ORDER BY id"),
               rows(&mut s, "SELECT id, CASE WHEN id = 1200 THEN 'changed' ELSE v END FROM mix ORDER BY id"));
}

/// Run past the heap model and spill several runs. Verify every key and its
/// payload through both access paths in the writing transaction, after
/// commit and on reopening. Only id is indexed, so the index must fetch v.
fn check_bulk_rewrite(sql: &str, tables: &[&str], n: i32, scale: i64) {
    use pg_engine::types::Value;
    let check = |s: &mut Session| {
        run(s, "SET enable_bitmapscan = off;\nSET enable_indexonlyscan = off;\nSET max_parallel_workers_per_gather = 0");
        for &table in tables {
            let q = format!("SELECT id, v::bigint FROM {table} WHERE id >= 0 ORDER BY id");
            for (settings, scan) in [
                ("SET enable_seqscan = on;\nSET enable_indexscan = off", "Seq Scan"),
                ("SET enable_seqscan = off;\nSET enable_indexscan = on", "Index Scan"),
            ] {
                run(s, settings);
                let plan = rows(s, &format!("EXPLAIN (COSTS OFF) {q}")).join("\n");
                assert!(plan.contains(scan), "{q}: {plan}");
                let result = s.query(&q).unwrap();
                let data = &result[0].rows;
                assert_eq!(data.len(), n as usize, "{table} via {scan}");
                for (id, row) in (1..=n).zip(data) {
                    assert_eq!(row.as_slice(), [Value::Int4(id), Value::Int8(i64::from(id) * scale)], "{table} via {scan} at {id}");
                }
            }
        }
    };
    with_max_versions(500, || {
        let dir = tempfile::tempdir().unwrap();
        let eng = with_txn_spill_bytes(64 << 10, || open(dir.path()));
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, sql);
        check(&mut s);
        run(&mut s, "COMMIT");
        check(&mut s);
        drop(s);
        eng.shutdown();
        drop(eng);
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        check(&mut s);
    });
}

#[test]
fn bulk_insert_after_ctas() {
    let _guard = CTAS_LOCK.lock().unwrap();
    check_bulk_rewrite("CREATE TABLE src (id int, v int);
        INSERT INTO src SELECT i, i FROM generate_series(1, 10000) i;
        BEGIN;
        CREATE TABLE t AS SELECT * FROM src;
        CREATE INDEX t_id ON t (id);
        INSERT INTO t SELECT i, i FROM generate_series(10001, 20000) i", &["t"], 20000, 1);
}

#[test]
fn bulk_insert_before_alter() {
    // Prior writes force the full rewrite. As the first write of a new
    // transaction ALTER can replace just the heap and keep the index.
    for boundary in ["", "COMMIT;\nBEGIN;\n"] {
        check_bulk_rewrite(&format!("CREATE TABLE t (id int, v int);
            CREATE INDEX t_id ON t (id);
            BEGIN;
            INSERT INTO t SELECT i, i FROM generate_series(1, 10000) i;
            {boundary}ALTER TABLE t ALTER COLUMN v TYPE bigint USING v::bigint * 2"), &["t"], 10000, 2);
    }
}

#[test]
fn bulk_insert_after_alter_and_rollback() {
    check_bulk_rewrite("CREATE TABLE t (id int, v int);
        CREATE INDEX t_id ON t (id);
        INSERT INTO t SELECT i, i FROM generate_series(1, 10000) i;
        BEGIN;
        ALTER TABLE t ALTER COLUMN v TYPE bigint USING v::bigint * 2;
        SAVEPOINT sp;
        INSERT INTO t SELECT i, -i FROM generate_series(10001, 20000) i;
        ROLLBACK TO sp;
        RELEASE sp;
        INSERT INTO t SELECT i, i * 2 FROM generate_series(10001, 20000) i", &["t"], 20000, 2);
}

#[test]
fn bulk_insert_before_ctas() {
    let _guard = CTAS_LOCK.lock().unwrap();
    check_bulk_rewrite("CREATE TABLE src (id int, v int);
        CREATE INDEX src_id ON src (id);
        BEGIN;
        INSERT INTO src SELECT i, i FROM generate_series(1, 10000) i;
        CREATE TABLE t AS SELECT * FROM src;
        CREATE INDEX t_id ON t (id)", &["src", "t"], 10000, 1);
}

/// CTAS as a transaction's first write also emits each insert for logical decoding.
#[test]
fn create_table_as_decoding() {
    with_max_versions(10, || {
        let dir = tempfile::tempdir().unwrap();
        let eng = Engine::open(EngineOptions { settings: vec![("wal_level".into(), "logical".into())], ..options(dir.path()) }).unwrap();
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE src (id int);
            INSERT INTO src SELECT i FROM generate_series(1, 100) i;
            SELECT 'init' FROM pg_create_logical_replication_slot('td', 'test_decoding');
            BEGIN;
            CREATE TABLE dst AS SELECT * FROM src;
            COMMIT");
        let changes = rows(&mut s, "SELECT data FROM pg_logical_slot_get_changes('td', NULL, NULL, 'include-xids', '0', 'skip-empty-xacts', '1')");
        assert_eq!(changes.iter().filter(|r| r.contains("table public.dst: INSERT:")).count(), 100, "{changes:?}");
    });
}

/// A whole-table reload followed by statistics and a primary key build.
/// Maintenance leaves cold blocks for the first query to cache.
#[test]
fn reload_maintenance_keeps_the_heap_out_of_cache() {
    use pg_engine::storage::{keys, take_reads};
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, "CREATE TABLE r (id int NOT NULL, pad text) WITH (autovacuum_enabled = off);
        BEGIN;
        TRUNCATE r;
        INSERT INTO r SELECT i, repeat('x', 100) FROM generate_series(1, 12000) i;
        COMMIT;
        VACUUM ANALYZE r;
        ALTER TABLE r ADD PRIMARY KEY (id)");
    let oid = table_oid(&mut s, "r");
    let store = &s.state.db.store;
    let start = keys::index_prefix(oid, 0);
    let read = || {
        take_reads();
        let scan = store.scan(&start, &keys::prefix_end(&start), store.visible_ts());
        for row in scan { row.unwrap(); }
        take_reads().iter().any(|&(t, ix, _, _)| t == oid && ix == 0)
    };
    assert!(read(), "cold after maintenance");
    assert!(!read(), "cached after the first scan");
    assert_eq!(rows(&mut s, "SELECT length(pad) FROM r WHERE id = 10000"), ["[Int4(100)]"]);
}

/// A generated load and small inserts in both neighbouring tables in one transaction.
/// The rows and primary index are each linked whole, with no overlapping buffer file
/// to make compaction rewrite them. A cursor sees the pre-load snapshot.
#[test]
fn generated_load_between_small_writes() {
    let dir = tempfile::tempdir().unwrap();
    let eng = with_txn_spill_bytes(8 << 20, || open(dir.path()));
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, "CREATE TABLE a (n int);\nCREATE TABLE b (n int PRIMARY KEY, pad text);\nCREATE TABLE c (n int)");
    let store = s.state.db.store.clone();
    store.flush_memtables().unwrap();
    store.compact().unwrap();
    run(&mut s, "BEGIN;\nINSERT INTO a VALUES (1);\nINSERT INTO c VALUES (3);\nDECLARE old_b CURSOR FOR SELECT count(*) FROM b");
    run(&mut s, "INSERT INTO b SELECT i, repeat('x', 100) FROM generate_series(1, 12000) i");
    assert_eq!(rows(&mut s, "FETCH old_b"), ["[Int8(0)]"]);
    assert_eq!(rows(&mut s, "SELECT sum(n) FROM b"), ["[Int8(72006000)]"]);
    run(&mut s, "COMMIT");
    store.flush_all().unwrap();
    store.place_linked().unwrap();
    store.compact().unwrap();
    let manifest: serde_json::Value = serde_json::from_slice(&std::fs::read(store.dir().join("MANIFEST")).unwrap()).unwrap();
    let linked = manifest["l1"].as_array().unwrap().iter().filter(|f| f["entries"] == 12000 && f["commit_ts"].is_number()).count();
    assert_eq!(linked, 2, "{manifest}");
    drop(store);
    drop(s);
    eng.shutdown();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    assert_eq!(rows(&mut s, "SELECT a.n, b.n, c.n FROM a, b, c WHERE b.n = 12000"), ["[Int4(1), Int4(12000), Int4(3)]"]);
    assert_eq!(rows(&mut s, "SELECT count(*), sum(n) FROM b"), ["[Int8(12000), Int8(72006000)]"]);
}

/// Keep the heap and all four btrees modelled. Alternate short and
/// external values around the signed key boundary, including a value
/// bigger than a spill, then fetch the heap rows through the primary key.
#[test]
fn fresh_integer_keys_and_toast() {
    let dir = tempfile::tempdir().unwrap();
    let eng = with_txn_spill_bytes(64 << 10, || open(dir.path()));
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, "CREATE TABLE ik(i smallint PRIMARY KEY, b bigint, d date, k integer, v text);
        CREATE INDEX ik_b ON ik(b DESC NULLS LAST);
        CREATE INDEX ik_d ON ik(d);
        CREATE INDEX ik_k ON ik(k) INCLUDE (i);
        INSERT INTO ik SELECT g, CASE WHEN g % 17 <> 0 THEN -10000000000::bigint*g END, date '2000-01-01'+g, -g,
          CASE WHEN g = 2 THEN repeat('w',70000) WHEN g % 1000 = 0 THEN repeat('b',4096) ELSE 'r' || g END
          FROM generate_series(-6000,5999) g;
        VACUUM ANALYZE ik;");
    // PostgreSQL 18.6 packs the ascending smallint and date keys alike.
    assert_eq!(rows(&mut s, "SELECT relpages FROM pg_class WHERE relname IN ('ik_pkey', 'ik_d')"),
               ["[Int4(35)]", "[Int4(35)]"]);
    drop(s);
    eng.shutdown();
    drop(eng);
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, "SET enable_seqscan = off;
        SET enable_bitmapscan = off");
    assert_eq!(rows(&mut s, "SELECT i, length(v) FROM ik WHERE i BETWEEN -1 AND 3 ORDER BY i"), [
        "[Int2(-1), Int4(3)]", "[Int2(0), Int4(4096)]", "[Int2(1), Int4(2)]",
        "[Int2(2), Int4(70000)]", "[Int2(3), Int4(2)]",
    ]);
    assert_eq!(rows(&mut s, "SELECT count(*) FROM ik WHERE b IS NULL"), ["[Int8(705)]"]);
}

/// NULLs skip locking but still need distinct entries. Vary the length and
/// direction of the second unique key, with a nonunique index between them.
#[test]
fn fresh_unique_prefixes() {
    let dir = tempfile::tempdir().unwrap();
    with_max_versions(500, || {
        let eng = with_txn_spill_bytes(64 << 10, || open(dir.path()));
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE uk(id int PRIMARY KEY, grp int, code text);
            CREATE INDEX uk_grp ON uk(grp);
            CREATE UNIQUE INDEX uk_code ON uk(code DESC NULLS LAST, grp);
            INSERT INTO uk SELECT g, g % 7, CASE WHEN g % 5 <> 0 THEN repeat('x', g % 90) || g END
                FROM generate_series(1, 12000) g;
            VACUUM ANALYZE uk");
        drop(s);
        eng.shutdown();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        same_both_ways(&mut s, &[
            "SELECT id FROM uk WHERE id BETWEEN 9990 AND 10010 ORDER BY id",
            "SELECT count(*), sum(grp) FROM uk WHERE code IS NULL",
            "SELECT code, grp FROM uk WHERE code >= 'xxxx' ORDER BY code DESC NULLS LAST, grp LIMIT 50",
        ]);
        assert_eq!(s.query("INSERT INTO uk VALUES (12001, 1, 'x1')").unwrap_err().code, "23505");
    });
}

/// An INSERT … SELECT from another table into unique indexes empty as it starts takes COPY's
/// checks (`dml::FreshUnique`, `SELECT_FRESH`) and its sink: a duplicate among its own rows
/// fails with the key and leaves no row; it waits for another transaction writing one of its
/// keys, fails when that one commits and goes in when it rolls back, as PostgreSQL's
/// _bt_check_unique does; its rows then read the same through the table and both indexes.
#[test]
fn insert_select_into_fresh_unique_index() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, "CREATE TABLE fs (id int PRIMARY KEY, a int NOT NULL);\nCREATE INDEX fs_a ON fs (a);\nCREATE TABLE fs_src (id int, a int);\nINSERT INTO fs_src SELECT g, g % 101 FROM generate_series(1, 12000) g");
    let fresh = || pg_engine::exec::dml::SELECT_FRESH.load(Ordering::Relaxed);
    // (A duplicate among the statement's own rows.)
    run(&mut s, "INSERT INTO fs_src VALUES (5000, 1)");
    let f0 = fresh();
    let e = s.query("INSERT INTO fs SELECT id, a FROM fs_src").map(|_| ()).map_err(|e| format!("{e:?}")).unwrap_err();
    assert!(e.contains("duplicate key value violates unique constraint \\\"fs_pkey\\\"") && e.contains("Key (id)=(5000) already exists."), "{e}");
    assert!(fresh() > f0, "the INSERT … SELECT took FreshUnique");
    assert_eq!(rows(&mut s, "SELECT count(*) FROM fs"), ["[Int8(0)]"]);
    run(&mut s, "DELETE FROM fs_src WHERE id = 5000 AND a = 1");
    for commit in [true, false] {
        let mut w = eng.connect(2, "postgres", "postgres", "t").unwrap();
        run(&mut w, "BEGIN;\nINSERT INTO fs VALUES (11000, 7)");
        let e2 = eng.clone();
        let ins = std::thread::spawn(move || {
            let mut c = e2.connect(3, "postgres", "postgres", "t").unwrap();
            c.query("INSERT INTO fs SELECT id, a FROM fs_src").map(|_| ()).map_err(|e| format!("{e:?}"))
        });
        // (Until the INSERT waits for the key; whenever the writer ends, the answer is the same.)
        for _ in 0..200 {
            if rows(&mut s, "SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'Lock'") == ["[Int8(1)]"] {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        run(&mut w, if commit { "COMMIT" } else { "ROLLBACK" });
        let r = ins.join().unwrap();
        if commit {
            let e = r.unwrap_err();
            assert!(e.contains("duplicate key value violates unique constraint \\\"fs_pkey\\\"") && e.contains("Key (id)=(11000) already exists."), "{e}");
            assert_eq!(rows(&mut s, "SELECT count(*), sum(a) FROM fs"), ["[Int8(1), Int8(7)]"]);
        } else {
            r.unwrap();
            assert_eq!(rows(&mut s, "SELECT count(*), sum(id) FROM fs"), ["[Int8(12000), Int8(72006000)]"]);
            run(&mut s, "SET enable_seqscan = off");
            assert_eq!(rows(&mut s, "SELECT count(*) FROM fs WHERE id > 0"), ["[Int8(12000)]"]);
            assert_eq!(rows(&mut s, "SELECT count(*) FROM fs WHERE a >= 0"), ["[Int8(12000)]"]);
            run(&mut s, "RESET enable_seqscan");
        }
        run(&mut s, "TRUNCATE fs");
    }
}

/// A DELETE nothing reads the rows of goes in batches (`dml::BulkDelete`): its rows locked a
/// batch at a time where nothing can conflict, one another transaction holds waited for in
/// its place, one another transaction changed meanwhile rechecked (READ COMMITTED), one it
/// deleted skipped. A snapshot from before reads every row; the counts, dead tuples, sizes,
/// TIDs of the rows inserted after and index-only reads are a DELETE's one row at a time
/// (an AFTER ROW trigger's, its index entries deferred as well), modelled and past the model.
#[test]
fn bulk_delete_batches() {
    let dir = tempfile::tempdir().unwrap();
    let eng = with_txn_spill_bytes(1 << 20, || open(dir.path()));
    let batched = || pg_engine::exec::dml::BULK_DELETE_ROWS.load(Ordering::Relaxed);
    for max in [500, 400_000] {
        with_max_versions(max, || {
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            for t in ["bd_a", "bd_b"] {
                run(&mut s, &format!("CREATE TABLE {t} (id int PRIMARY KEY, a int NOT NULL, b text) WITH (autovacuum_enabled = off);
                     CREATE INDEX {t}_a ON {t} (a) WHERE a > 1;
                     INSERT INTO {t} SELECT g, g % 7, 'v' || g FROM generate_series(1, 6000) g;
                     UPDATE {t} SET b = b || 'u' WHERE id % 2 = 0;
                     SELECT pg_stat_force_next_flush();
                     VACUUM ANALYZE {t}"));
            }
            run(&mut s, "CREATE FUNCTION bd_noop() RETURNS trigger LANGUAGE plpgsql AS $$BEGIN RETURN NULL; END$$;
                 CREATE TRIGGER bd_b_after AFTER DELETE ON bd_b FOR EACH ROW EXECUTE FUNCTION bd_noop()");
            // Another transaction holds row 4006 (a = 2), past the first 2,048 rows the DELETE
            // locks one at a time; changes row 4503 (a = 2) to a = 1 (out of the DELETE's
            // condition) and deletes row 4510, both after it.
            let mut w = eng.connect(2, "postgres", "postgres", "t").unwrap();
            let mut old = eng.connect(3, "postgres", "postgres", "t").unwrap();
            run(&mut old, "BEGIN ISOLATION LEVEL REPEATABLE READ");
            let before = rows(&mut old, "SELECT count(*), sum(id), sum(a) FROM bd_a");
            for t in ["bd_a", "bd_b"] {
                run(&mut w, &format!("BEGIN;\nUPDATE {t} SET b = 'w' WHERE id = 4006;\nUPDATE {t} SET a = 1 WHERE id = 4503;\nDELETE FROM {t} WHERE id = 4510"));
                let (e2, n) = (eng.clone(), batched());
                let sql = format!("DELETE FROM {t} WHERE a >= 2");
                let del = std::thread::spawn(move || {
                    with_max_versions(max, || {
                        let mut c = e2.connect(4, "postgres", "postgres", "t").unwrap();
                        let r = c.query(&sql).map_err(|e| format!("{e:?}"))?;
                        Ok::<_, String>(format!("{:?}", r.last().map(|r| &r.tag)))
                    })
                });
                for _ in 0..400 {
                    if rows(&mut s, "SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'Lock'") == ["[Int8(1)]"] {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
                run(&mut w, "SELECT pg_stat_force_next_flush();\nCOMMIT");
                // (4,285 rows of a >= 2, less 4503 and 4510.)
                let tag = del.join().unwrap().unwrap();
                assert!(tag.contains("DELETE 4283"), "{t}: {tag}");
                // (Other tests' DELETEs count too: only bd_a's rows are known to be among them.)
                if t == "bd_a" {
                    assert!(batched() >= n + 4283, "{t}");
                }
                assert_eq!(rows(&mut s, &format!("SELECT count(*) FROM {t} WHERE id IN (4006, 4503, 4510)")), ["[Int8(1)]"]);
            }
            assert_eq!(rows(&mut old, "SELECT count(*), sum(id), sum(a) FROM bd_a"), before);
            run(&mut old, "COMMIT");
            let same = |s: &mut Session, q: &str| {
                let a = rows(s, &q.replace("TBL", "bd_a"));
                assert_eq!(a, rows(s, &q.replace("TBL", "bd_b")), "{max}: {q}");
            };
            same(&mut s, "SELECT n_tup_del, n_dead_tup, n_live_tup FROM pg_stat_user_tables WHERE relname = 'TBL'");
            run(&mut s, "VACUUM bd_a;\nVACUUM bd_b;\nINSERT INTO bd_a SELECT g, g % 7, 'n' FROM generate_series(10001, 10500) g;\nINSERT INTO bd_b SELECT g, g % 7, 'n' FROM generate_series(10001, 10500) g");
            // (Past the model a row's TID is its table's estimate's, by its key: compared where
            // the model places them.)
            if max > 500 {
                same(&mut s, "SELECT md5(string_agg(ctid::text, ',' ORDER BY id)), count(*), sum(a) FROM TBL");
            }
            same(&mut s, "SELECT count(*), sum(id), sum(a), sum(length(b)) FROM TBL");
            same(&mut s, "SELECT pg_relation_size('TBL'), pg_relation_size('TBL_a'), pg_relation_size('TBL_pkey'), relpages, reltuples FROM pg_class WHERE relname = 'TBL'");
            // (Index-only scans read the entries past the model.)
            if max == 500 {
                same_both_ways(&mut s, &["SELECT count(*), sum(a) FROM bd_a WHERE a > 1", "SELECT count(*), sum(id) FROM bd_a WHERE id > 0"]);
            }
            run(&mut s, "DROP TABLE bd_a;\nDROP TABLE bd_b;\nDROP FUNCTION bd_noop()");
        });
    }
}

/// A bulk DELETE whose scan writes the rows it leaves as the table's file (`storage::rewrite`:
/// every other row was updated before, so the compaction its deletions force would read the
/// table again to write them). The file goes in once the commit's snapshot is gone: the rows
/// by sequential scan and through both indexes are the ones left, with the UPDATE's values.
/// A transaction that writes the table again after its DELETE drops its rewrite at commit,
/// and under a REPEATABLE READ snapshot from before a DELETE, which reads every row until it
/// ends, none goes in (the compaction merges as before); the rows are right each time, and
/// after a restart.
#[test]
fn bulk_delete_rewrites_the_table() {
    use pg_engine::storage::rewrite::with_limits;
    let dir = tempfile::tempdir().unwrap();
    let eng = with_txn_spill_bytes(1 << 20, || open(dir.path()));
    // (This engine's rewrites, put in place and given up: the process's counts take the
    // tests running beside it too.)
    let installed_now = || eng.rewrite_counts_for_test().0;
    let dropped_now = || eng.rewrite_counts_for_test().1;
    const Q: &str = "SELECT count(*), sum(id), sum(c)::bigint FROM rw";
    // (The rows there should be: id and c.)
    let state = |m: &[(i64, i64)]| vec![format!("[Int8({}), Int8({}), Int8({})]", m.len(), m.iter().map(|r| r.0).sum::<i64>(), m.iter().map(|r| r.1).sum::<i64>())];
    // (The UPDATE's versions over the table's files, in L0, with nothing else above the
    // last level: what the load and earlier statements left was compacted first. Else a
    // compaction the earlier L0 files made due could merge the UPDATE's file into the table,
    // and the DELETE's compaction would only mark it: no rewrite. And the store's background
    // work on it done: a rewrite starts only then.)
    let update = |s: &mut Session, m: &mut Vec<(i64, i64)>| {
        eng.compact_for_test().unwrap();
        run(s, "UPDATE rw SET c = c + 1 WHERE id % 2 = 0");
        m.iter_mut().filter(|r| r.0 % 2 == 0).for_each(|r| r.1 += 1);
        let waited = std::time::Instant::now();
        while eng.background_running_for_test() && waited.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    let by_index = |s: &mut Session, m: &[(i64, i64)]| {
        same_both_ways(s, &["SELECT count(*), sum(a) FROM rw WHERE a >= 0", "SELECT count(*), sum(id) FROM rw WHERE id > 0"]);
        assert_eq!(rows(s, "SELECT count(*), sum(id) FROM rw WHERE id > 0"), [format!("[Int8({}), Int8({})]", m.len(), m.iter().map(|r| r.0).sum::<i64>())]);
    };
    // (20,000 rows as a table of a million: `with_limits`. Wide ones: an UPDATE's file of
    // 10,000 is past the megabyte of small files a compaction merges at once.)
    let go = || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE rw (id int NOT NULL, a int NOT NULL, b text, c float8) WITH (autovacuum_enabled = off);
             INSERT INTO rw SELECT g, g % 7, md5(g::text) || md5((g + 1)::text) || md5((g + 2)::text), g FROM generate_series(1, 20000) g;
             CREATE INDEX rw_a ON rw (a);
             CREATE UNIQUE INDEX rw_id ON rw (id)");
        let mut m: Vec<(i64, i64)> = (1..=20_000).map(|g| (g, g)).collect();
        // Its file goes in.
        update(&mut s, &mut m);
        let installed = installed_now();
        let batched = pg_engine::exec::dml::BULK_DELETE_ROWS.load(Ordering::Relaxed);
        let r = s.query("DELETE FROM rw WHERE id % 4 = 1").unwrap();
        assert!(format!("{:?}", r.last().map(|r| &r.tag)).contains("DELETE 5000"));
        assert!(pg_engine::exec::dml::BULK_DELETE_ROWS.load(Ordering::Relaxed) >= batched + 5_000);
        m.retain(|r| r.0 % 4 != 1);
        assert_eq!(rows(&mut s, Q), state(&m));
        for _ in 0..800 {
            if installed_now() > installed {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(installed_now(), installed + 1, "{}", pg_engine::storage::rewrite::last_why());
        assert_eq!(rows(&mut s, Q), state(&m));
        by_index(&mut s, &m);
        run(&mut s, "SELECT pg_stat_force_next_flush()");
        assert_eq!(rows(&mut s, "SELECT n_tup_del FROM pg_stat_user_tables WHERE relname = 'rw'"), ["[Int8(5000)]"]);
        // The transaction writes the table again after its DELETE: no rewrite at its commit.
        update(&mut s, &mut m);
        let (dropped, installed) = (dropped_now(), installed_now());
        run(&mut s, "BEGIN;\nDELETE FROM rw WHERE id % 4 = 2;\nINSERT INTO rw VALUES (20002, 1, 'n', 5);\nCOMMIT");
        m.retain(|r| r.0 % 4 != 2);
        m.push((20_002, 5));
        assert_eq!((dropped_now(), installed_now()), (dropped + 1, installed));
        assert_eq!(rows(&mut s, Q), state(&m));
        by_index(&mut s, &m);
        // So does a second DELETE of its rows in the transaction (its file holds them).
        update(&mut s, &mut m);
        let dropped = dropped_now();
        run(&mut s, "BEGIN;\nDELETE FROM rw WHERE id % 8 = 4;\nDELETE FROM rw WHERE id % 8 = 0;\nCOMMIT");
        m.retain(|r| r.0 % 4 != 0);
        assert!(dropped_now() > dropped);
        assert_eq!(installed_now(), installed);
        assert_eq!(rows(&mut s, Q), state(&m));
        by_index(&mut s, &m);
        // A snapshot from before the DELETE is held: it reads every row, and no file goes in.
        update(&mut s, &mut m);
        let mut old = eng.connect(2, "postgres", "postgres", "t").unwrap();
        run(&mut old, "BEGIN ISOLATION LEVEL REPEATABLE READ");
        assert_eq!(rows(&mut old, Q), state(&m));
        let before = m.clone();
        run(&mut s, "DELETE FROM rw WHERE id % 4 = 3");
        m.retain(|r| r.0 % 4 != 3);
        assert_eq!(rows(&mut old, Q), state(&before));
        // (Past the compaction's wait for the commit's own snapshot: its merge is done, or
        // under way.)
        std::thread::sleep(Duration::from_millis(700));
        assert_eq!(rows(&mut old, Q), state(&before));
        assert_eq!(installed_now(), installed);
        run(&mut old, "COMMIT");
        assert_eq!(rows(&mut s, Q), state(&m));
        by_index(&mut s, &m);
        run(&mut s, "VACUUM rw");
        assert_eq!(rows(&mut s, Q), state(&m));
        m
    };
    let m = with_max_versions(500, || with_limits(2048, 2048, go));
    eng.shutdown();
    let eng = open(dir.path());
    with_max_versions(500, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        assert_eq!(rows(&mut s, Q), state(&m));
        by_index(&mut s, &m);
    });
}

/// pg_stat_user_tables' update counts of a table, modelled (agent 324) and too big to model
/// (the pages its estimate keeps of the updates, `sizing::estpages`, agent 331): an update
/// whose new version fits on its old one's page after the on-access prune is HOT, one that
/// doesn't goes to another page (n_tup_newpage_upd), the prune reclaims dead HOT versions
/// (n_dead_tup), and after a VACUUM a new version that doesn't fit goes to a page the VACUUM
/// freed. The counts are PostgreSQL 18.6's for the same statements.
#[test]
fn update_counts() {
    for big in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let go = || {
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            let counts = |s: &mut Session| {
                run(s, "SELECT pg_stat_force_next_flush()");
                rows(s, "SELECT n_tup_hot_upd, n_tup_newpage_upd, n_dead_tup FROM pg_stat_user_tables WHERE relname = 'u'").join("")
            };
            run(&mut s, "CREATE TABLE u (id int PRIMARY KEY, v int, k int, filler char(84)) WITH (autovacuum_enabled = off);\nINSERT INTO u SELECT g, 0, g, '' FROM generate_series(1, 20000) g");
            for i in 1..400 {
                run(&mut s, &format!("UPDATE u SET v = v + 1 WHERE id = {i}"));
            }
            assert_eq!(counts(&mut s), "[Int8(385), Int8(14), Int8(21)]", "big {big}");
            for _ in 0..10 {
                run(&mut s, "UPDATE u SET v = v + 1 WHERE id = 5000");
            }
            assert_eq!(counts(&mut s), "[Int8(394), Int8(15), Int8(31)]", "big {big}");
            run(&mut s, "DROP TABLE u;\nCREATE TABLE u (id int PRIMARY KEY, v int, k int, filler char(84)) WITH (autovacuum_enabled = off);\nINSERT INTO u SELECT g, 0, g, '' FROM generate_series(1, 20000) g");
            let each = |s: &mut Session, at: i32| {
                for p in 0..20 {
                    run(s, &format!("UPDATE u SET v = v + 1 WHERE id = {}", 61 * p + at));
                }
            };
            each(&mut s, 1);
            each(&mut s, 2);
            assert_eq!(counts(&mut s), "[Int8(20), Int8(20), Int8(40)]", "big {big}");
            run(&mut s, "VACUUM u");
            each(&mut s, 1);
            each(&mut s, 2);
            assert_eq!(counts(&mut s), "[Int8(39), Int8(41), Int8(34)]", "big {big}");
        };
        if big { with_max_versions(5000, go) } else { go() }
    }
}

/// A bitmap heap scan of a table past the model selecting many of its rows, read as a dense
/// scan (`dense_bitmap_scan`), is counted as it begins, as PostgreSQL 18.6's bitmap index scan
/// counts at its first fetch (_bt_first): never fetched (a hash join's outer side over an empty
/// inner side) it counts nothing, fetched once. An SP-GiST bitmap index scan with constant keys
/// counts as its plan starts (spgrescan, from ExecInitBitmapIndexScan), fetched or not. One
/// whose key runs something (an InitPlan calling nextval()) takes no dense read, whose
/// decision would evaluate the key as it opens: never fetched, the InitPlan doesn't run (the
/// sequence not called), as 18.6 evaluates run-time keys at the first fetch; fetched, once.
#[test]
fn bitmap_scans_past_the_model_count_as_they_begin() {
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    with_max_versions(5000, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(
            &mut s,
            "CREATE TABLE bd (id int PRIMARY KEY, k int, v int, t text) WITH (autovacuum_enabled = off);
             INSERT INTO bd SELECT i, i % 500, i % 1000, 'w' || (i % 300) FROM generate_series(1, 20000) i;
             CREATE INDEX bd_v ON bd (v);
             CREATE INDEX bd_t ON bd USING spgist (t);
             CREATE TABLE be (id int PRIMARY KEY, k int);
             ANALYZE bd;
             ANALYZE be;
             CREATE TEMP TABLE bs (name text, n bigint);
             SET max_parallel_workers_per_gather = 0;
             SET enable_seqscan = off;
             SET enable_indexscan = off;
             SET enable_indexonlyscan = off",
        );
        // (Each index's scans counted by `sql`.)
        let scans = |s: &mut Session, sql: &str| -> String {
            run(s, "SELECT pg_stat_force_next_flush();\nDELETE FROM bs;\nINSERT INTO bs SELECT indexrelname, idx_scan FROM pg_stat_user_indexes WHERE relname = 'bd'");
            rows(s, sql);
            rows(s, "SELECT pg_stat_force_next_flush()");
            rows(s, "SELECT string_agg(i.indexrelname || '=' || (i.idx_scan - b.n), ',' ORDER BY i.indexrelname) FROM pg_stat_user_indexes i JOIN bs b ON b.name = i.indexrelname WHERE i.indexrelname <> 'bd_pkey'").concat()
        };
        let never = "SELECT count(*) FROM bd a JOIN be e ON e.k = a.k WHERE a.v < 100";
        let plan = rows(&mut s, &format!("EXPLAIN (COSTS OFF) {never}")).join("\n");
        assert!(plan.contains("Bitmap Heap Scan on bd"), "{plan}");
        let dense = pg_engine::exec::scan::DENSE_BITMAPS.load(Ordering::Relaxed);
        // (`v < 100` falls in the histogram's first bucket: planning, get_actual_variable_range
        // reads bd_v's actual minimum, one more scan of it, as 18.6 counts (1 never fetched, 2
        // fetched).)
        assert_eq!(scans(&mut s, never), r#"[Text("bd_t=0,bd_v=1")]"#, "never fetched");
        assert!(pg_engine::exec::scan::DENSE_BITMAPS.load(Ordering::Relaxed) > dense, "read as a dense scan");
        assert_eq!(scans(&mut s, "SELECT count(*) FROM bd WHERE v < 100"), r#"[Text("bd_t=0,bd_v=2")]"#, "fetched");
        let spg = "SELECT count(*) FROM bd a JOIN be e ON e.k = a.k WHERE a.t = 'w7'";
        let plan = rows(&mut s, &format!("EXPLAIN (COSTS OFF) {spg}")).join("\n");
        assert!(plan.contains("Bitmap Index Scan on bd_t"), "{plan}");
        assert_eq!(scans(&mut s, spg), r#"[Text("bd_t=1,bd_v=0")]"#, "SP-GiST, never fetched");
        run(&mut s, "CREATE SEQUENCE bseq");
        let seq = |s: &mut Session| rows(s, "SELECT last_value || ',' || is_called FROM bseq").concat();
        let rk = "SELECT count(*) FROM bd a JOIN be e ON e.k = a.k WHERE a.v < (SELECT nextval('bseq')::int * 100)";
        let plan = rows(&mut s, &format!("EXPLAIN (COSTS OFF) {rk}")).join("\n");
        assert!(plan.contains("Bitmap Heap Scan on bd"), "{plan}");
        // (The counter is the process's, shared with tests running alongside: the sequence says
        // whether the key ran.)
        assert_eq!(rows(&mut s, rk).concat(), "[Int8(0)]");
        assert_eq!(seq(&mut s), r#"[Text("1,false")]"#, "a never fetched scan's InitPlan ran");
        assert_eq!(rows(&mut s, "SELECT count(*) FROM bd WHERE v < (SELECT nextval('bseq')::int * 100)").concat(), "[Int8(2000)]");
        assert_eq!(seq(&mut s), r#"[Text("1,true")]"#, "fetched, its InitPlan runs once");
    });
}

/// An index scan of a table past the model whose key runs something (an InitPlan:
/// `deferred_keys`) binds its keys at its first read, before deciding on parallel workers: a
/// wide range (90% of the rows) reads with workers, a narrow one (20 rows) without, as the
/// range-size check decides for a scan whose keys were bound as it opened, a constant key's
/// wide range the control (agent 356's review). The range's size is measured from storage:
/// a file's blocks whole, a memtable's entries exact (`Store::range_at_least`), so the rows are
/// flushed and compacted first, the same files whatever the background did (a train under
/// load once had the narrow range in a file, a block past the old 8 kB threshold).
#[test]
fn deferred_keys_bind_before_the_parallel_decision() {
    use pg_engine::exec::scan::PAR_INDEX_WORKERS;
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    with_max_versions(5000, || {
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(
            &mut s,
            "CREATE TABLE pd (id int PRIMARY KEY, v int, t text) WITH (autovacuum_enabled = off);
             INSERT INTO pd SELECT i, i % 1000, 'w' || i FROM generate_series(1, 20000) i;
             CREATE INDEX pd_v ON pd (v);
             CREATE TABLE pz (x int);
             INSERT INTO pz VALUES (900), (3);
             ANALYZE pd;
             ANALYZE pz;
             SET enable_seqscan = off;
             SET enable_bitmapscan = off;
             SET enable_indexonlyscan = off;
             SET min_parallel_index_scan_size = '128kB'",
        );
        let store = s.state.db.store.clone();
        store.flush_memtables().unwrap();
        store.compact().unwrap();
        // (min_parallel_index_scan_size at 128 kB: the wide range's blocks are past it, the
        // narrow one's one or two blocks aren't (four times their stored bytes); at its default this
        // table's ranges all read too little for workers.)
        let workers = || PAR_INDEX_WORKERS.with(|c| c.get());
        let before = workers();
        assert_eq!(rows(&mut s, "SELECT count(*), sum(id) FROM pd WHERE v < 900").concat(), "[Int8(18000), Int8(179111000)]");
        assert!(workers() > before, "a constant key's wide range reads with workers");
        let wide = "SELECT count(*), sum(id) FROM pd WHERE v < (SELECT max(x) FROM pz)";
        let plan = rows(&mut s, &format!("EXPLAIN (COSTS OFF) {wide}")).join("\n");
        assert!(plan.contains("Index Scan using pd_v on pd"), "{plan}");
        let before = workers();
        assert_eq!(rows(&mut s, wide).concat(), "[Int8(18000), Int8(179111000)]");
        assert!(workers() > before, "a wide range bound at its first read reads with workers");
        let narrow = "SELECT count(*), sum(id) FROM pd WHERE v = (SELECT min(x) FROM pz)";
        let before = workers();
        assert_eq!(rows(&mut s, narrow).concat(), "[Int8(20), Int8(190060)]");
        assert_eq!(workers(), before, "a narrow range bound at its first read takes no workers");
    });
}

/// A GiST index scan reads through its search structure only where the structure keys its
/// conditions, decided as it opens exactly as the search decides (`search::prepare`): a GiST
/// box scan does (its structure made by a first run, current for the next), a GiST index with
/// no structure (a tsvector's) takes the general route, and neither reads every row as it began
/// (`scan::every_row_checked`, for a structure changed between alone). The rows are the
/// sequential scan's either way. A GiST point_ops scan and a KNN scan of a box (`knn_scan`; a
/// point's KNN is a point_ops scan) read through theirs, begun as they're read. Never fetched (a hash join's outer side over an empty inner side), none of
/// them searches, begins or counts in pg_stat_user_indexes, as PostgreSQL's index scan begins at
/// its first fetch.
#[test]
fn searched_scans_decide_as_the_search_does() {
    use pg_engine::exec::scan::{INDEX_RUNS_BEGUN, SEARCHED_EVERY_ROW, SEARCHED_SCANS};
    let dir = tempfile::tempdir().unwrap();
    let eng = open(dir.path());
    let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
    run(
        &mut s,
        "CREATE TABLE gs (id int PRIMARY KEY, k int, b box, d tsvector, p point) WITH (autovacuum_enabled = off);
         CREATE TABLE ge (id int PRIMARY KEY, k int);
         CREATE INDEX gs_b ON gs USING gist (b);
         CREATE INDEX gs_d ON gs USING gist (d);
         CREATE INDEX gs_p ON gs USING gist (p);
         INSERT INTO gs SELECT i, i % 500, box(point(i % 100, i / 100), point(i % 100 + 1, i / 100 + 1)), to_tsvector('simple', 'w' || (i % 300)), point(i % 100, i / 100) FROM generate_series(1, 5000) i;
         VACUUM ANALYZE gs;
         VACUUM ANALYZE ge",
    );
    // (Each query, whether it read through the structure.)
    let queries = [("SELECT count(*), sum(id) FROM gs WHERE b && box '((10,10),(20,20))'", true), ("SELECT count(*), sum(id) FROM gs WHERE d @@ 'w7'::tsquery", false)];
    let seq: Vec<Vec<String>> = queries.iter().map(|(q, _)| rows(&mut s, q)).collect();
    run(&mut s, "SET enable_seqscan = off;\nSET enable_bitmapscan = off");
    for ((q, searched), want) in queries.iter().zip(&seq) {
        let plan = rows(&mut s, &format!("EXPLAIN (COSTS OFF) {q}")).join("\n");
        assert!(plan.contains("Index Scan using"), "{q}: {plan}");
        assert_eq!(&rows(&mut s, q), want, "{q}: first");
        let (scans, every) = (SEARCHED_SCANS.load(Ordering::Relaxed), SEARCHED_EVERY_ROW.load(Ordering::Relaxed));
        assert_eq!(&rows(&mut s, q), want, "{q}");
        assert_eq!(SEARCHED_SCANS.load(Ordering::Relaxed) > scans, *searched, "{q}: read through its structure");
        assert_eq!(SEARCHED_EVERY_ROW.load(Ordering::Relaxed), every, "{q}: read every row as it began");
    }
    // A point_ops scan (a point's KNN is one too) and a KNN scan of a box read through their
    // structures, begun as they're read.
    for (q, ix) in [("SELECT count(*), sum(id) FROM gs WHERE p <@ box '((10,10),(20,20))'", "gs_p"), ("SELECT id FROM gs ORDER BY b <-> point '(3,3)' LIMIT 5", "gs_b")] {
        let plan = rows(&mut s, &format!("EXPLAIN (COSTS OFF) {q}")).join("\n");
        assert!(plan.contains(&format!("Index Scan using {ix}")), "{q}: {plan}");
        rows(&mut s, q);
        let begun = INDEX_RUNS_BEGUN.load(Ordering::Relaxed);
        rows(&mut s, q);
        assert!(INDEX_RUNS_BEGUN.load(Ordering::Relaxed) > begun, "{q}: a point_ops or KNN scan");
    }
    // Each never fetched, the probe side of a hash join over an empty inner side: no search,
    // nothing begun, nothing counted.
    run(&mut s, "SET enable_nestloop = off;\nSET enable_mergejoin = off");
    let idx = |s: &mut Session| rows(s, "SELECT string_agg(indexrelname || '=' || idx_scan, ',' ORDER BY indexrelname) FROM pg_stat_user_indexes WHERE relname = 'gs'").concat();
    for (never, ix) in [
        ("SELECT count(*) FROM gs a JOIN ge e ON e.k = a.k WHERE a.b && box '((10,10),(20,20))'", "gs_b"),
        ("SELECT count(*) FROM gs a JOIN ge e ON e.k = a.k WHERE a.p <@ box '((10,10),(20,20))'", "gs_p"),
        ("SELECT count(*) FROM (SELECT id, k FROM gs ORDER BY b <-> point '(3,3)' LIMIT 10) x JOIN ge e ON e.k = x.k", "gs_b"),
    ] {
        let plan = rows(&mut s, &format!("EXPLAIN (COSTS OFF) {never}")).join("\n");
        assert!(plan.contains("Hash Join") && plan.contains(&format!("Index Scan using {ix}")), "{never}: {plan}");
        rows(&mut s, "SELECT pg_stat_force_next_flush()");
        let (before, scans, begun) = (idx(&mut s), SEARCHED_SCANS.load(Ordering::Relaxed), INDEX_RUNS_BEGUN.load(Ordering::Relaxed));
        assert_eq!(rows(&mut s, never), ["[Int8(0)]"]);
        rows(&mut s, "SELECT pg_stat_force_next_flush()");
        assert_eq!(idx(&mut s), before, "{never}: counted");
        assert_eq!(SEARCHED_SCANS.load(Ordering::Relaxed), scans, "{never}: searched");
        assert_eq!(INDEX_RUNS_BEGUN.load(Ordering::Relaxed), begun, "{never}: begun");
    }
}



/// Rows of varying widths past the model (agent 362's repro, smaller): after three UPDATE
/// passes over the same pages no two rows share a ctid, as without a restart after a clean one,
/// and after one whose estimate's records are the build before `EstHeap::left`'s (refused: the
/// table estimated afresh, its ctids its own still). (Before, an update's page entered the pages
/// record from a guess of rows like the new version: a HOT update took a line pointer a
/// narrower row had.)
#[test]
fn varwidth_rows_keep_ctids_of_their_own_past_the_model() {
    let first = |s: &mut Session| {
        run(s, "CREATE TABLE vy (k text PRIMARY KEY, id int NOT NULL, c float8) WITH (autovacuum_enabled = off);
             INSERT INTO vy SELECT repeat('k', i % 11) || i, i, i / 7.0 FROM generate_series(1, 30000) i;
             UPDATE vy SET c = c + 0.1 WHERE id % 500 = 0");
    };
    let rest = |s: &mut Session| {
        run(s, "UPDATE vy SET c = c + 0.2 WHERE id % 500 = 7;
             UPDATE vy SET c = c + 0.3 WHERE id % 500 IN (0, 7, 64)");
        let r = rows(s, "SELECT count(*), count(DISTINCT ctid), md5(string_agg(id || ':' || ctid::text, ',' ORDER BY id)) FROM vy");
        r.join("\n")
    };
    let unique = |r: &str| r.starts_with("[Int8(30000), Int8(30000),");
    with_max_versions(2000, || {
        let never = {
            let dir = tempfile::tempdir().unwrap();
            let eng = open(dir.path());
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            first(&mut s);
            let r = rest(&mut s);
            drop(s);
            eng.shutdown();
            r
        };
        assert!(unique(&never), "{never}");
        for aged in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let eng = open(dir.path());
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            first(&mut s);
            drop(s);
            eng.shutdown();
            let eng = open(dir.path());
            let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
            if aged {
                estkeep::age_records(&s.state.db);
            }
            let r = rest(&mut s);
            drop(s);
            eng.shutdown();
            if aged {
                assert!(unique(&r), "records of the build before: {r}");
            } else {
                assert_eq!(r, never, "after a clean restart and without one");
            }
        }
    });
}

/// An ALTER PostgreSQL makes without a rewrite leaves a table too big to model its rows' ctids
/// and its sizes, committed or rolled back, and rows written later get theirs after the last.
#[test]
fn alters_without_a_rewrite_keep_the_layout() {
    with_max_versions(100, || {
        let dir = tempfile::tempdir().unwrap();
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut s, "CREATE TABLE t (id int8 PRIMARY KEY, w int8, v varchar(9)) WITH (autovacuum_enabled=off);
            INSERT INTO t SELECT g, g, g FROM generate_series(1, 3000) g;
            UPDATE t SET w = 0 WHERE id % 10 = 0;
            CREATE TABLE was AS SELECT id, ctid AS c FROM t");
        let now = "SELECT count(*) FILTER (WHERE t.ctid = c), pg_relation_size('t'), pg_relation_size('t_pkey'), \
                   (SELECT id FROM t WHERE ctid = '(5,6)') FROM t JOIN was USING (id)";
        let before = rows(&mut s, now);
        assert!(before[0].starts_with("[Int8(3000)"), "{before:?}");
        // (Nothing stored again; the last two do store the rows again.)
        for alter in ["ALTER w TYPE int8", "ALTER v TYPE text", "ALTER v TYPE varchar", "ALTER w TYPE oid USING w::int4", "ADD g int GENERATED ALWAYS AS (1) VIRTUAL"] {
            let rewrites = alter.contains("USING");
            for end in ["ROLLBACK", "COMMIT"] {
                if rewrites && end == "COMMIT" {
                    continue;
                }
                run(&mut s, &format!("BEGIN;\nALTER TABLE t {alter};\n{end}"));
                assert_eq!(rows(&mut s, now), before, "{alter}, {end}");
            }
        }
        run(&mut s, "INSERT INTO t VALUES (3001, 1), (3002, 1)");
        let last = rows(&mut s, "SELECT count(*) FROM t WHERE ctid = ANY (ARRAY(SELECT ctid FROM t WHERE id > 3000)) AND id > 3000 AND ctid > (SELECT max(c) FROM was)");
        assert_eq!(last, ["[Int8(2)]"]);
        drop(s);
        drop(eng);
        let eng = open(dir.path());
        let mut s = eng.connect(1, "postgres", "postgres", "t").unwrap();
        assert_eq!(rows(&mut s, "SELECT count(*), sum(w) FROM t"), rows(&mut s, "SELECT count(id + 0), sum(w + 0) FROM t"));
        assert_eq!(rows(&mut s, "SELECT id FROM t WHERE ctid = '(5,6)'").len(), 1);
    });
}
