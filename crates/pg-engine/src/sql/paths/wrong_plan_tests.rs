//! `ExecCtx::bad_plan`: a statement one of whose plans is wrong fails, whole, before it does anything.

use crate::engine::{Engine, EngineOptions};
use crate::exec::ExecCtx;
use crate::session::Session;
use crate::sql::plan::Plan;
use crate::types::Value;

/// The planner's checks as no statement known sets them off: a level that scans the table `broken` is called wrong once it is
/// planned, one with `broken_early` as its planning starts.
pub(super) fn break_level(ctx: &ExecCtx, plan: &Plan, early: bool) {
    fn scans(p: &Plan, name: &str) -> bool {
        match p {
            Plan::Scan(s) => s.table.name == name,
            _ => crate::sql::explain::plan_children(p).into_iter().any(|c| scans(c, name)),
        }
    }
    if scans(plan, if early { "broken_early" } else { "broken" }) {
        ctx.bad_plan(|| crate::error::internal(WRONG));
    }
}

const WRONG: &str = "a test's wrong plan";

fn run(s: &mut Session, sql: &str) -> String {
    match s.query(sql) {
        Ok(r) => r.last().unwrap().rows.iter().map(|r| r.iter().map(|v| if let Value::Text(t) = v { t.to_string() } else { format!("{v:?}") }).collect::<Vec<_>>().join("|")).collect::<Vec<_>>().join(";"),
        Err(e) => e.message.clone(),
    }
}

fn with(f: impl FnOnce(&mut Session)) {
    let dir = tempfile::tempdir().unwrap();
    let eng = Engine::open(EngineOptions { data_dir: dir.path().into(), sync: false, ..Default::default() }).unwrap();
    let mut s = eng.connect(1, "postgres", "postgres", "wrong-plan-test").unwrap();
    s.query(
        "CREATE TABLE broken (id int PRIMARY KEY, x int); INSERT INTO broken SELECT i, i FROM generate_series(1, 5) i;
         CREATE TABLE broken_early (id int PRIMARY KEY, x int); INSERT INTO broken_early SELECT i, i FROM generate_series(1, 5) i;
         CREATE TABLE fine (id int PRIMARY KEY, x int); INSERT INTO fine SELECT i, i FROM generate_series(1, 5) i;
         ANALYZE broken, broken_early, fine;
         CREATE FUNCTION top() RETURNS int LANGUAGE sql STABLE AS 'SELECT max(x) FROM fine';
         CREATE FUNCTION top_pl() RETURNS int LANGUAGE plpgsql STABLE AS 'BEGIN RETURN (SELECT max(x) FROM fine); END';
         CREATE FUNCTION top_two() RETURNS int LANGUAGE sql STABLE AS 'SELECT 1; SELECT max(x) FROM fine'",
    )
    .unwrap();
    f(&mut s);
}

/// Wherever in the statement the plan is, and whether or not a run comes to it.
#[test]
fn a_statement_with_a_wrong_plan_fails() {
    with(|s| {
        for q in [
            "SELECT * FROM broken",
            "SELECT 1 FROM broken LIMIT 1",
            "SELECT EXISTS (SELECT 1 FROM broken)",
            "SELECT count(*) FROM fine WHERE id IN (SELECT id FROM broken)",
            "SELECT count(*) FROM fine WHERE id NOT IN (SELECT id FROM broken)",
            "SELECT count(*) FROM fine WHERE x = (SELECT max(x) FROM broken)",
            "SELECT count(b.n) FROM fine LEFT JOIN (SELECT id, count(*) AS n FROM broken GROUP BY id) b ON b.id = fine.id",
            "SELECT x, count(*) FROM fine FULL JOIN broken USING (id, x) GROUP BY x ORDER BY x",
            "SELECT id FROM fine UNION ALL SELECT id FROM broken",
            "SELECT id FROM fine EXCEPT SELECT id FROM broken",
            "WITH q AS MATERIALIZED (SELECT id FROM broken) SELECT count(*) FROM fine JOIN q USING (id)",
            "WITH RECURSIVE r(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM r, broken WHERE i < 3 AND broken.id = i) SELECT count(*) FROM r",
            "SELECT sum(l.m) FROM fine, LATERAL (SELECT max(x) AS m FROM broken b WHERE b.id = fine.id) l",
            "SELECT * FROM broken WHERE id = 1 FOR UPDATE",
            // (No run reads these.)
            "WITH q AS (SELECT id FROM broken) SELECT count(*) FROM fine",
            "SELECT CASE WHEN count(*) = 5 THEN 5 ELSE (SELECT max(x) FROM broken) END FROM fine",
            "SELECT count(*) FROM fine WHERE id < 0 AND x = (SELECT max(x) FROM broken b WHERE b.id = fine.id)",
            // (The planner runs a function meanwhile, whose own statements are fine.)
            "SELECT count(*) FROM broken_early WHERE x < top()",
            "SELECT count(*) FROM broken_early WHERE x < top_pl()",
            "SELECT count(*) FROM broken_early JOIN fine USING (id) WHERE fine.x < top_pl() AND fine.id IN (SELECT id FROM fine)",
            "SELECT id FROM fine UNION SELECT id FROM broken_early WHERE x < top_pl()",
            "SELECT id FROM fine UNION SELECT id FROM broken_early WHERE x < top_two()",
            "EXPLAIN SELECT count(*) FROM broken",
            "EXPLAIN ANALYZE SELECT count(*) FROM broken",
            "COPY (SELECT * FROM broken) TO STDOUT",
            "CREATE TABLE c1 AS SELECT * FROM broken",
            "DECLARE c SCROLL CURSOR WITH HOLD FOR SELECT * FROM broken",
            "SET max_parallel_workers_per_gather = 4; SET parallel_setup_cost = 0; SET min_parallel_table_scan_size = 0; SELECT count(*) FROM broken",
        ] {
            assert_eq!(run(s, q), WRONG, "{q}");
        }
        assert_eq!(run(s, "PREPARE p(int) AS SELECT count(*) FROM broken WHERE id > $1"), WRONG);
        assert_eq!(run(s, "SELECT count(*)::text FROM fine WHERE x <= top() AND x <= top_pl()"), "5");
    });
}

/// It does nothing first: no row is changed, and what a WITH query or an earlier part would have written isn't.
#[test]
fn a_wrong_plan_changes_no_row() {
    with(|s| {
        s.query(
            "CREATE TABLE log (id int); CREATE FUNCTION noted(i int) RETURNS int LANGUAGE sql VOLATILE AS 'INSERT INTO log VALUES (i) RETURNING id';
             SET check_function_bodies = off;
             CREATE FUNCTION bump() RETURNS void LANGUAGE sql AS 'UPDATE fine SET x = 0 WHERE id IN (SELECT id FROM broken)';
             CREATE FUNCTION drop_all() RETURNS SETOF int LANGUAGE sql AS 'DELETE FROM fine USING broken WHERE broken.id = fine.id RETURNING fine.id';
             CREATE FUNCTION add_all() RETURNS void LANGUAGE sql AS 'INSERT INTO fine SELECT id + 10, x FROM broken';
             CREATE FUNCTION count_all() RETURNS bigint LANGUAGE sql AS 'DELETE FROM fine WHERE id = 1; SELECT count(*) FROM broken';
             CREATE PROCEDURE clear() LANGUAGE sql AS 'DELETE FROM fine WHERE id IN (SELECT id FROM broken)'",
        )
        .unwrap();
        let all = |s: &mut Session| run(s, "SELECT (SELECT sum(id * x) FROM fine), (SELECT count(*) FROM fine), (SELECT count(*) FROM log)");
        let was = all(s);
        for q in [
            "INSERT INTO fine SELECT id + 10, x FROM broken",
            "INSERT INTO fine SELECT id + 10, x FROM fine UNION ALL SELECT id + 20, x FROM broken",
            "INSERT INTO fine VALUES (11, 1), (12, (SELECT max(x) FROM broken))",
            "INSERT INTO fine VALUES (11, 1) RETURNING (SELECT max(x) FROM broken)",
            "INSERT INTO fine VALUES (1, 1) ON CONFLICT (id) DO UPDATE SET x = (SELECT max(x) FROM broken)",
            "UPDATE fine SET x = fine.x + 1 FROM broken WHERE broken.id = fine.id",
            "UPDATE fine SET x = (SELECT max(x) FROM broken)",
            "UPDATE fine SET x = 0 WHERE NOT EXISTS (SELECT 1 FROM broken WHERE broken.id = fine.id AND broken.x < 0)",
            "DELETE FROM fine USING broken WHERE broken.id = fine.id",
            "EXPLAIN ANALYZE DELETE FROM fine WHERE id NOT IN (SELECT id + 99 FROM broken)",
            "MERGE INTO fine USING broken ON broken.id = fine.id WHEN MATCHED THEN DELETE WHEN NOT MATCHED THEN INSERT VALUES (broken.id, 0)",
            "WITH d AS (DELETE FROM fine WHERE id IN (SELECT id FROM broken) RETURNING *) SELECT count(*) FROM d",
            // (Nothing reads the writing query, which runs all the same.)
            "WITH d AS (DELETE FROM fine WHERE id IN (SELECT id FROM broken)) SELECT 1",
            "WITH d AS (DELETE FROM fine), q AS (SELECT * FROM broken) SELECT 1",
            "SELECT noted(id) FROM fine UNION ALL SELECT id FROM broken",
            "SELECT bump()",
            "SELECT * FROM drop_all()",
            "SELECT add_all()",
            "SELECT count_all()",
            "CALL clear()",
        ] {
            // (In a transaction that goes on: what a statement did before its error would show.)
            s.query("BEGIN; SAVEPOINT a").unwrap();
            assert_eq!(run(s, q), WRONG, "{q}");
            s.query("ROLLBACK TO a").unwrap();
            assert_eq!(all(s), was, "{q}");
            s.query("COMMIT").unwrap();
        }
        assert_eq!(run(s, "UPDATE broken SET x = 0 WHERE id = 1"), WRONG);
        assert_eq!(run(s, "DELETE FROM broken"), WRONG);
    });
}

/// The statement alone fails, not the ones around it.
#[test]
fn a_wrong_plan_is_one_statements() {
    with(|s| {
        s.query(
            "CREATE FUNCTION tries() RETURNS bigint LANGUAGE plpgsql AS $$ BEGIN
               BEGIN PERFORM count(*) FROM broken; EXCEPTION WHEN internal_error THEN NULL; END;
               RETURN (SELECT count(*) FROM fine); END $$;
             CREATE FUNCTION picks() RETURNS bigint LANGUAGE plpgsql AS $$ DECLARE n bigint := 1; BEGIN n := CASE WHEN n = 1 THEN 1 ELSE (SELECT count(*) FROM broken) END; RETURN n; END $$",
        )
        .unwrap();
        // (An expression by itself is planned whole, like a statement, whichever part of it runs.)
        assert_eq!(run(s, "SELECT picks()"), WRONG);
        assert_eq!(run(s, "SELECT tries()::text"), "5");
        assert_eq!(run(s, "SELECT count(*)::text FROM fine WHERE tries() = 5 AND id IN (SELECT id FROM fine)"), "5");
        assert_eq!(run(s, "SELECT * FROM broken"), WRONG);
        assert_eq!(run(s, "SELECT count(*)::text FROM fine"), "5");
    });
}
