//! postgres_fdw over a loopback server (the engine itself), for what the contrib suite's
//! single session can't show: EvalPlanQual rechecks of rows joined to foreign rows under a
//! concurrent update (contrib/postgres_fdw/specs/eval_plan_qual.spec's case), and the
//! results of inherited UPDATE / DELETEs whose foreign members are changed by statements of
//! their own. Expected values are PostgreSQL 18.6's.

use pg_engine::engine::{Engine, EngineOptions};
use pg_engine::server::{AuthMethod, ServerOptions};
use pg_engine::session::Session;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn open(data: &Path) -> Arc<Engine> {
    Engine::open(EngineOptions {
        data_dir: data.to_path_buf(),
        cache_bytes: 4 << 20,
        memtable_bytes: 1 << 20,
        sync: false,
        idle_close: Duration::from_secs(60),
        superuser: "postgres".into(),
        password: None,
        server_files: None,
        server_programs: false,
        shared_preload_libraries: Vec::new(),
        locale: Default::default(),
        outbound: vec!["local".into()],
        max_prepared_transactions: 0,
        auth_files: Default::default(),
        settings: Vec::new(),
    })
    .unwrap()
}

fn run(s: &mut Session, sql: &str) -> Vec<String> {
    let r = s.query(sql).unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    r.last().unwrap().rows.iter().map(|r| format!("{r:?}")).collect()
}

/// An engine serving a loopback server `loopback` (and its user mapping) in database postgres.
fn loopback() -> (tempfile::TempDir, Arc<Engine>) {
    let data = tempfile::tempdir().unwrap();
    let engine = open(data.path());
    let addr = pg_engine::server::spawn(engine.clone(), "127.0.0.1:0", ServerOptions { auth: AuthMethod::Trust }).unwrap();
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, "CREATE EXTENSION postgres_fdw");
    run(
        &mut s,
        &format!("CREATE SERVER loopback FOREIGN DATA WRAPPER postgres_fdw OPTIONS (dbname 'postgres', port '{}')", addr.port()),
    );
    run(&mut s, "CREATE USER MAPPING FOR PUBLIC SERVER loopback");
    (data, engine)
}

/// A row locked under a concurrent update is rechecked with the foreign rows its join read
/// (their row marks' copies, ROW_MARK_COPY), not by reading the foreign rows again: each of
/// the three joined rows comes back with its own foreign row.
#[test]
fn recheck_keeps_foreign_rows() {
    let (_data, engine) = loopback();
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, "CREATE TABLE l (i int, v text)");
    run(&mut s, "CREATE TABLE t (i int, v text)");
    run(&mut s, "CREATE FOREIGN TABLE ft (i int, v text) SERVER loopback OPTIONS (table_name 't')");
    run(&mut s, "INSERT INTO l VALUES (123, 'foo'), (456, 'bar')");
    run(&mut s, "INSERT INTO t SELECT i, to_char(i, 'FM0000') FROM generate_series(1, 1000) i");
    run(&mut s, "BEGIN");
    run(&mut s, "UPDATE l SET v = v || 'x' WHERE i = 123");
    let e = engine.clone();
    let reader = std::thread::spawn(move || {
        let mut r = e.connect(2, "postgres", "postgres", "t").unwrap();
        let q = "SELECT l.i, l.v, ft.i, ft.v FROM l, ft WHERE ft.i BETWEEN l.i AND l.i + 2 AND l.i = 123 FOR UPDATE OF l";
        let plan = run(&mut r, &format!("EXPLAIN (VERBOSE, COSTS OFF) {q}"));
        (plan, run(&mut r, q))
    });
    std::thread::sleep(Duration::from_millis(500));
    run(&mut s, "COMMIT");
    let (plan, mut rows) = reader.join().unwrap();
    assert!(plan.iter().any(|l| l.contains("Output: l.i, l.v, ft.i, ft.v, l.ctid, ft.*")), "{plan:#?}");
    rows.sort();
    assert_eq!(
        rows,
        vec![
            r#"[Int4(123), Text("foox"), Int4(123), Text("0123")]"#,
            r#"[Int4(123), Text("foox"), Int4(124), Text("0124")]"#,
            r#"[Int4(123), Text("foox"), Int4(125), Text("0125")]"#,
        ]
    );
}

/// An inherited UPDATE / DELETE whose foreign member is changed by one remote statement
/// (its Append child's Foreign Update / Delete): the counts, RETURNING rows (the member's
/// tableoid too) and the rows left.
#[test]
fn direct_members() {
    let (_data, engine) = loopback();
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    for q in [
        "CREATE TABLE loct2 (f1 int, f2 int, f3 int)",
        "CREATE TABLE bar (f1 int, f2 int)",
        "CREATE FOREIGN TABLE bar2 (f3 int) INHERITS (bar) SERVER loopback OPTIONS (table_name 'loct2')",
        "INSERT INTO bar VALUES (1, 11), (2, 22)",
        "INSERT INTO bar2 VALUES (3, 33, 33), (4, 44, 44)",
    ] {
        run(&mut s, q);
    }
    let plan = run(&mut s, "EXPLAIN (VERBOSE, COSTS OFF) UPDATE bar SET f2 = f2 + 100 RETURNING *");
    assert!(plan.iter().any(|l| l.contains("Remote SQL: UPDATE public.loct2 SET f2 = (f2 + 100) RETURNING f1, f2")), "{plan:#?}");
    let mut rows = run(&mut s, "UPDATE bar SET f2 = f2 + 100 RETURNING tableoid::regclass::text, *");
    rows.sort();
    assert_eq!(
        rows,
        vec![
            r#"[Text("bar"), Int4(1), Int4(111)]"#,
            r#"[Text("bar"), Int4(2), Int4(122)]"#,
            r#"[Text("bar2"), Int4(3), Int4(133)]"#,
            r#"[Text("bar2"), Int4(4), Int4(144)]"#,
        ]
    );
    let r = s.query("UPDATE bar SET f2 = f2 + 1 WHERE f1 > 1").unwrap();
    assert_eq!(r.last().unwrap().tag, "UPDATE 3");
    run(&mut s, "PREPARE st(int) AS DELETE FROM bar WHERE f1 = $1 RETURNING *");
    assert_eq!(run(&mut s, "EXECUTE st(4)"), vec!["[Int4(4), Int4(145)]"]);
    assert_eq!(run(&mut s, "SELECT f1, f2, f3 FROM loct2 ORDER BY f1"), vec!["[Int4(3), Int4(134), Int4(33)]"]);
    let r = s.query("DELETE FROM bar").unwrap();
    assert_eq!(r.last().unwrap().tag, "DELETE 3");
    assert!(run(&mut s, "SELECT * FROM loct2").is_empty());
}

/// A pushed join whose relation's whole row is read above it fetches that row as one ROW
/// (NULL for a null-extended row), and a value that doesn't convert names the whole-row
/// reference. A locking level with a local relation joins its foreign ones here, under
/// one LockRows over the whole level.
#[test]
fn whole_rows_and_locks_in_joins() {
    let (_data, engine) = loopback();
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    for q in [
        "CREATE TABLE t4 (c1 int, c2 int, c3 text)",
        "CREATE TABLE t5 (c1 int, c2 int, c3 text)",
        "INSERT INTO t4 SELECT i, i + 1, 'A' || i FROM generate_series(1, 6) i",
        "INSERT INTO t5 SELECT i * 2, i * 3, 'B' || i FROM generate_series(1, 3) i",
        "CREATE FOREIGN TABLE f4 (c1 int, c2 int, c3 text) SERVER loopback OPTIONS (table_name 't4')",
        "CREATE FOREIGN TABLE f5 (c1 int, c2 int, c3 text) SERVER loopback OPTIONS (table_name 't5')",
        "CREATE FOREIGN TABLE f4i (c1 int, c2 int, c3 int) SERVER loopback OPTIONS (table_name 't4')",
        "CREATE TABLE l (i int)",
        "INSERT INTO l VALUES (2), (3)",
    ] {
        run(&mut s, q);
    }
    let q = "SELECT f5, f5.c1, f4.c1 FROM f5 LEFT JOIN f4 ON f5.c1 = f4.c1 WHERE f4.c1 BETWEEN 2 AND 4 ORDER BY f5.c1, f4.c1";
    let plan = run(&mut s, &format!("EXPLAIN (VERBOSE, COSTS OFF) {q}"));
    assert!(
        plan.iter().any(|l| l.contains("Remote SQL: SELECT CASE WHEN (r1.*)::text IS NOT NULL THEN ROW(r1.c1, r1.c2, r1.c3) END, r1.c1, r2.c1 FROM")),
        "{plan:#?}"
    );
    assert_eq!(
        run(&mut s, q),
        vec![
            r#"[Record([Int4(2), Int4(3), Text("B1")]), Int4(2), Int4(2)]"#,
            r#"[Record([Int4(4), Int4(6), Text("B2")]), Int4(4), Int4(4)]"#,
        ]
    );
    let e = s.query("SELECT x.a, x FROM f4i x(a, b, c) JOIN f5 ON x.a = f5.c1 WHERE x.a = 2").expect_err("an error");
    assert_eq!(e.message, "invalid input syntax for type integer: \"A2\"");
    assert_eq!(e.context.as_deref(), Some("whole-row reference to foreign table \"x\""));
    let plan = run(&mut s, "EXPLAIN (COSTS OFF) SELECT l.i FROM l, f4, f5 WHERE l.i = f4.c1 AND f4.c1 = f5.c1 FOR UPDATE OF l");
    assert_eq!(plan.first().map(String::as_str), Some(r#"[Text("LockRows")]"#), "{plan:#?}");
}

#[test]
fn recheck_keeps_pushed_join_rows() {
    let (_data, engine) = loopback();
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    for q in [
        "CREATE TABLE l (i int PRIMARY KEY, v text)",
        "CREATE TABLE t1 (i int, v text)",
        "CREATE TABLE t2 (i int, v text)",
        "INSERT INTO l SELECT i, 'local' FROM generate_series(1, 1000) i",
        "INSERT INTO t1 SELECT i, 'a' || i FROM generate_series(1, 100) i",
        "INSERT INTO t2 SELECT i, 'b' || i FROM generate_series(1, 100) i",
        "CREATE FOREIGN TABLE f1 (i int, v text) SERVER loopback OPTIONS (table_name 't1')",
        "CREATE FOREIGN TABLE f2 (i int, v text) SERVER loopback OPTIONS (table_name 't2')",
        // (Rows costly to fetch: PostgreSQL then joins the foreign tables remotely too.)
        "ALTER SERVER loopback OPTIONS (ADD fdw_tuple_cost '10')",
        "ANALYZE l",
        "BEGIN",
        "UPDATE l SET v = 'updated'",
    ] {
        run(&mut s, q);
    }
    let e = engine.clone();
    let reader = std::thread::spawn(move || {
        let mut r = e.connect(2, "postgres", "postgres", "t").unwrap();
        run(&mut r, "SET enable_nestloop = off");
        run(&mut r, "SET enable_hashjoin = off");
        let q = "SELECT l.i, l.v, f1.i, f1.v, f2.v FROM l, f1, f2 WHERE f1.i = f2.i AND l.i = f1.i AND f1.i < 30 AND f2.i < 30 FOR UPDATE OF l";
        let plan = run(&mut r, &format!("EXPLAIN (VERBOSE, COSTS OFF) {q}"));
        (plan, run(&mut r, q))
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while !s.state.db.locks.snapshot().iter().any(|l| l.pid == Some(2) && !l.granted) {
        assert!(Instant::now() < deadline, "reader never waited for the local row");
        std::thread::sleep(Duration::from_millis(10));
    }
    run(&mut s, "UPDATE t1 SET v = 'changed' WHERE i <= 3");
    run(&mut s, "DELETE FROM t2 WHERE i <= 3");
    run(&mut s, "COMMIT");
    let (plan, mut rows) = reader.join().unwrap();
    assert!(plan.iter().any(|l| l.contains("Relations:") && l.contains("f1") && l.contains("f2")), "{plan:#?}");
    rows.sort();
    let mut expected: Vec<_> = (1..30).map(|i| format!(r#"[Int4({i}), Text("updated"), Int4({i}), Text("a{i}"), Text("b{i}")]"#)).collect();
    expected.sort();
    assert_eq!(rows, expected);
}

#[test]
fn declare_opens_foreign_connections_before_fetch() {
    let (_data, engine) = loopback();
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    for q in [
        "CREATE TABLE t (i int)",
        "INSERT INTO t VALUES (1)",
        "CREATE FOREIGN TABLE ft (i int) SERVER loopback OPTIONS (table_name 't')",
        "BEGIN",
        "DECLARE c CURSOR FOR SELECT * FROM ft",
    ] {
        run(&mut s, q);
    }
    assert_eq!(run(&mut s, "SELECT server_name, used_in_xact FROM postgres_fdw_get_connections()"), vec![r#"[Text("loopback"), Bool(true)]"#]);
    run(&mut s, "ALTER SERVER loopback OPTIONS (SET dbname 'missing_database')");
    assert_eq!(run(&mut s, "FETCH ALL FROM c"), vec!["[Int4(1)]"]);
    run(&mut s, "ROLLBACK");
    run(&mut s, "BEGIN");
    run(&mut s, "ALTER SERVER loopback OPTIONS (SET dbname 'missing_database')");
    let e = s.query("DECLARE bad CURSOR FOR SELECT * FROM ft").expect_err("DECLARE must connect");
    assert_eq!(e.code, "08001");
    run(&mut s, "ROLLBACK");
    run(&mut s, "BEGIN");
    run(&mut s, "DECLARE good CURSOR FOR SELECT * FROM ft");
    assert_eq!(run(&mut s, "FETCH ALL FROM good"), vec!["[Int4(1)]"]);
    run(&mut s, "COMMIT");
}

#[test]
fn declared_cursor_uses_its_broken_connection() {
    let (_data, engine) = loopback();
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    for q in [
        "CREATE TABLE t (i int)",
        "INSERT INTO t VALUES (1)",
        "CREATE FOREIGN TABLE ft (i int) SERVER loopback OPTIONS (table_name 't')",
        "BEGIN",
        "DECLARE c CURSOR FOR SELECT i + 1 FROM ft WHERE random() >= 0",
        "SAVEPOINT s",
        "SELECT pg_terminate_backend(remote_backend_pid, 10000) FROM postgres_fdw_get_connections()",
        "ROLLBACK TO s",
    ] {
        run(&mut s, q);
    }
    s.query("SELECT * FROM ft").expect_err("new scans cannot reuse the broken transaction");
    run(&mut s, "ROLLBACK TO s");
    run(&mut s, "RELEASE s");
    let e = s.query("FETCH ALL FROM c").expect_err("the cursor's remote connection was terminated");
    assert_eq!(e.code, "08006", "{e:?}");
    assert!(e.context.as_deref().is_some_and(|c| c.contains("remote SQL command:")), "{e:?}");
    run(&mut s, "ROLLBACK");
}

/// A locking level with a local relation joins its foreign ones remotely (one remote query
/// returning each relation's whole row as its mark's copy), with the local join path as the
/// Foreign Scan's outer plan; an EvalPlanQual recheck after a concurrent update of the local
/// row runs that plan over the copies (it sends nothing: checked with the remote client's
/// writes traced, round 6).
#[test]
fn pushed_join_rechecks_with_outer_plan() {
    let (_data, engine) = loopback();
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    for q in [
        "CREATE TABLE l (i int, v text)",
        "CREATE TABLE t1 (i int, v text)",
        "CREATE TABLE t2 (i int, w text)",
        "CREATE FOREIGN TABLE ft1 (i int, v text) SERVER loopback OPTIONS (table_name 't1')",
        "CREATE FOREIGN TABLE ft2 (i int, w text) SERVER loopback OPTIONS (table_name 't2')",
        "INSERT INTO l VALUES (123, 'foo'), (456, 'bar')",
        "INSERT INTO t1 SELECT i, to_char(i, 'FM0000') FROM generate_series(1, 1000) i",
        "INSERT INTO t2 SELECT i, 'w' || i FROM generate_series(1, 1000, 3) i",
        "ANALYZE l",
        "ANALYZE ft1",
        "ANALYZE ft2",
        // (Rows costly to fetch: PostgreSQL then joins the foreign tables remotely too.)
        "ALTER SERVER loopback OPTIONS (ADD fdw_tuple_cost '10')",
    ] {
        run(&mut s, q);
    }
    run(&mut s, "BEGIN");
    run(&mut s, "UPDATE l SET v = v || 'x' WHERE i = 123");
    let e = engine.clone();
    let reader = std::thread::spawn(move || {
        let mut r = e.connect(2, "postgres", "postgres", "t").unwrap();
        run(&mut r, "SET enable_nestloop = off");
        run(&mut r, "SET enable_hashjoin = off");
        let q = "SELECT l.i, l.v, ft1.v, ft2.w FROM l, ft1, ft2 WHERE ft1.i = ft2.i AND ft1.i BETWEEN l.i AND l.i + 5 AND l.i = 123 FOR UPDATE OF l";
        let plan = run(&mut r, &format!("EXPLAIN (VERBOSE, COSTS OFF) {q}"));
        let rows = run(&mut r, q);
        (plan, rows)
    });
    std::thread::sleep(Duration::from_millis(500));
    run(&mut s, "COMMIT");
    let (plan, mut rows) = reader.join().unwrap();
    let text = plan.join("\n");
    assert!(text.contains("Relations: (public.ft1) INNER JOIN (public.ft2)"), "{plan:#?}");
    assert!(text.contains("Output: ft1.v, ft1.*, ft1.i, ft2.w, ft2.*"), "{plan:#?}");
    assert!(text.contains("->  Merge Join"), "{plan:#?}");
    rows.sort();
    assert_eq!(
        rows,
        vec![
            r#"[Int4(123), Text("foox"), Text("0124"), Text("w124")]"#,
            r#"[Int4(123), Text("foox"), Text("0127"), Text("w127")]"#,
        ]
    );
}

/// A never-analyzed foreign table is estimated as postgresGetForeignRelSize does: 10 pages
/// of rows as wide as the columns the query reads, costed with the wrapper's transfer
/// costs, and enable_seqscan doesn't disable its scan (PostgreSQL 18.6's numbers).
#[test]
fn unanalyzed_foreign_table_estimates() {
    let (_data, engine) = loopback();
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut s, "CREATE TABLE base (id int PRIMARY KEY, v text, n numeric)");
    run(&mut s, "CREATE FOREIGN TABLE ft (id int, v text, n numeric) SERVER loopback OPTIONS (table_name 'base')");
    let mut plan = |q: &str| run(&mut s, &format!("EXPLAIN {q}")).join("\n");
    for (q, want) in [
        ("SELECT * FROM ft", "Foreign Scan on ft  (cost=100.00..305.80 rows=890 width=68)"),
        ("SELECT id FROM ft", "Foreign Scan on ft  (cost=100.00..753.50 rows=2925 width=4)"),
        ("SELECT * FROM ft WHERE id = 1", "Foreign Scan on ft  (cost=100.00..121.97 rows=4 width=68)"),
        ("SELECT count(*) FROM ft", "Foreign Scan  (cost=108.53..152.88 rows=1 width=8)"),
        ("SELECT count(*), sum(n) FROM ft WHERE id > 100", "Foreign Scan  (cost=102.44..130.93 rows=1 width=40)"),
    ] {
        let p = plan(q);
        assert!(p.contains(want), "{q}: {p}");
    }
    run(&mut s, "SET enable_seqscan = off");
    let p = run(&mut s, "EXPLAIN SELECT id FROM ft").join("\n");
    assert!(!p.contains("Disabled"), "{p}");
}

/// UPDATE ... FROM and DELETE ... USING over foreign tables of one server are sent as one
/// remote statement (postgresPlanDirectModify of a pushed join), RETURNING the other
/// relations' columns; a SET the remote side can't run updates per row over the pushed join
/// by `r1.ctid`. Plans and rows are PostgreSQL 18.6's.
#[test]
fn update_from_join_sent_whole() {
    let (_data, engine) = loopback();
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    for q in [
        "CREATE TABLE t1 (i int PRIMARY KEY, v text)",
        "CREATE TABLE t2 (i int PRIMARY KEY, w text)",
        "INSERT INTO t1 SELECT i, 'v' || i FROM generate_series(1, 100) i",
        "INSERT INTO t2 SELECT i, 'w' || i FROM generate_series(1, 50) i",
        "CREATE FOREIGN TABLE ft1 (i int, v text) SERVER loopback OPTIONS (table_name 't1')",
        "CREATE FOREIGN TABLE ft2 (i int, w text) SERVER loopback OPTIONS (table_name 't2')",
        "ANALYZE t1, t2, ft1, ft2",
    ] {
        run(&mut s, q);
    }
    let up = "UPDATE ft1 SET v = ft1.v || ft2.w FROM ft2 WHERE ft1.i = ft2.i AND ft2.i % 10 = 3 RETURNING ft1.i, ft1.v, ft2";
    let plan = run(&mut s, &format!("EXPLAIN (VERBOSE, COSTS OFF) {up}")).join("\n");
    assert!(plan.contains("->  Foreign Update\""), "{plan}");
    assert!(
        plan.contains("Remote SQL: UPDATE public.t1 r1 SET v = (r1.v || r2.w) FROM public.t2 r2 WHERE ((r1.i = r2.i)) AND (((r2.i % 10) = 3)) RETURNING r1.i, r1.v, CASE WHEN (r2.*)::text IS NOT NULL THEN ROW(r2.i, r2.w) END"),
        "{plan}"
    );
    let rows = run(&mut s, up);
    assert_eq!(rows.len(), 5, "{rows:#?}");
    assert!(rows[0].contains(r#"Int4(3), Text("v3w3")"#) && rows[0].contains("w3"), "{rows:#?}");
    let del = "DELETE FROM ft1 USING ft2 WHERE ft1.i = ft2.i + 50 AND ft2.i < 4 RETURNING ft1.*";
    let plan = run(&mut s, &format!("EXPLAIN (VERBOSE, COSTS OFF) {del}")).join("\n");
    assert!(
        plan.contains("Remote SQL: DELETE FROM public.t1 r1 USING public.t2 r2 WHERE ((r1.i = (r2.i + 50))) AND ((r2.i < 4)) RETURNING r1.i, r1.v"),
        "{plan}"
    );
    assert_eq!(run(&mut s, del).len(), 3);
    let per_row = "UPDATE ft1 SET v = CASE WHEN random() >= 0 THEN ft2.w ELSE '' END FROM ft2 WHERE ft1.i = ft2.i AND ft2.i < 3";
    let plan = run(&mut s, &format!("EXPLAIN (VERBOSE, COSTS OFF) {per_row}")).join("\n");
    assert!(plan.contains("Remote SQL: UPDATE public.t1 SET v = $2 WHERE ctid = $1"), "{plan}");
    assert!(plan.contains("Relations: (public.ft1) INNER JOIN (public.ft2)"), "{plan}");
    run(&mut s, per_row);
    let rows = run(&mut s, "SELECT * FROM t1 WHERE i < 5 OR i % 10 = 3 OR i BETWEEN 50 AND 54 ORDER BY i");
    let want = [
        (1, "w1"),
        (2, "w2"),
        (3, "v3w3"),
        (4, "v4"),
        (13, "v13w13"),
        (23, "v23w23"),
        (33, "v33w33"),
        (43, "v43w43"),
        (50, "v50"),
        (54, "v54"),
        (63, "v63"),
        (73, "v73"),
        (83, "v83"),
        (93, "v93"),
    ];
    let want: Vec<String> = want.iter().map(|(i, v)| format!(r#"[Int4({i}), Text("{v}")]"#)).collect();
    assert_eq!(rows, want);
    // (A condition that can't be sent: deleted per row by the pushed join's `r1.ctid`, the
    // RETURNING values those of the remote DELETE.)
    run(&mut s, "CREATE OPERATOR === (LEFTARG = int, RIGHTARG = int, PROCEDURE = int4eq, COMMUTATOR = ===)");
    let rows = run(&mut s, "DELETE FROM ft1 USING ft2 WHERE ft1.i = ft2.i AND ft2.i === 2 RETURNING ft1.i, ft1.v");
    assert_eq!(rows, vec![r#"[Int4(2), Text("w2")]"#.to_string()]);
}

/// An analyzed foreign table: ANALYZE samples the remote table remotely (analyze_sampling:
/// TABLESAMPLE or random() at the sample's share of the remote reltuples) and takes its
/// rows from the remote side; aggregations sent whole are costed as estimate_path_cost_size
/// costs a grouped relation (its groups, HAVING, target list), and a pushed join's width is
/// its columns' statistics' (PostgreSQL 18.6's numbers).
#[test]
fn analyzed_foreign_table_estimates() {
    let (_data, engine) = loopback();
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    for q in [
        "CREATE TABLE tb (id int PRIMARY KEY, v text)",
        "CREATE TABLE ts (id int PRIMARY KEY, w text)",
        "CREATE TABLE tg (id int PRIMARY KEY, a text, b bigint)",
        "INSERT INTO tb SELECT i, 'v' || i FROM generate_series(1, 2000) i",
        "INSERT INTO ts SELECT i, 'w' || i FROM generate_series(1, 200) i",
        "INSERT INTO tg SELECT i, md5(i::text), i % 97 FROM generate_series(1, 6000) i",
        "ANALYZE tb, ts, tg",
        "CREATE FOREIGN TABLE fb (id int, v text) SERVER loopback OPTIONS (table_name 'tb')",
        "CREATE FOREIGN TABLE fsd (id int, w text) SERVER loopback OPTIONS (table_name 'ts')",
        "CREATE FOREIGN TABLE fg (id int, a text, b bigint) SERVER loopback OPTIONS (table_name 'tg')",
        "SET default_statistics_target = 10",
        "ANALYZE fb, fsd, fg",
    ] {
        run(&mut s, q);
    }
    let counts = "SELECT relname::text, reltuples FROM pg_class WHERE relname IN ('fb', 'fsd', 'fg') ORDER BY 1";
    let want = [r#"[Text("fb"), Float4(2000.0)]"#, r#"[Text("fg"), Float4(6000.0)]"#, r#"[Text("fsd"), Float4(200.0)]"#];
    assert_eq!(run(&mut s, counts), want);
    // (Each method; the table's option over the server's.)
    for q in [
        "ALTER SERVER loopback OPTIONS (ADD analyze_sampling 'system')",
        "ANALYZE fg",
        "ALTER SERVER loopback OPTIONS (SET analyze_sampling 'random')",
        "ANALYZE fg",
        "ALTER FOREIGN TABLE fg OPTIONS (ADD analyze_sampling 'bernoulli')",
        "ANALYZE fg",
    ] {
        run(&mut s, q);
    }
    assert_eq!(run(&mut s, counts), want);
    assert_eq!(run(&mut s, "SELECT count(*) FROM pg_stats WHERE tablename = 'fg'"), ["[Int8(3)]"]);
    for (q, want) in [
        ("SELECT b, count(*) FROM fg GROUP BY b", "Foreign Scan  (cost=130.00..268.34 rows=97 width=16)"),
        ("SELECT b, count(*), sum(id) FROM fg GROUP BY b HAVING sum(id) > 10", "Foreign Scan  (cost=145.00..269.93 rows=32 width=24)"),
        ("SELECT id % 10, avg(b) FROM fg WHERE id % 2 = 0 GROUP BY 1", "Foreign Scan  (cost=100.15..253.97 rows=30 width=36)"),
        ("SET enable_hashjoin = off; SET enable_mergejoin = off; SET enable_nestloop = off", ""),
        ("SELECT fb.v FROM fb JOIN fsd ON fb.id = fsd.id", "Foreign Scan  (cost=100.00..1176.00 rows=200 width=5)"),
        ("SELECT fsd.w, count(*) FROM fb JOIN fsd ON fb.id = fsd.id GROUP BY fsd.w", "Foreign Scan  (cost=101.00..1179.00 rows=200 width=12)"),
    ] {
        if want.is_empty() {
            run(&mut s, q);
            continue;
        }
        let p = run(&mut s, &format!("EXPLAIN {q}")).join("\n");
        assert!(p.contains(want), "{q}: {p}");
    }
}

/// A change through a view reaches the other server as the user the view's owner is there, whoever runs it
/// (ExecGetResultRelCheckAsUser): sent whole, row by row and in batches, through a view of a view, a partitioned table and a
/// rule. With security_invoker, and for the table itself, as whoever runs it.
#[test]
fn a_change_through_a_view_connects_as_its_owner() {
    let (_data, engine) = loopback();
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    for q in [
        "CREATE ROLE hi",
        "CREATE ROLE lo",
        "CREATE ROLE nomap",
        "CREATE ROLE r_hi LOGIN",
        "CREATE ROLE r_lo LOGIN",
        "CREATE TABLE b (i int, v int)",
        "CREATE TABLE log (who name, op text, i int)",
        "CREATE FUNCTION lg() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER AS 'BEGIN INSERT INTO public.log VALUES (session_user, tg_op, coalesce(new.i, old.i)); \
         IF tg_op = ''DELETE'' THEN RETURN old; END IF; RETURN new; END'",
        "CREATE TRIGGER lg BEFORE INSERT OR UPDATE OR DELETE ON b FOR EACH ROW EXECUTE FUNCTION lg()",
        "GRANT ALL ON b TO r_hi, r_lo",
        "DROP USER MAPPING FOR PUBLIC SERVER loopback",
        "CREATE USER MAPPING FOR hi SERVER loopback OPTIONS (user 'r_hi', password_required 'false')",
        "CREATE USER MAPPING FOR lo SERVER loopback OPTIONS (user 'r_lo', password_required 'false')",
        "CREATE FOREIGN TABLE f (i int, v int) SERVER loopback OPTIONS (schema_name 'public', table_name 'b')",
        "CREATE FOREIGN TABLE f5 (i int, v int) SERVER loopback OPTIONS (schema_name 'public', table_name 'b', batch_size '5')",
        "CREATE VIEW v AS SELECT * FROM f",
        "ALTER VIEW v OWNER TO lo",
        "CREATE VIEW v5 AS SELECT * FROM f5",
        "ALTER VIEW v5 OWNER TO lo",
        "CREATE VIEW vv AS SELECT * FROM v",
        "ALTER VIEW vv OWNER TO hi",
        "CREATE VIEW vi WITH (security_invoker) AS SELECT * FROM f",
        "ALTER VIEW vi OWNER TO lo",
        "CREATE VIEW vn AS SELECT * FROM f",
        "ALTER VIEW vn OWNER TO nomap",
        "CREATE TABLE p (i int, v int) PARTITION BY LIST (v)",
        "CREATE FOREIGN TABLE p1 PARTITION OF p FOR VALUES IN (1) SERVER loopback OPTIONS (schema_name 'public', table_name 'b')",
        "CREATE TABLE p2 PARTITION OF p FOR VALUES IN (2)",
        "CREATE VIEW vp AS SELECT * FROM p",
        "ALTER VIEW vp OWNER TO lo",
        // (Each changes the remote table by itself, for whoever runs it.)
        "CREATE FUNCTION merges(n int) RETURNS int LANGUAGE plpgsql AS 'BEGIN MERGE INTO p USING (SELECT n AS i) s ON p.i = s.i AND p.v = 2 \
         WHEN NOT MATCHED THEN INSERT VALUES (s.i, 1); RETURN n - 100; END'",
        "CREATE FUNCTION inserts(n int) RETURNS int LANGUAGE plpgsql AS 'BEGIN INSERT INTO f VALUES (n, 1); RETURN n - 100; END'",
        "CREATE FUNCTION tr() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN PERFORM merges(new.i + 100); RETURN new; END'",
        "CREATE FOREIGN TABLE f6 (i int, v int) SERVER loopback OPTIONS (schema_name 'public', table_name 'b')",
        "CREATE TRIGGER tr BEFORE INSERT ON f6 FOR EACH ROW EXECUTE FUNCTION tr()",
        "CREATE VIEW v6 AS SELECT * FROM f6",
        "ALTER VIEW v6 OWNER TO lo",
        "GRANT ALL ON f, f5, f6, v, v5, v6, vv, vi, vn, p, p1, p2, vp TO hi, lo, nomap",
    ] {
        run(&mut s, q);
    }
    let as_hi = |s: &mut Session, q: &str| {
        run(s, "SET ROLE hi");
        let r = s.query(q).map(|_| ()).map_err(|e| e.message.to_string());
        run(s, "RESET ROLE");
        let log = run(s, "SELECT string_agg(who || ' ' || op || ' ' || i, ', ' ORDER BY i, op) FROM log");
        run(s, "TRUNCATE log");
        (r, log.join(""))
    };
    for (q, who) in [
        ("INSERT INTO f VALUES (1, 1)", "r_hi INSERT 1"),
        ("INSERT INTO v VALUES (2, 1)", "r_lo INSERT 2"),
        ("INSERT INTO v5 SELECT i, 1 FROM generate_series(3, 9) i", "r_lo INSERT 3, r_lo INSERT 4, r_lo INSERT 5, r_lo INSERT 6, r_lo INSERT 7, r_lo INSERT 8, r_lo INSERT 9"),
        ("INSERT INTO vv VALUES (10, 1)", "r_lo INSERT 10"),
        ("INSERT INTO vi VALUES (11, 1)", "r_hi INSERT 11"),
        ("INSERT INTO vp VALUES (12, 1)", "r_lo INSERT 12"),
        ("UPDATE v SET v = 2 WHERE i = 2", "r_lo UPDATE 2"),
        ("UPDATE v SET v = 2 + (random() * 0)::int WHERE i = 3", "r_lo UPDATE 3"),
        ("UPDATE vi SET v = 2 WHERE i = 4", "r_hi UPDATE 4"),
        ("DELETE FROM v WHERE i = 2", "r_lo DELETE 2"),
        ("DELETE FROM v WHERE i = 3 AND random() < 2 RETURNING i", "r_lo DELETE 3"),
        ("DELETE FROM vv WHERE i = 5", "r_lo DELETE 5"),
        ("DELETE FROM f WHERE i = 1", "r_hi DELETE 1"),
        ("WITH d AS (DELETE FROM v WHERE i = 6 RETURNING i) INSERT INTO f SELECT i + 100, 1 FROM d", "r_lo DELETE 6, r_hi INSERT 106"),
        // What runs meanwhile connects as whoever runs it, not as the view's owner.
        ("INSERT INTO v VALUES (merges(130), 1)", "r_lo INSERT 30, r_hi INSERT 130"),
        ("INSERT INTO v VALUES (31, 1) RETURNING merges(131)", "r_lo INSERT 31, r_hi INSERT 131"),
        ("INSERT INTO v VALUES (inserts(132), 1)", "r_lo INSERT 32, r_hi INSERT 132"),
        ("INSERT INTO v6 VALUES (33, 1)", "r_lo INSERT 33, r_hi INSERT 133"),
        ("UPDATE v SET v = merges(134) WHERE i = 30", "r_lo UPDATE 30, r_hi INSERT 134"),
        ("DELETE FROM v WHERE i = merges(130 + (random() * 0)::int) AND i = 30", "r_lo DELETE 30, r_hi INSERT 130"),
        // A partition that planning pruned is none of a MERGE's targets: a new row may go there.
        ("MERGE INTO p USING (SELECT 40 AS i) s ON p.i = s.i AND p.v = 2 WHEN NOT MATCHED THEN INSERT VALUES (s.i, 1)", "r_hi INSERT 40"),
        ("MERGE INTO vp USING (SELECT 41 AS i) s ON vp.i = s.i AND vp.v = 2 WHEN NOT MATCHED THEN INSERT VALUES (s.i, 1)", "r_lo INSERT 41"),
        ("MERGE INTO vp USING (SELECT merges(142) AS i) s ON vp.i = s.i AND vp.v = 2 WHEN NOT MATCHED THEN INSERT VALUES (s.i, 1)", "r_lo INSERT 42, r_hi INSERT 142"),
    ] {
        let (r, log) = as_hi(&mut s, q);
        assert_eq!(r, Ok(()), "{q}");
        assert!(log.contains(who) && log.matches("r_").count() == who.matches("r_").count(), "{q}: {log}, not {who}");
    }
    for q in [
        "MERGE INTO p USING (SELECT 50 AS i) s ON p.i = s.i WHEN NOT MATCHED THEN INSERT VALUES (s.i, 2)",
        "MERGE INTO vp USING (SELECT 50 AS i) s ON false WHEN NOT MATCHED THEN INSERT VALUES (s.i, 1)",
        "MERGE INTO vp USING (SELECT 50 AS i) s ON NULL WHEN NOT MATCHED THEN INSERT VALUES (s.i, 2)",
        "EXPLAIN MERGE INTO p USING (SELECT 50 AS i) s ON false WHEN MATCHED THEN DO NOTHING",
    ] {
        let (r, log) = as_hi(&mut s, q);
        assert_eq!(r, Err("cannot execute MERGE on relation \"p1\"".to_string()), "{q}");
        assert!(!log.contains("r_"), "{q}: {log}");
    }
    let (r, _) = as_hi(&mut s, "INSERT INTO vn VALUES (20, 1)");
    assert_eq!(r, Err("user mapping not found for user \"nomap\", server \"loopback\"".to_string()));
}

/// The login on the other server is settled as a statement starts, a routed partition's at its first row and a cursor's as it
/// is opened, whatever role a function sets meanwhile. A batch's rows are sent at the end of their own statement.
#[test]
fn a_statement_keeps_its_login_and_its_batches() {
    let (_data, engine) = loopback();
    let mut s = engine.connect(1, "postgres", "postgres", "t").unwrap();
    for q in [
        "CREATE ROLE hi",
        "CREATE ROLE lo",
        "GRANT lo TO hi",
        "CREATE ROLE r_hi LOGIN",
        "CREATE ROLE r_lo LOGIN",
        "CREATE TABLE b (i int, who name DEFAULT session_user)",
        "CREATE VIEW w AS SELECT session_user::text AS who",
        "GRANT ALL ON b, w TO r_hi, r_lo",
        "DROP USER MAPPING FOR PUBLIC SERVER loopback",
        "CREATE USER MAPPING FOR hi SERVER loopback OPTIONS (user 'r_hi', password_required 'false')",
        "CREATE USER MAPPING FOR lo SERVER loopback OPTIONS (user 'r_lo', password_required 'false')",
        "CREATE FOREIGN TABLE f (i int) SERVER loopback OPTIONS (schema_name 'public', table_name 'b')",
        "CREATE FOREIGN TABLE fw (who text) SERVER loopback OPTIONS (schema_name 'public', table_name 'w')",
        "CREATE TABLE p (i int, v int) PARTITION BY LIST (v)",
        "CREATE TABLE b1 (i int, v int, who name DEFAULT session_user)",
        "GRANT ALL ON b1 TO r_hi, r_lo",
        "CREATE FOREIGN TABLE p1 PARTITION OF p FOR VALUES IN (1) SERVER loopback OPTIONS (schema_name 'public', table_name 'b1', batch_size '10')",
        "CREATE TABLE p2 PARTITION OF p FOR VALUES IN (2)",
        "CREATE TABLE l (i int)",
        // (`n` = `at`: the role is `lo` from there on.)
        "CREATE FUNCTION sw(n int, at int) RETURNS int LANGUAGE plpgsql AS 'BEGIN IF n = at THEN SET LOCAL ROLE lo; END IF; RETURN n; END'",
        "CREATE FUNCTION failed(n int) RETURNS int LANGUAGE plpgsql AS 'BEGIN BEGIN INSERT INTO l VALUES (n); PERFORM 1 / 0; EXCEPTION WHEN division_by_zero THEN NULL; END; RETURN n; END'",
        "CREATE FUNCTION cur() RETURNS refcursor LANGUAGE plpgsql SECURITY DEFINER AS 'DECLARE c refcursor := ''cc''; BEGIN OPEN c FOR SELECT who FROM fw; RETURN c; END'",
        "ALTER FUNCTION cur() OWNER TO lo",
        "GRANT ALL ON f, fw, p, p1, p2, l TO hi, lo",
    ] {
        run(&mut s, q);
    }
    let mut as_hi = |q: &[&str], then: &str| {
        run(&mut s, "BEGIN");
        run(&mut s, "SET LOCAL ROLE hi");
        let mut last = Vec::new();
        for q in q {
            last = run(&mut s, q);
        }
        run(&mut s, "COMMIT");
        let r = if then.is_empty() { last } else { run(&mut s, then) };
        run(&mut s, "TRUNCATE b, b1, p2");
        r.join(" ")
    };
    let b = "SELECT string_agg(i || ' ' || who, ', ' ORDER BY i) FROM b";
    let b1 = "SELECT string_agg(i || ' ' || who, ', ' ORDER BY i) FROM b1";
    for (q, then, want) in [
        (&["INSERT INTO f VALUES (sw(1, 1))"][..], b, "1 r_hi"),
        (&["INSERT INTO f SELECT sw(i, 2) FROM generate_series(1, 3) i"], b, "1 r_hi, 2 r_hi, 3 r_hi"),
        (&["INSERT INTO p SELECT sw(i, 1), 1 FROM generate_series(1, 2) i"], b1, "1 r_lo, 2 r_lo"),
        (&["INSERT INTO p SELECT sw(i, 2), 1 FROM generate_series(1, 3) i"], b1, "1 r_hi, 2 r_hi, 3 r_hi"),
        (&["SELECT sw(1, 1), (SELECT who FROM fw)"], "", "Text(\"r_hi\")"),
        (&["SELECT cur()", "FETCH ALL FROM cc"], "", "Text(\"r_lo\")"),
        (&["DECLARE cc CURSOR FOR SELECT who FROM fw", "SET LOCAL ROLE lo", "FETCH ALL FROM cc"], "", "Text(\"r_hi\")"),
        (&["MERGE INTO p USING generate_series(1, 12) g(n) ON p.i = n AND p.v = 2 WHEN NOT MATCHED THEN INSERT VALUES (n, 1)"], "SELECT 'n' || count(*) FROM b1", "n12"),
        (&["INSERT INTO p VALUES (5, 2)", "MERGE INTO p USING (SELECT 5 AS i) s ON p.i = s.i AND p.v = 2 WHEN MATCHED THEN UPDATE SET v = 1"], b1, "5 r_hi"),
        (&["INSERT INTO p SELECT failed(i), 1 FROM generate_series(1, 5) i"], "SELECT 'n' || count(*) FROM b1", "n5"),
    ] {
        let got = as_hi(q, then);
        assert!(got.contains(want) && (want.contains("r_lo") || !got.contains("r_lo")), "{q:?}: {got}, not {want}");
    }
}
