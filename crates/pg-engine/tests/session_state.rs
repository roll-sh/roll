//! State that outlives a statement can't make a statement's output depend on what ran
//! before it: on this thread, in another database or engine, or earlier in the session.
//!
//! Each case runs a script `b` on a fresh thread (the reference output) and again after a
//! script `a` ran on the same thread: in a database of another store (process-wide caches
//! keyed by oids, which every new store hands out from the same start), in another database
//! of the same engine, or earlier in the same session (when `a` leaves nothing `b` can see).
//! The outputs must be the same.

mod common;

use common::{engine_query, engine_session, open_store, render, statements};
use pg_engine::engine::{Engine, EngineOptions};
use pg_engine::session::Session;
use std::time::Duration;

fn run(s: &mut Session, sql: &str) -> String {
    let mut out = String::new();
    for stmt in statements(sql) {
        out.push_str(&render(&stmt, &engine_query(s, &stmt)));
    }
    out
}

/// Run `f` on a fresh thread with a session's stack.
fn on_thread<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || {
            pg_engine::stack::set_limit(60 << 20);
            f()
        })
        .unwrap()
        .join()
        .unwrap()
}

/// `sql` in a database of its own (a store of its own, as the golden tests open).
fn alone(sql: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let mut s = engine_session(open_store(dir.path()), "b");
    run(&mut s, sql)
}

fn engine(dir: &std::path::Path) -> std::sync::Arc<Engine> {
    engine_with(dir, Vec::new())
}

fn engine_with(dir: &std::path::Path, settings: Vec<(String, String)>) -> std::sync::Arc<Engine> {
    Engine::open(EngineOptions {
        data_dir: dir.to_path_buf(),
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
        outbound: Vec::new(),
        max_prepared_transactions: 0,
        auth_files: Default::default(),
        settings,
    })
    .unwrap()
}

/// `b` in database `b` of an engine of its own, after `a` (when given) in its database `a`.
fn in_engine(a: Option<&str>, b: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path());
    let mut admin = e.connect(1, "postgres", "postgres", "t").unwrap();
    run(&mut admin, "CREATE DATABASE a; CREATE DATABASE b");
    let sa = a.map(|a| {
        let mut sa = e.connect(2, "a", "postgres", "t").unwrap();
        run(&mut sa, a);
        sa
    });
    let mut sb = e.connect(3, "b", "postgres", "t").unwrap();
    let out = run(&mut sb, b);
    drop((admin, sa, sb));
    e.shutdown();
    out
}

/// `b`'s output: alone on a fresh thread, and on threads that ran `a` before it (1) in a
/// database of another store, (2) in another database of the same engine, and (3) when
/// `same_session`, earlier in the same session.
fn check(a: &'static str, b: &'static str, same_session: bool, expect: &[&str]) {
    let want = on_thread(move || alone(b));
    for e in expect {
        assert!(want.contains(e), "expected {e:?} in\n{want}");
    }
    let other_store = on_thread(move || {
        let _ = alone(a);
        alone(b)
    });
    assert_eq!(other_store, want, "after another store's\n{a}");
    let want_db = on_thread(move || in_engine(None, b));
    let other_db = on_thread(move || in_engine(Some(a), b));
    assert_eq!(other_db, want_db, "after the same engine's other database's\n{a}");
    if same_session {
        let after = on_thread(move || {
            let dir = tempfile::tempdir().unwrap();
            let mut s = engine_session(open_store(dir.path()), "b");
            let _ = run(&mut s, a);
            run(&mut s, b)
        });
        assert_eq!(after, want, "after, in the same session,\n{a}");
    }
}

/// The compression method of a stored value (pg_column_compression) is the one its own
/// database's column gave it.
#[test]
fn column_compression_per_database() {
    check(
        "CREATE TABLE t (c text COMPRESSION lz4);
         INSERT INTO t VALUES (repeat('abcdefgh', 1000));
         SELECT pg_column_compression(c) FROM t;",
        "CREATE TABLE t (c text COMPRESSION pglz);
         INSERT INTO t VALUES (repeat('abcdefgh', 1000));
         SELECT pg_column_compression(c) FROM t;
         CREATE TABLE u (c text COMPRESSION pglz);
         INSERT INTO u SELECT c FROM t;
         SELECT pg_column_compression(c) FROM u;",
        false,
        &["pglz"],
    );
}

/// A system catalog's estimated rows follow the catalog as DDL changes it (they were cached
/// by the catalog's address, which a later catalog can take once the earlier is dropped), as
/// estimate_rel_size gives them: initdb's 415 pg_class rows while its pages have room (16
/// tables, PostgreSQL's estimate too), more once the rows outgrow initdb's pages.
#[test]
fn catalog_estimates_follow_ddl() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = engine_session(open_store(dir.path()), "b");
        let estimate = |s: &mut Session| {
            let plan = run(s, "EXPLAIN SELECT * FROM pg_class");
            plan.split("rows=")
                .nth(1)
                .and_then(|r| r.split(' ').next())
                .unwrap_or_else(|| panic!("{plan}"))
                .parse::<u64>()
                .unwrap()
        };
        for i in 0..16 {
            run(&mut s, &format!("CREATE TABLE t{i} (a int)"));
            assert_eq!(estimate(&mut s), 415, "after {} tables", i + 1);
        }
        for i in 16..140 {
            run(&mut s, &format!("CREATE TABLE t{i} (a int)"));
        }
        assert!(estimate(&mut s) > 415, "after 140 tables");
    });
}

/// A session's statements reuse the system catalogs' rows an earlier one generated
/// (`SessionState::sys_rows`) only under the same catalog, roles, search path and settings:
/// DDL, a rolled-back DDL, SET ROLE, search_path and a setting each show their own rows.
#[test]
fn catalog_rows_follow_ddl_roles_and_settings() {
    check(
        "CREATE TABLE t0 (a int, b text DEFAULT 'x');
         SELECT attname FROM pg_attribute WHERE attrelid = 't0'::regclass AND attnum > 0;
         SELECT count(*) FROM pg_type WHERE typname = 'mood';
         SELECT relacl FROM pg_class WHERE relname = 't0';",
        "CREATE TABLE t (a int, b text DEFAULT 'x');
         SELECT attname, atttypid::regtype FROM pg_attribute WHERE attrelid = 't'::regclass AND attnum > 0 ORDER BY 1;
         ALTER TABLE t ADD COLUMN c numeric DEFAULT 1.5;
         SELECT attname, atttypid::regtype FROM pg_attribute WHERE attrelid = 't'::regclass AND attnum > 0 ORDER BY 1;
         SELECT pg_get_expr(adbin, adrelid) FROM pg_attrdef WHERE adrelid = 't'::regclass ORDER BY adnum;
         BEGIN;
         ALTER TABLE t DROP COLUMN b;
         SELECT attname FROM pg_attribute WHERE attrelid = 't'::regclass AND attnum > 0 AND NOT attisdropped ORDER BY 1;
         ROLLBACK;
         SELECT attname FROM pg_attribute WHERE attrelid = 't'::regclass AND attnum > 0 AND NOT attisdropped ORDER BY 1;
         CREATE SCHEMA s2;
         CREATE TYPE s2.mood AS ENUM ('ok');
         SELECT typname::regtype FROM pg_type WHERE typname = 'mood';
         SET search_path = s2, public;
         SELECT typname::regtype FROM pg_type WHERE typname = 'mood';
         RESET search_path;
         CREATE ROLE regress_sysrows_r;
         GRANT SELECT ON t TO regress_sysrows_r;
         SELECT relacl FROM pg_class WHERE relname = 't';
         SET ROLE regress_sysrows_r;
         SELECT relacl, has_table_privilege('t', 'SELECT') FROM pg_class WHERE relname = 't';
         RESET ROLE;
         REVOKE ALL ON t FROM regress_sysrows_r;
         DROP ROLE regress_sysrows_r;
         CREATE TABLE u (x int);
         SELECT relname, relkind FROM pg_class WHERE relname IN ('t', 'u') ORDER BY 1;",
        true,
        &["numeric", "1.5", "s2.mood", "regress_sysrows_r=r/"],
    );
}

/// A PL/pgSQL function's cached plans (`PLANS`), a SQL function's statements and a DO block's
/// follow the search path its statements set, and its CONTEXT signature is the one its
/// first run in the session formatted (`SessionState::pl_signatures`): `a` runs the same
/// bodies with its tables in the other schemas, under other paths, before `b`.
#[test]
fn routine_plans_follow_search_path() {
    check(
        "CREATE SCHEMA s1; CREATE SCHEMA s2;
         CREATE TABLE s1.t (x int); INSERT INTO s1.t VALUES (7);
         CREATE TABLE s2.t (x int); INSERT INTO s2.t VALUES (8);
         CREATE FUNCTION public.f() RETURNS text LANGUAGE plpgsql AS $$
         DECLARE r text := '';
         BEGIN
           FOR i IN 1..3 LOOP
             PERFORM set_config('search_path', CASE WHEN i % 2 = 0 THEN 's1' ELSE 's2' END, true);
             r := r || (SELECT x FROM t);
             RAISE NOTICE 'at %', r;
           END LOOP;
           RETURN r;
         END $$;
         CREATE FUNCTION public.g() RETURNS int LANGUAGE sql AS $$
           SELECT set_config('search_path', 's1', true);
           SELECT x FROM t
         $$;
         SET search_path = s2, public;
         BEGIN; SELECT public.f(), public.g(); ROLLBACK;
         DO $$ BEGIN PERFORM set_config('search_path', 's1', true); RAISE NOTICE '%', (SELECT x FROM t); END $$;
         SET search_path = s1, public;
         BEGIN; SELECT public.f(), public.g(); ROLLBACK;",
        "CREATE SCHEMA u1; CREATE SCHEMA u2;
         SET search_path = u1, public;
         CREATE TABLE u1.t (x int); INSERT INTO u1.t VALUES (1);
         CREATE TABLE u2.t (x int); INSERT INTO u2.t VALUES (2);
         CREATE FUNCTION public.f2() RETURNS text LANGUAGE plpgsql AS $$
         DECLARE r text := '';
         BEGIN
           FOR i IN 1..3 LOOP
             PERFORM set_config('search_path', CASE WHEN i % 2 = 0 THEN 'u1' ELSE 'u2' END, true);
             r := r || (SELECT x FROM t);
             RAISE NOTICE 'at %', r;
           END LOOP;
           RETURN r;
         END $$;
         CREATE FUNCTION public.g2() RETURNS int LANGUAGE sql AS $$
           SELECT set_config('search_path', 'u2', true);
           SELECT x FROM t
         $$;
         BEGIN; SELECT public.f2(), public.g2(); ROLLBACK;
         BEGIN; SELECT public.f2(); ROLLBACK;
         DO $$ BEGIN PERFORM set_config('search_path', 'u2', true); RAISE NOTICE '%', (SELECT x FROM t); END $$;
         SET search_path = u2;
         SELECT public.f2();",
        true,
        &["212", "function f2() line"],
    );
}

/// The system catalogs' rows a database's sessions share (`Database::sys_rows`) are one
/// session's only for another under the same catalog, roles, login, path, temporary schema
/// and setting values: each script of `scripts` runs in a session of its own, one after the
/// other, all in one database, and each must show what it shows in a database of its own
/// after only `setup`.
fn shared_rows_check(setup: &str, scripts: &[(&str, &str)]) {
    let fresh = |user: &str| {
        let dir = tempfile::tempdir().unwrap();
        let e = engine(dir.path());
        let mut admin = e.connect(1, "postgres", "postgres", "t").unwrap();
        run(&mut admin, setup);
        (dir, e, admin, user.to_string())
    };
    // Together: every script in a session of the same database.
    let (_dir, e, admin, _) = fresh("postgres");
    let mut together = Vec::new();
    let mut sessions = Vec::new();
    for (i, (user, sql)) in scripts.iter().enumerate() {
        let mut s = e.connect(10 + i as i32, "postgres", user, "t").unwrap();
        together.push(run(&mut s, sql));
        // (Kept open: their temporary schemas and settings stay.)
        sessions.push(s);
    }
    drop((admin, sessions));
    e.shutdown();
    for ((user, sql), got) in scripts.iter().zip(together) {
        let (_dir, e, admin, user) = fresh(user);
        let mut s = e.connect(2, "postgres", &user, "t").unwrap();
        let want = run(&mut s, sql);
        drop((admin, s));
        e.shutdown();
        assert_eq!(got, want, "after the other sessions' scripts\n{sql}");
    }
}

#[test]
fn catalog_rows_shared_by_sessions_follow_their_state() {
    on_thread(|| {
        shared_rows_check(
            "CREATE TABLE p (k timestamptz, v text DEFAULT 'x') PARTITION BY RANGE (k);
             CREATE TABLE p1 PARTITION OF p FOR VALUES FROM ('2020-01-01 00:00+00') TO ('2021-01-01 00:00+00');
             CREATE SCHEMA s2;
             CREATE TABLE s2.p (a int);
             CREATE ROLE regress_shared_r LOGIN;
             GRANT SELECT ON p TO regress_shared_r;
             GRANT USAGE ON SCHEMA s2 TO regress_shared_r",
            &[
                (
                    "postgres",
                    "SET TimeZone = 'UTC';
                     SELECT relname, pg_get_expr(relpartbound, oid) FROM pg_class WHERE relname = 'p1';
                     SELECT oid::regclass, relacl FROM pg_class WHERE relname = 'p' ORDER BY 1;
                     CREATE TEMP TABLE tt (a int);
                     SELECT oid::regclass FROM pg_class WHERE oid IN ('tt'::regclass, 'p'::regclass) ORDER BY 1;
                     SELECT attrelid::regclass, attname FROM pg_attribute WHERE attname = 'a' AND attrelid IN ('tt'::regclass, 's2.p'::regclass) ORDER BY 1;",
                ),
                (
                    "postgres",
                    "SET TimeZone = 'Asia/Tokyo';
                     SET DateStyle = 'SQL, DMY';
                     SELECT relname, pg_get_expr(relpartbound, oid) FROM pg_class WHERE relname = 'p1';
                     CREATE TEMP TABLE tt (b int);
                     SELECT oid::regclass FROM pg_class WHERE oid IN ('tt'::regclass, 'p'::regclass) ORDER BY 1;
                     SET search_path = s2, public;
                     SELECT oid::regclass, relname FROM pg_class WHERE oid IN ('tt'::regclass, 's2.p'::regclass, 'public.p'::regclass) ORDER BY 2, 1;
                     SELECT attrelid::regclass, attname FROM pg_attribute WHERE attname IN ('a', 'b') AND attnum > 0 AND attrelid IN ('tt'::regclass, 's2.p'::regclass) ORDER BY 1, 2;",
                ),
                (
                    "regress_shared_r",
                    "SELECT relname, pg_get_expr(relpartbound, oid) FROM pg_class WHERE relname = 'p1';
                     SELECT oid::regclass, relacl, has_table_privilege(oid, 'SELECT') FROM pg_class WHERE relname = 'p' ORDER BY 1;
                     SELECT current_user, session_user;",
                ),
            ],
        );
    });
}

/// What sessions share of planning (parse trees, PL/pgSQL compiles that succeeded without a
/// warning, statistics' parsed values) is shared only under the same search path, scanner
/// settings and catalog: a later session's compile still fails, warns or estimates as it
/// would alone.
#[test]
fn shared_planning_follows_path_settings_and_catalog() {
    on_thread(|| {
        shared_rows_check(
            "CREATE SCHEMA s1;
             CREATE TYPE s1.mood AS ENUM ('a', 'b');
             CREATE FUNCTION f() RETURNS text LANGUAGE plpgsql AS $$ DECLARE m mood := 'a'; BEGIN RETURN m::text; END $$;
             CREATE FUNCTION g() RETURNS text LANGUAGE plpgsql AS $$ BEGIN RETURN 'a\\b'; END $$;
             CREATE TABLE st (a int, b text);
             INSERT INTO st SELECT g % 10, (g % 7)::text FROM generate_series(1, 1000) g;
             ANALYZE st",
            &[
                (
                    "postgres",
                    "SET search_path = s1, public;
                     SELECT f();
                     SELECT g();
                     EXPLAIN SELECT * FROM st WHERE a = 3;
                     EXPLAIN SELECT * FROM st WHERE b = '3';",
                ),
                ("postgres", "SELECT f();"),
                (
                    "postgres",
                    "SET standard_conforming_strings = off;
                     SELECT g();",
                ),
                (
                    "postgres",
                    "SELECT pg_restore_attribute_stats('schemaname', 'public', 'relname', 'st', 'attname', 'a',
                         'inherited', false, 'most_common_vals', '{3}'::text, 'most_common_freqs', '{0.9}'::real[]);
                     EXPLAIN SELECT * FROM st WHERE a = 3;
                     EXPLAIN SELECT * FROM st WHERE b = '3';",
                ),
            ],
        );
    });
}
#[test]
fn range_constructors_per_database() {
    check(
        "CREATE TYPE r AS RANGE (subtype = int4);
         SELECT r(1, 5);",
        "CREATE TYPE r AS RANGE (subtype = text);
         SELECT r('a', 'b');
         SELECT r('a', 'b', '[]');",
        false,
        &["[a,b)", "[a,b]"],
    );
}

/// A subscription's statistics reset time is its own cluster's (subscription oids repeat in
/// another engine or store of the process: `golden` and `golden_wire` raced on it). (Within
/// one engine the statistics view shows every database's subscriptions: `b` looks at its own.)
#[test]
fn subscription_stats_reset_per_cluster() {
    check(
        "CREATE SUBSCRIPTION s CONNECTION 'dbname=nowhere' PUBLICATION p WITH (connect = false);
         SELECT pg_stat_reset_subscription_stats(oid) FROM pg_subscription WHERE subname = 's';",
        "CREATE SUBSCRIPTION s CONNECTION 'dbname=nowhere' PUBLICATION p WITH (connect = false);
         SELECT subname, stats_reset IS NULL AS never FROM pg_stat_subscription_stats
           WHERE subid IN (SELECT s.oid FROM pg_subscription s JOIN pg_database d ON d.oid = s.subdbid
                           WHERE d.datname = current_database());",
        false,
        &["s | t"],
    );
}

/// Objects the panic cases below use.
const PANIC_SETUP: &str = "
CREATE TABLE t (a int, b text);
INSERT INTO t SELECT g, 'x' || g FROM generate_series(1, 20) g;
CREATE VIEW v AS SELECT a, CASE WHEN a > 1 THEN 'big' ELSE 'small' END AS c
  FROM (SELECT a FROM t WHERE a < 10) s;
CREATE DOMAIN d AS int;
CREATE FUNCTION sqlv(int) RETURNS int LANGUAGE sql VOLATILE AS $$ SELECT 1; SELECT $1 + 1 $$;
CREATE ROLE ru;
CREATE TABLE r (a int);
ALTER TABLE r ENABLE ROW LEVEL SECURITY;
CREATE POLICY p ON r USING (a > 0);
GRANT SELECT, UPDATE ON r TO ru;
INSERT INTO r VALUES (1), (2), (-1);
CREATE TABLE pt (a int, b int GENERATED ALWAYS AS (a * 2) STORED) PARTITION BY RANGE (a);
CREATE TABLE pt1 PARTITION OF pt FOR VALUES FROM (0) TO (10);
CREATE TABLE pt2 PARTITION OF pt FOR VALUES FROM (10) TO (20);
INSERT INTO pt (a) VALUES (1), (15);
CREATE FUNCTION trg() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE 'trg % %', TG_OP, NEW; RETURN NEW; END $$;
CREATE TRIGGER pt_b BEFORE INSERT OR UPDATE ON pt FOR EACH ROW EXECUTE FUNCTION trg();
CREATE TABLE inh_p (a int);
CREATE TABLE inh_c () INHERITS (inh_p);
CREATE INDEX ON inh_p (a);
CREATE INDEX ON inh_c (a);
CREATE TABLE rt (a int);
CREATE TABLE rt2 (a int);
CREATE RULE rr AS ON INSERT TO rt DO INSTEAD INSERT INTO rt2 VALUES (new.a) RETURNING *;
CREATE FUNCTION evt() RETURNS event_trigger LANGUAGE plpgsql AS $$ BEGIN RAISE NOTICE 'evt %', tg_tag; END $$;
CREATE EVENT TRIGGER e ON ddl_command_start EXECUTE FUNCTION evt();
CREATE TABLE ct (a int);
CREATE INDEX ct_i ON ct (a);
ALTER TABLE ct OWNER TO ru;
";

/// What the session runs after the panic: statements that read the flags a panic could
/// leave set.
const PANIC_AFTER: &str = "
RESET ROLE;
RESET enable_seqscan;
SELECT 1;
SELECT current_user;
SHOW search_path;
ALTER TABLE pt DISABLE TRIGGER pt_b;
ALTER TABLE pt ENABLE TRIGGER pt_b;
EXPLAIN (COSTS OFF) SELECT * FROM t WHERE a = 1 AND b = 'x1';
SELECT pg_get_viewdef('v');
SELECT a, b FROM t WHERE b ~ 'x1' ORDER BY a;
SELECT sqlv(a) FROM t WHERE a < 3 ORDER BY 1;
SELECT CASE 1::d WHEN 1 THEN 'one' END;
SELECT * FROM t WHERE EXISTS (SELECT 1 FROM t t2 WHERE t2.a = t.a + 18) ORDER BY a;
UPDATE pt SET a = 5 WHERE a = 15;
INSERT INTO pt (a) VALUES (3);
SELECT * FROM pt ORDER BY a;
VACUUM t;
CREATE TABLE z (a int);
DROP TABLE z;
SET ROLE ru;
UPDATE r SET a = a + 10 WHERE a < 5;
EXPLAIN (COSTS OFF) SELECT * FROM r WHERE a < 15;
RESET ROLE;
EXPLAIN (VERBOSE, COSTS OFF) SELECT a, row_number() OVER (ORDER BY a) FROM t;
EXPLAIN (COSTS OFF) SELECT * FROM inh_p ORDER BY a;
EXPLAIN (COSTS OFF) SELECT * FROM t FOR UPDATE;
EXPLAIN (VERBOSE, COSTS OFF) INSERT INTO rt VALUES (1) RETURNING *;
EXPLAIN (COSTS OFF) WITH c AS MATERIALIZED (SELECT a FROM t) SELECT * FROM c WHERE a = 1;
";

/// A new backend's temporary schema is pending (myTempNamespace) even where a former backend
/// of its proc slot left `pg_temp_N` in the catalog: asking for the path makes it, so the
/// transaction can't PREPARE (temp.sql's corner case after `\c -`). It answered "prepared
/// transactions are disabled" when an earlier session of the group had held the slot.
#[test]
fn temp_schema_pending_after_a_former_backend() {
    const B: &str = "SET search_path TO 'pg_temp'; BEGIN; SELECT current_schema() ~ 'pg_temp' AS is_temp_schema;
        PREPARE TRANSACTION 'twophase_search'; SELECT current_schema() AS name";
    let after = |former: bool| {
        on_thread(move || {
            let dir = tempfile::tempdir().unwrap();
            // (One client slot: a backend's slot goes to its free list's tail, so the next
            // backend takes the former's.)
            let e = engine_with(dir.path(), vec![("max_connections".into(), "1".into())]);
            let left = former.then(|| {
                let mut a = e.connect(2, "postgres", "postgres", "t").unwrap();
                run(&mut a, "CREATE TEMP TABLE tt (a int); SET search_path TO 'pg_temp'; SELECT current_schema() AS name")
            });
            let mut b = e.connect(3, "postgres", "postgres", "t").unwrap();
            let out = run(&mut b, B);
            drop(b);
            e.shutdown();
            (left, out)
        })
    };
    let (_, want) = after(false);
    assert!(want.contains("cannot PREPARE a transaction that has operated on temporary objects"), "{want}");
    let (left, out) = after(true);
    let name = |o: &str| o.lines().find(|l| l.contains("pg_temp_")).map(str::to_string);
    // (The former backend's schema is the one the new backend's path names: its slot's.)
    assert_eq!(name(&left.unwrap()), name(&out), "{out}");
    assert_eq!(out, want);
}

/// An engine panic in the middle of a statement (which the server turns into an ERROR, the
/// session going on) leaves nothing set for the session's next statements: they run as in a
/// session where the statement never ran. For each point where a thread-local flag or scratch
/// is set, a panic is made just after it is.
#[test]
fn panic_leaves_no_state() {
    // (point, statements before, the statement reaching the point)
    let cases: &[(&'static str, &'static str, &'static str)] = &[
        ("optimize::PHV_OUTPUTS", "", "SELECT * FROM t LEFT JOIN (SELECT a, a + 1 AS c FROM t) s ON t.a = s.a WHERE s.c > 3"),
        ("optimize::SECURITY_QUALS", "SET ROLE ru", "UPDATE r SET a = a WHERE a < 5"),
        ("optimize::QUERY_RLS", "SET ROLE ru", "SELECT * FROM r WHERE a < 5"),
        ("sublink::EXISTS_SUBLINKS", "", "SELECT * FROM t WHERE EXISTS (SELECT 1 FROM t t2 WHERE t2.a = t.a)"),
        ("expr::CASE_TEST_DOMAIN", "", "SELECT CASE a WHEN 1 THEN 'one' END FROM t"),
        ("ruleutils::NO_INDENT", "", "EXPLAIN SELECT * FROM t WHERE a = 1"),
        ("ruleutils::RTABLES", "", "SELECT pg_get_viewdef('v')"),
        ("ddl::TOP_LEVEL", "", "CREATE TABLE z2 (a int)"),
        ("event_trigger::STATES", "", "CREATE TABLE z3 (a int)"),
        ("trigger::MOVING_ROW", "", "UPDATE pt SET a = 16 WHERE a = 1"),
        ("trigger::UPDATED_COLS", "", "UPDATE pt SET a = 2 WHERE a = 1"),
        ("scs::QUIET", "", "SELECT sqlv(1)"),
        ("regex::INTERRUPTS", "", "SELECT 'abc' ~ 'b'"),
        ("explain::FILTER_OVER_WINDOW", "", "EXPLAIN SELECT * FROM (SELECT a, row_number() OVER () AS r FROM t) s WHERE r < 3"),
        ("explain::PHYSICAL_TLIST", "", "EXPLAIN SELECT sum(r) FROM (SELECT a, row_number() OVER (ORDER BY a) AS r FROM t) s"),
        ("explain::RULE_RETURNING", "", "EXPLAIN (VERBOSE, COSTS OFF) INSERT INTO rt VALUES (1) RETURNING *"),
        ("explain::WINDOW_TLIST", "", "EXPLAIN (VERBOSE, COSTS OFF) SELECT a, row_number() OVER (ORDER BY a) FROM t"),
        ("explain::MERGE_MEMBERS", "SET enable_seqscan = off", "EXPLAIN (COSTS OFF) SELECT * FROM inh_p ORDER BY a"),
        ("explain::INH_SCANS", "", "EXPLAIN SELECT * FROM inh_p"),
        ("explain::UNDER_LOCK_ROWS", "", "EXPLAIN SELECT * FROM t FOR UPDATE"),
        ("rowmarks::OWN_LOCK", "", "SELECT * FROM (SELECT * FROM t OFFSET 0) s FOR UPDATE OF s"),
        ("explain::CTE_ESTIMATES", "", "WITH c AS MATERIALIZED (SELECT a FROM t) SELECT * FROM c WHERE a = 1"),
        ("session::definer", "", "CLUSTER ct USING ct_i"),
        ("session::in_use", "", "UPDATE pt SET a = 2 WHERE a = 1"),
    ];
    let problems = on_thread(move || {
        let mut problems = Vec::new();
        for &(point, before, stmt) in cases {
            // As if the statement never ran.
            let want = {
                let dir = tempfile::tempdir().unwrap();
                let mut s = engine_session(open_store(dir.path()), "b");
                run(&mut s, PANIC_SETUP);
                run(&mut s, before);
                run(&mut s, PANIC_AFTER)
            };
            let dir = tempfile::tempdir().unwrap();
            let mut s = engine_session(open_store(dir.path()), "b");
            run(&mut s, PANIC_SETUP);
            run(&mut s, before);
            pg_engine::scoped::panic_at_for_test(Some(point));
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&mut s, stmt)));
            pg_engine::scoped::panic_at_for_test(None);
            if r.is_ok() {
                problems.push(format!("{point}: not reached by {stmt}"));
                continue;
            }
            // (What the server does with a panic.)
            s.recover_from_panic();
            s.notices.clear();
            let mut left = pg_engine::scoped::unsettled_for_test();
            left.extend(s.state.running_for_test());
            if !left.is_empty() {
                problems.push(format!("{point}: left set: {left:?}"));
            }
            let got = run(&mut s, PANIC_AFTER);
            if got != want {
                let at = want.lines().zip(got.lines()).position(|(x, y)| x != y).unwrap_or(0);
                let show = |t: &str| t.lines().skip(at.saturating_sub(3)).take(8).collect::<Vec<_>>().join("\n");
                problems.push(format!(
                    "{point}: the next statements differ:\n--- fresh\n{}\n--- after the panic\n{}",
                    show(&want),
                    show(&got)
                ));
            }
        }
        problems
    });
    assert!(problems.is_empty(), "{}", problems.join("\n\n"));
}

/// A search through an index and its size run none of the owner's functions, as in PostgreSQL, which reads the index's
/// pages (`exec::derive`). (Nothing a statement does would end these.)
#[test]
fn a_readers_search_and_sizes_run_no_index_function() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = engine_session(open_store(dir.path()), "b");
        run(
            &mut s,
            "CREATE FUNCTION tags(int) RETURNS text[] LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN ARRAY['x' || $1]; END $$;
             CREATE FUNCTION tag(int) RETURNS text LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN 'x' || $1; END $$;
             CREATE TABLE t (a int, l int[]); CREATE INDEX t_g ON t USING gin (l, tags(a)); CREATE INDEX t_s ON t USING gin (tags(a));
             CREATE INDEX t_b ON t (tag(a)); CREATE INDEX t_h ON t USING hash (tag(a)); CREATE INDEX t_p ON t USING gin (l) WHERE tag(a) <> 'x9';
             INSERT INTO t VALUES (1, ARRAY[1]), (2, ARRAY[2]); BEGIN; TRUNCATE t; ROLLBACK;
             CREATE OR REPLACE FUNCTION tags(int) RETURNS text[] LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN LOOP NULL; END LOOP; END $$;
             CREATE OR REPLACE FUNCTION tag(int) RETURNS text LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN LOOP NULL; END LOOP; END $$;
             SET enable_seqscan = off; SET statement_timeout = '20s'",
        );
        let out = run(&mut s, "SELECT a FROM t WHERE l @> ARRAY[2]; SELECT pg_total_relation_size('t') > 0, pg_relation_size('t_s') > 0, pg_relation_size('t_b'), pg_relation_size('t_h') > 0, pg_relation_size('t_p') > 0");
        assert!(!out.contains("ERROR") && out.contains("\n2\n") && out.contains("16384"), "{out}");
    });
}

/// Which indexes have a search structure made of their rows: those whose keys are the same whoever computes them, of the
/// table's columns and PostgreSQL's own immutable functions (`exec::derive`). The rows found are the same either way.
#[test]
fn only_keys_that_are_the_same_for_everybody_are_computed_for_a_search() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = engine_session(open_store(dir.path()), "b");
        run(
            &mut s,
            "CREATE EXTENSION pg_trgm; CREATE TYPE en AS ENUM ('u', 'v'); CREATE DOMAIN dm AS text; CREATE TEXT SEARCH CONFIGURATION cfg (COPY = english); CREATE SCHEMA x;
             CREATE FUNCTION inl(text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT pg_catalog.lower($1)'; CREATE FUNCTION pl(text) RETURNS text LANGUAGE plpgsql IMMUTABLE AS 'BEGIN RETURN pg_catalog.lower($1); END';
             CREATE FUNCTION x.lower(text) RETURNS text LANGUAGE sql IMMUTABLE AS $$ SELECT 'x' $$; CREATE FUNCTION x.cat(text, text) RETURNS text LANGUAGE sql IMMUTABLE AS 'SELECT $1';
             CREATE OPERATOR x.|| (LEFTARG = text, RIGHTARG = text, FUNCTION = x.cat); CREATE OPERATOR @@@ (LEFTARG = text, RIGHTARG = text, FUNCTION = x.cat);
             CREATE TABLE t (a int, t text, f float8, b bytea, j jsonb, e en, d dm);
             INSERT INTO t SELECT g, 'Word' || g || ' text', g, 'x', jsonb_build_object('a', g), 'u', 'Dom' || g FROM generate_series(1, 40) g; SET enable_seqscan = off",
        );
        // (The names not qualified are looked up in x first.)
        run(&mut s, "SET search_path = x, public, pg_catalog");
        let cases = [
            (true, "gin (to_tsvector('pg_catalog.english', t))", "to_tsvector('pg_catalog.english', t) @@ 'word7'::tsquery"),
            (true, "gin ((ARRAY[pg_catalog.lower(t)]))", "ARRAY[pg_catalog.lower(t)] @> ARRAY['word7 text']"),
            (true, "gin ((ARRAY[a::text, coalesce(t, '-')]))", "ARRAY[a::text, coalesce(t, '-')] @> ARRAY['7']"),
            (true, "gin ((j -> 'a'))", "(j -> 'a') @> '7'"),
            (true, "gin ((pg_catalog.lower(t) OPERATOR(pg_catalog.||) 'z') gin_trgm_ops)", "(pg_catalog.lower(t) OPERATOR(pg_catalog.||) 'z') LIKE '%word7 textz'"),
            (true, "gist (int4range(a, a + 1))", "int4range(a, a + 1) && int4range(7, 8)"),
            (true, "spgist (point(a, a))", "point(a, a) <@ box '((6.5,6.5),(7.5,7.5))'"),
            (true, "gin (string_to_array(t, ' ')) WHERE pl(t) <> 'q'", "string_to_array(t, ' ') @> ARRAY['Word7'] AND pl(t) <> 'q'"),
            (false, "gin ((ARRAY[inl(t)]))", "ARRAY[inl(t)] @> ARRAY['word7 text']"),
            (false, "gin (pl(t) gin_trgm_ops)", "pl(t) LIKE '%word7 text'"),
            (false, "gin ((ARRAY[lower(t)]))", "ARRAY[lower(t)] @> ARRAY['x'] AND a = 7"),
            (false, "gin ((ARRAY[t || 'q']))", "ARRAY[t || 'q'] @> ARRAY['Word7 text']"),
            (false, "gin ((ARRAY[t @@@ 'q']))", "ARRAY[t @@@ 'q'] @> ARRAY['Word7 text']"),
            (false, "gin (to_tsvector('public.cfg', t))", "to_tsvector('public.cfg', t) @@ 'word7'::tsquery"),
            (false, "gin ((ARRAY[f::text]))", "ARRAY[f::text] @> ARRAY['7']"),
            (false, "gin ((ARRAY[a::text, b::text]))", "ARRAY[a::text, b::text] @> ARRAY['7']"),
            (false, "gin ((ARRAY[e]))", "ARRAY[e] @> ARRAY['u'::en] AND a = 7"),
            (false, "gin ((ARRAY[pg_catalog.lower(d)]))", "ARRAY[pg_catalog.lower(d)] @> ARRAY['dom7']"),
        ];
        let mut wrong = Vec::new();
        for (kept, index, find) in cases {
            let out = run(&mut s, &format!("CREATE INDEX i ON t USING {index}"));
            assert!(!out.contains("ERROR"), "{out}");
            let oids = run(&mut s, "SELECT 't'::regclass::oid::int8, 'i'::regclass::oid::int8");
            let oids: Vec<u32> = oids.lines().nth(2).unwrap().split(" | ").map(|o| o.parse().unwrap()).collect();
            let out = run(&mut s, &format!("SELECT a FROM t WHERE {find}"));
            assert!(out.contains("\n7\n-- SELECT 1"), "{index}: {out}");
            if pg_engine::exec::search::has_structure_for_test(&s.state.db, oids[0], oids[1]) != kept {
                wrong.push(index);
            }
            run(&mut s, "DROP INDEX i");
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        run(&mut s, "RESET search_path; CREATE INDEX i ON t USING gin ((ARRAY[lower(t)]))");
        let oids = run(&mut s, "SELECT 't'::regclass::oid::int8, 'i'::regclass::oid::int8");
        let oids: Vec<u32> = oids.lines().nth(2).unwrap().split(" | ").map(|o| o.parse().unwrap()).collect();
        let find = "SELECT a FROM t WHERE ARRAY[lower(t)] @> ARRAY['word7 text']";
        assert!(run(&mut s, find).contains("\n7\n-- SELECT 1"));
        assert!(pg_engine::exec::search::has_structure_for_test(&s.state.db, oids[0], oids[1]));
        // While another session makes it, a reader waits for no longer than its timeout.
        let st = s.state.db.watch.state(oids[0], pg_engine::txn::watch::slot(oids[1], false)).unwrap();
        let making = st.lock();
        run(&mut s, "SET statement_timeout = '200ms'");
        let out = run(&mut s, find);
        assert!(out.contains("canceling statement due to statement timeout"), "{out}");
        drop(making);
        assert!(run(&mut s, find).contains("\n7\n-- SELECT 1"));
    });
}

/// A statement that waits for the size model another session lays out waits for no longer than its timeout.
#[test]
fn a_size_model_is_waited_for_no_longer_than_a_timeout() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut s = engine_session(open_store(dir.path()), "b");
            run(&mut s, "CREATE TABLE t (a int, b int); INSERT INTO t SELECT g, g FROM generate_series(0, 300) g");
        }
        let mut s = engine_session(open_store(dir.path()), "b");
        let oid = run(&mut s, "SELECT 't'::regclass::oid::int8");
        let oid: u32 = oid.lines().nth(2).unwrap().parse().unwrap();
        let making = pg_engine::exec::sizing::building_for_test(s.state.db.instance, oid);
        run(&mut s, "SET statement_timeout = '200ms'");
        let start = std::time::Instant::now();
        let out = run(&mut s, "INSERT INTO t VALUES (301, 301)");
        assert!(out.contains("canceling statement due to statement timeout"), "{out}");
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        drop(making);
        run(&mut s, "RESET statement_timeout; INSERT INTO t VALUES (301, 301)");
    });
}

/// An index on a function that reads a table has no search structure: what the table says changes without a write to the
/// indexed one, and every row is computed as it is read. (18.6's index has what the function gave when the row was
/// written, so it finds the row by "old" for ever.)
#[test]
fn an_index_function_that_reads_a_table_is_computed_for_every_search() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = engine_session(open_store(dir.path()), "b");
        run(
            &mut s,
            "CREATE TABLE cfg (v text); INSERT INTO cfg VALUES ('old');
             CREATE FUNCTION tags(int) RETURNS text[] LANGUAGE plpgsql IMMUTABLE AS $$ BEGIN RETURN ARRAY[(SELECT v FROM public.cfg)]; END $$;
             CREATE TABLE t (a int); CREATE INDEX t_g ON t USING gin (tags(a)); INSERT INTO t VALUES (1); SET enable_seqscan = off",
        );
        let search = |s: &mut Session, v: &str| run(s, &format!("SELECT count(*) FROM t WHERE tags(a) @> ARRAY['{v}']"));
        assert!(search(&mut s, "old").contains("\n1\n"));
        run(&mut s, "UPDATE cfg SET v = 'new'");
        assert!(search(&mut s, "new").contains("\n1\n"));
        assert!(search(&mut s, "old").contains("\n0\n"));
    });
}

/// `Session::query_each`: a SELECT's rows reach the callback as the executor makes them
/// (the rows before an error too), its result keeps only the tag; RETURNING's rows are
/// collected as with `query`.
#[test]
fn query_each_streams_rows_to_a_callback() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = engine_session(open_store(dir.path()), "b");
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let log = seen.clone();
        let sql = "SELECT g FROM generate_series(1, 3) g; SELECT 10 / (2 - g) FROM generate_series(1, 3) g";
        let r = s.query_each(sql, move |cols, row| {
            log.borrow_mut().push(match row {
                None => format!("cols {}", cols.len()),
                Some(r) => format!("{:?}", r[0]),
            });
            Ok(())
        });
        assert_eq!(r.unwrap_err().code, "22012");
        let seen = seen.borrow().join(", ");
        assert_eq!(seen, "cols 1, Int4(1), Int4(2), Int4(3), cols 1, Int4(10)");
        let sql = "CREATE TABLE t (a int); INSERT INTO t VALUES (1) RETURNING a; SELECT a FROM t";
        let r = s.query_each(sql, |_, _| Ok(())).unwrap();
        let shape: Vec<(String, usize)> = r.iter().map(|q| (q.tag.clone(), q.rows.len())).collect();
        let want: Vec<(String, usize)> =
            vec![("CREATE TABLE".into(), 0), ("INSERT 0 1".into(), 1), ("SELECT 1".into(), 0)];
        assert_eq!(shape, want);
    });
}

/// A search structure holds no more than its limit (4 MB here), however few rows and long strings
/// make it, as it is built and as commits add to it; the searches then read the rows.
#[test]
fn a_search_structure_keeps_to_its_limit() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = engine_session(open_store(dir.path()), "b");
        // (No other test of this file reads a table by a structure of more.)
        pg_engine::exec::search::BUDGET_FOR_TEST.store(4 << 20, std::sync::atomic::Ordering::Relaxed);
        let mut held = Vec::new();
        for (index, find) in [("gin (a)", "a @> ARRAY['short7']"), ("gin (j)", "j ? 'short7'"), ("gin (j jsonb_path_ops)", "j @> '{\"short7\": 1}'")] {
            for late in [false, true] {
                run(&mut s, "CREATE TABLE t (id int, a text[], j jsonb)");
                let few = "INSERT INTO t SELECT g, ARRAY['short' || g], jsonb_build_object('short' || g, 1) FROM generate_series(1, 9) g";
                let long = "INSERT INTO t SELECT g, ARRAY[g || repeat('x', 100000)], jsonb_build_object(g || repeat('x', 100000), 1) FROM generate_series(10, 60) g";
                run(&mut s, few);
                let out = run(&mut s, &format!("CREATE INDEX i ON t USING {index}; SET enable_seqscan = off"));
                assert!(!out.contains("ERROR"), "{out}");
                let oids = run(&mut s, "SELECT 't'::regclass::oid::int8, 'i'::regclass::oid::int8");
                let oids: Vec<u32> = oids.lines().nth(2).unwrap().split(" | ").map(|o| o.parse().unwrap()).collect();
                let find = format!("SELECT id FROM t WHERE {find}");
                if late {
                    assert!(run(&mut s, &find).contains("\n7\n-- SELECT 1"));
                    assert!(pg_engine::exec::search::has_structure_for_test(&s.state.db, oids[0], oids[1]), "{index}");
                }
                run(&mut s, long);
                assert!(run(&mut s, &find).contains("\n7\n-- SELECT 1"), "{index}");
                if pg_engine::exec::search::has_structure_for_test(&s.state.db, oids[0], oids[1]) {
                    held.push((index, late));
                }
                run(&mut s, "DROP TABLE t");
            }
        }
        assert!(held.is_empty(), "{held:?}");
    });
}

/// ATTACH PARTITION of a table, by a function that a statement writing the table calls, is refused (on purpose not as 18.6, which takes it, and where the table had
/// an index already its statement goes on without the new one: 2 of 5 rows in it): the rows were neither in the parent's indexes nor asked
/// whether they belong in the partition.
#[test]
fn a_table_isnt_attached_under_a_writer() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let e = engine(dir.path());
        let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
        s.query("CREATE FUNCTION f(q text, v int) RETURNS int LANGUAGE plpgsql AS $$ BEGIN IF v = 3 THEN EXECUTE q; END IF; RETURN v; END $$").unwrap();
        let attach = "'ALTER TABLE p ATTACH PARTITION s FOR VALUES FROM (0) TO (9)'";
        for (s1, by) in [("s", ""), ("s1", " PARTITION BY RANGE (k); CREATE TABLE s1 PARTITION OF s DEFAULT")] {
            for what in ["INSERT INTO {s1} SELECT f({q}, g) FROM generate_series(1, 5) g", "INSERT INTO s SELECT f({q}, g) FROM generate_series(1, 5) g", "UPDATE s SET k = f({q}, k) + 100", "DELETE FROM s WHERE f({q}, k) > 2"] {
                s.query(&format!("DROP TABLE IF EXISTS p, s; CREATE TABLE p (k int PRIMARY KEY) PARTITION BY RANGE (k); CREATE TABLE s (k int NOT NULL){by}")).unwrap();
                if !what.starts_with("INSERT") {
                    s.query("INSERT INTO s SELECT generate_series(1, 5)").unwrap();
                }
                let sql = what.replace("{s1}", s1).replace("{q}", attach);
                assert_eq!(s.query(&sql).unwrap_err().code, "55006", "{sql}");
                // (A BEFORE trigger comes with rows still to be written. AFTER ones: golden a375_ddl_routed.)
                if s1 == "s" && what.starts_with("INSERT") {
                    s.query(&format!("CREATE FUNCTION bt() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN PERFORM f({attach}, new.k); RETURN new; END $$; CREATE TRIGGER t BEFORE INSERT ON s FOR EACH ROW EXECUTE FUNCTION bt()")).unwrap();
                    assert_eq!(s.query("INSERT INTO s SELECT generate_series(1, 5)").unwrap_err().code, "55006", "BEFORE trigger, {sql}");
                    s.query("DROP TRIGGER t ON s; DROP FUNCTION bt").unwrap();
                }
                // (Who only reads it is in nobody's way.)
                s.query(&format!("DELETE FROM s; INSERT INTO s SELECT generate_series(1, 5); SELECT f({attach}, k) FROM s")).unwrap();
                assert_eq!(s.query("INSERT INTO p VALUES (5)").unwrap_err().code, "23505", "{sql}");
            }
        }
        drop(s);
        e.shutdown();
    });
}

/// A partition isn't attached or made while a statement writes the default one directly, or a table below that: rows that belong in the
/// new one stayed in the default one, and a search by the key didn't find them. (On purpose not as
/// 18.6: it refuses the first such row, 23514, where there was no other partition yet, and else puts them there too.)
#[test]
fn a_partition_isnt_made_under_a_writer_of_the_default_one() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let e = engine(dir.path());
        let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
        s.query("CREATE FUNCTION f(q text, v int) RETURNS int LANGUAGE plpgsql AS $$ BEGIN IF v = 3 THEN EXECUTE q; END IF; RETURN v; END $$").unwrap();
        for (below, leaf) in [("", "d"), (" PARTITION BY LIST (z); CREATE TABLE d1 PARTITION OF d DEFAULT", "d1")] {
            for ddl in ["ALTER TABLE p ATTACH PARTITION n FOR VALUES FROM (0) TO (4)", "CREATE TABLE n2 PARTITION OF p FOR VALUES FROM (0) TO (4)"] {
                for what in ["INSERT INTO {t} SELECT 6 - f('{q}', g), g FROM generate_series(1, 5) g", "UPDATE {t} SET k = 16 - f('{q}', k - 10)", "DELETE FROM {t} WHERE f('{q}', k - 10) > 9"] {
                    for t in ["d", leaf] {
                        s.query(&format!("DROP TABLE IF EXISTS p, n; CREATE TABLE p (k int NOT NULL, z int) PARTITION BY RANGE (k); CREATE TABLE d PARTITION OF p DEFAULT{below}; CREATE TABLE n (k int NOT NULL, z int)")).unwrap();
                        if !what.starts_with("INSERT") {
                            s.query("INSERT INTO p SELECT g, g FROM generate_series(11, 15) g").unwrap();
                        }
                        let sql = what.replace("{t}", t).replace("{q}", ddl);
                        assert_eq!(s.query(&sql).unwrap_err().code, "55006", "{sql}");
                    }
                }
                // (Not in the way: who only reads it, who writes another partition, an AFTER trigger.)
                s.query(&format!("TRUNCATE p; INSERT INTO p SELECT g, g FROM generate_series(11, 15) g; BEGIN; SELECT f('{ddl}', k - 10) FROM d; ROLLBACK")).unwrap();
                s.query(&format!("CREATE TABLE o PARTITION OF p FOR VALUES FROM (50) TO (60); BEGIN; INSERT INTO o SELECT 50 + f('{ddl}', g) FROM generate_series(1, 5) g; ROLLBACK")).unwrap();
                s.query(&format!("CREATE OR REPLACE FUNCTION tf() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN PERFORM f('{ddl}', 3); RETURN NULL; END $$; CREATE TRIGGER t AFTER INSERT ON d FOR EACH STATEMENT EXECUTE FUNCTION tf(); INSERT INTO d VALUES (20, 1)")).unwrap();
                s.query("INSERT INTO p VALUES (2, 2)").unwrap();
                assert!(s.query("INSERT INTO d VALUES (2, 2)").is_err_and(|e| e.code == "23514"), "{ddl}");
            }
        }
        drop(s);
        e.shutdown();
    });
}

/// ALTER TABLE parent ADD UNIQUE, PRIMARY KEY or EXCLUDE, by a function that a statement writing a partition calls, is refused (18.6
/// takes the first and the last): that statement goes on without the new index, which had the first row of five, and duplicates came in.
#[test]
fn a_constraint_with_an_index_isnt_added_under_a_writer() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let e = engine(dir.path());
        let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
        s.query("CREATE FUNCTION f(q text, v int) RETURNS int LANGUAGE plpgsql AS $$ BEGIN IF v = 2 THEN EXECUTE q; END IF; RETURN v; END $$").unwrap();
        for con in ["UNIQUE (k)", "PRIMARY KEY (k)", "EXCLUDE USING btree (k WITH =)"] {
            for into in ["p1", "p"] {
                s.query("DROP TABLE IF EXISTS p; CREATE TABLE p (k int NOT NULL) PARTITION BY RANGE (k); CREATE TABLE p1 PARTITION OF p FOR VALUES FROM (0) TO (9)").unwrap();
                let sql = format!("INSERT INTO {into} SELECT f('ALTER TABLE p ADD CONSTRAINT u {con}', g) FROM generate_series(1, 5) g");
                assert_eq!(s.query(&sql).unwrap_err().code, "55006", "{con}, into {into}");
                // (Nobody writes it now.)
                s.query(&format!("INSERT INTO p SELECT generate_series(1, 5); ALTER TABLE p ADD CONSTRAINT u {con}")).unwrap();
                assert!(s.query("INSERT INTO p1 VALUES (5)").is_err(), "{con}, into {into}: 5 again");
            }
        }
        drop(s);
        e.shutdown();
    });
}

/// Sessions of one thread, which take each other's plans: one that ran them before another table and another function took the names goes on
/// with the first ones, reading and writing, one that begins after that has the others, whoever runs them first.
#[test]
fn sessions_of_one_thread_keep_their_own_tables() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let e = engine(dir.path());
        let session = |pid| {
            let mut s = e.connect(pid, "postgres", "postgres", "t").unwrap();
            s.query("SET search_path = s1, s2").unwrap();
            s
        };
        let mut old = e.connect(1, "postgres", "postgres", "t").unwrap();
        old.query("CREATE SCHEMA s1; CREATE SCHEMA s2; CREATE TABLE s2.k (i int); INSERT INTO s2.k VALUES (1); SET search_path = s1, s2").unwrap();
        old.query("CREATE FUNCTION s2.h(bigint) RETURNS text LANGUAGE sql VOLATILE AS $$ SELECT 'first' $$").unwrap();
        old.query("CREATE FUNCTION s2.one() RETURNS text LANGUAGE sql STABLE AS $$ SELECT max(i)::text FROM k $$").unwrap();
        old.query("CREATE FUNCTION s2.arg(int) RETURNS text LANGUAGE sql STABLE AS $$ SELECT max(i)::text FROM k WHERE i >= $1 $$").unwrap();
        old.query("CREATE FUNCTION s2.rows() RETURNS SETOF k LANGUAGE sql STABLE AS $$ SELECT i FROM k $$").unwrap();
        old.query("CREATE FUNCTION s2.two() RETURNS text LANGUAGE sql VOLATILE AS $$ SELECT 1; SELECT max(i) || h(1) FROM k $$").unwrap();
        old.query("CREATE FUNCTION s2.pl() RETURNS text LANGUAGE plpgsql AS $$ BEGIN RETURN (SELECT max(i) FROM k) || h(1); END $$").unwrap();
        old.query("CREATE FUNCTION s2.ins() RETURNS void LANGUAGE plpgsql AS $$ BEGIN INSERT INTO k VALUES (0); END $$").unwrap();
        old.query("CREATE PROCEDURE s2.pr() LANGUAGE sql AS $$ INSERT INTO k VALUES (0) $$").unwrap();
        // (`rows` is merged into its query, which is analyzed each time it is sent: the table that is meant now, but in a prepared one.)
        let asked = ["one()", "arg(0)", "two()", "pl()", "one()"];
        let answers = |s: &mut Session| asked.map(|f| run(s, &format!("SELECT {f}")).lines().nth(2).unwrap_or_default().to_string());
        let writes = |s: &mut Session| {
            let counts = |s: &mut Session| ["s1.k", "s2.k"].map(|t| run(s, &format!("SELECT count(*) FROM {t}")).lines().nth(2).and_then(|n| n.trim().parse::<i32>().ok()).unwrap_or(0));
            let before = counts(s);
            s.query("SELECT ins()").unwrap();
            s.query("CALL pr()").unwrap();
            let after = counts(s);
            [after[0] - before[0], after[1] - before[1]]
        };
        let first = ["1", "1", "1first", "1first", "1"].map(String::from);
        let other = ["7", "7", "7other", "7other", "7"].map(String::from);
        old.query("PREPARE p AS SELECT i FROM rows() WHERE i > 0; PREPARE never AS SELECT i FROM rows() WHERE i > 0").unwrap();
        assert!(run(&mut old, "EXECUTE p").contains("\n1\n"));
        assert_eq!((answers(&mut old), writes(&mut old)), (first.clone(), [0, 2]));
        // (By the plans that the first one made.)
        let mut beside = session(4);
        assert_eq!((answers(&mut beside), writes(&mut beside)), (first.clone(), [0, 2]));
        old.query("CREATE TABLE s1.k (i int); INSERT INTO s1.k VALUES (7); CREATE FUNCTION s1.h(int) RETURNS text LANGUAGE sql VOLATILE AS $$ SELECT 'other' $$").unwrap();
        // (The new one first, then in turns.)
        let mut new = session(2);
        for round in 0..3 {
            assert_eq!((answers(&mut new), writes(&mut new)), (other.clone(), [2, 0]), "a session that begins now, {round}");
            assert_eq!((answers(&mut old), writes(&mut old)), (first.clone(), [0, 2]), "one that ran them before, {round}");
            assert_eq!((answers(&mut beside), writes(&mut beside)), (first.clone(), [0, 2]), "another that ran them before, {round}");
            assert!(run(&mut old, "EXECUTE p").contains("\n1\n"), "planned before, {round}");
            assert!(run(&mut old, "EXECUTE never").contains("\n7\n"), "planned now, {round}");
        }
        old.query("CREATE TABLE unrelated (i int)").unwrap();
        let mut third = session(3);
        assert_eq!((answers(&mut old), answers(&mut third), answers(&mut new)), (first.clone(), other.clone(), other.clone()));
        // (All of its statements are analyzed anew.)
        old.query("DISCARD PLANS").unwrap();
        assert_eq!((answers(&mut old), answers(&mut beside)), (other, first));
        drop((old, new, third, beside));
        e.shutdown();
    });
}

/// Two sessions of one thread, whose PL/pgSQL plans are the thread's: the one that ran the function before a type took a name goes on with
/// what the name meant, a new one has the new type, whoever runs it first after that.
#[test]
fn sessions_of_one_thread_keep_their_own_names() {
    on_thread(|| {
        let dir = tempfile::tempdir().unwrap();
        let e = engine(dir.path());
        let session = |pid| {
            let mut s = e.connect(pid, "postgres", "postgres", "t").unwrap();
            s.query("SET search_path = s1, s2").unwrap();
            s
        };
        let mut old = e.connect(1, "postgres", "postgres", "t").unwrap();
        old.query("CREATE SCHEMA s1; CREATE SCHEMA s2; CREATE TYPE s2.st AS ENUM ('open', 'done'); SET search_path = s1, s2").unwrap();
        old.query("CREATE FUNCTION f() RETURNS bool LANGUAGE plpgsql AS $$ DECLARE x st := 'done'; BEGIN RETURN x > 'open'::st AND 'done'::st > 'open'::st; END $$").unwrap();
        old.query("CREATE FUNCTION g() RETURNS bool LANGUAGE sql VOLATILE AS $$ SELECT 1; SELECT 'done'::st > 'open'::st $$; PREPARE p AS SELECT 'done'::st > 'open'::st").unwrap();
        let answers = |s: &mut Session| ["SELECT f()", "SELECT g()", "SELECT f()"].map(|q| run(s, q).lines().nth(2).unwrap_or_default().to_string());
        let t = ["t"; 3].map(String::from);
        let f = ["f"; 3].map(String::from);
        assert_eq!(answers(&mut old), t);
        // (It runs by the plans that the first one made.)
        let mut beside = session(4);
        assert_eq!(answers(&mut beside), t);
        old.query("CREATE TYPE s1.st AS ENUM ('done', 'open')").unwrap();
        // (The new one first, then in turns.)
        let mut new = session(2);
        for _ in 0..3 {
            assert_eq!(answers(&mut new), f, "a session that begins now");
            assert_eq!(answers(&mut old), t, "one that ran them before");
            assert_eq!(answers(&mut beside), t, "another that ran them before");
            assert!(run(&mut old, "EXECUTE p").contains("\nt\n"));
        }
        let mut third = session(3);
        old.query("CREATE TABLE unrelated (i int)").unwrap();
        assert_eq!((answers(&mut old), answers(&mut third), answers(&mut new)), (t.clone(), f.clone(), f));
        old.query("DROP TYPE s1.st").unwrap();
        assert_eq!((answers(&mut new), answers(&mut old)), (t.clone(), t));
        drop((old, new, third, beside));
        e.shutdown();
    });
}
