//! `vet`: a statement with a plan that has lost a policy's condition, or asks another one first, gives no row and changes none.

use crate::engine::{Engine, EngineOptions};
use crate::session::Session;
use crate::sql::expr::Expr;
use crate::sql::plan::ScanPlan;
use crate::types::Value;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// The scan the check is given in place of `s`, as a fault of the planner would leave it: of a table `lost..` without its
/// conditions, of one `turned..` with them the other way round. `.._tree`: in a join's other tree alone; `.._later`: once
/// `LATER` is set.
static LATER: AtomicBool = AtomicBool::new(false);

pub(super) fn fault(s: &ScanPlan, other_tree: bool) -> ScanPlan {
    let mut s = s.clone();
    if s.table.name.ends_with("_tree") && !other_tree || s.table.name.ends_with("_later") && !LATER.load(Relaxed) {
        return s;
    }
    if s.table.name.starts_with("lost") {
        s.filter = None;
    } else if s.table.name.starts_with("turned")
        && let Some(Expr::And(l)) = &mut s.filter
    {
        l.reverse();
    }
    s
}

fn run(s: &mut Session, sql: &str) -> String {
    match s.query(sql) {
        Ok(r) => r.last().unwrap().rows.iter().map(|r| r.iter().map(|v| if let Value::Text(t) = v { t.to_string() } else { format!("{v:?}") }).collect::<Vec<_>>().join("|")).collect::<Vec<_>>().join(";"),
        Err(e) => e.message.clone(),
    }
}

/// Of a table under a policy (`lost`, `turned` and those with an `other tree`), as the role it holds.
fn with(f: impl FnOnce(&mut Session)) {
    let dir = tempfile::tempdir().unwrap();
    let eng = Engine::open(EngineOptions { data_dir: dir.path().into(), sync: false, ..Default::default() }).unwrap();
    let mut s = eng.connect(1, "postgres", "postgres", "vet-test").unwrap();
    s.query(
        "CREATE TABLE fine (id int PRIMARY KEY, x int); INSERT INTO fine SELECT i, i FROM generate_series(1, 5) i;
         CREATE TABLE allowed (id int PRIMARY KEY); INSERT INTO allowed VALUES (1), (2);
         CREATE FUNCTION seen(i int) RETURNS bool LANGUAGE plpgsql COST 1 AS 'BEGIN RETURN i > 0; END';
         CREATE FUNCTION dear(i int) RETURNS bool LANGUAGE plpgsql COST 100000 AS 'BEGIN RETURN i > 0; END';
         CREATE FUNCTION proof(i int) RETURNS bool LANGUAGE plpgsql COST 1 LEAKPROOF AS 'BEGIN RETURN i > 0; END';
         CREATE FUNCTION above(a int, b int) RETURNS bool LANGUAGE plpgsql COST 1 AS 'BEGIN RETURN a > b; END'; CREATE OPERATOR >>>> (FUNCTION = above, LEFTARG = int, RIGHTARG = int);
         CREATE TYPE mark AS (i int); CREATE FUNCTION marked(i int) RETURNS mark LANGUAGE plpgsql COST 1 AS 'BEGIN RETURN ROW(i); END'; CREATE CAST (int AS mark) WITH FUNCTION marked(int);
         CREATE ROLE held; GRANT ALL ON fine, allowed TO held",
    )
    .unwrap();
    for (t, policy) in [
        ("lost", "x < 3"),
        ("lost_sub", "EXISTS (SELECT 1 FROM allowed a WHERE a.id = x)"),
        ("lost_in", "x IN (SELECT id FROM allowed)"),
        ("turned", "x < 3"),
        ("turned_sub", "EXISTS (SELECT 1 FROM allowed a WHERE a.id = x)"),
        ("lost_later", "x < 3"),
    ] {
        s.query(&format!(
            "CREATE TABLE {t} (id int PRIMARY KEY, x int); INSERT INTO {t} SELECT i, i FROM generate_series(1, 5) i;
             ALTER TABLE {t} ENABLE ROW LEVEL SECURITY; CREATE POLICY p ON {t} USING ({policy}); GRANT ALL ON {t} TO held; ANALYZE {t}"
        ))
        .unwrap();
    }
    s.query("ANALYZE fine, allowed; CREATE VIEW barred WITH (security_barrier) AS SELECT * FROM fine WHERE x < 3; GRANT ALL ON barred TO held;
             CREATE TABLE turned_plain AS SELECT * FROM fine; CREATE VIEW barred_turned WITH (security_barrier) AS SELECT * FROM turned_plain WHERE x < 3;
             CREATE TABLE lost_plain AS SELECT * FROM fine; CREATE VIEW barred_lost WITH (security_barrier) AS SELECT * FROM lost_plain WHERE x < 3; CREATE VIEW over_turned WITH (security_barrier, security_invoker) AS SELECT * FROM turned WHERE seen(id);
             CREATE VIEW over_lost WITH (security_barrier, security_invoker) AS SELECT * FROM lost WHERE id < 9; GRANT ALL ON barred_turned, barred_lost, over_turned, over_lost TO held").unwrap();
    f(&mut s);
}

const LOST: &str = "a row security condition of ";
const TURNED: &str = "a condition of ";

#[test]
fn a_plan_that_breaks_a_policy_gives_no_row_and_changes_none() {
    with(|s| {
        assert_eq!(run(s, "SELECT count(*)::text FROM lost WHERE seen(id)"), "5", "a superuser has no policy");
        s.query(
            "SET ROLE held; SET check_function_bodies = off;
             CREATE FUNCTION pg_temp.bump() RETURNS void LANGUAGE sql AS 'UPDATE lost SET x = 0';
             CREATE FUNCTION pg_temp.take() RETURNS SETOF int LANGUAGE sql AS 'DELETE FROM lost RETURNING id';
             CREATE FUNCTION pg_temp.mix() RETURNS void LANGUAGE sql AS 'MERGE INTO fine USING lost ON lost.id = fine.id WHEN MATCHED THEN DELETE';
             CREATE FUNCTION pg_temp.many() RETURNS bigint LANGUAGE sql AS 'SELECT 1; SELECT count(*) FROM lost';
             CREATE PROCEDURE pg_temp.p() LANGUAGE sql AS 'UPDATE fine SET x = 0 WHERE id IN (SELECT id FROM lost)'",
        )
        .unwrap();
        let all = |s: &mut Session| run(s, "SELECT (SELECT sum(id * x) FROM fine), (SELECT count(*) FROM fine)");
        let was = all(s);
        let mut passed = Vec::new();
        for (q, what) in [
            ("SELECT * FROM lost", LOST),
            ("SELECT x FROM lost WHERE id = 5", LOST),
            ("SELECT * FROM lost_sub", LOST),
            ("SELECT * FROM lost_sub WHERE EXISTS (SELECT 1 FROM allowed a WHERE a.id = lost_sub.id)", LOST),
            ("SELECT * FROM lost_in WHERE seen(id)", LOST),
            ("SELECT * FROM turned WHERE seen(id)", TURNED),
            ("SELECT * FROM turned WHERE 1 / (x - 5) < 1", TURNED),
            ("SELECT * FROM turned_sub WHERE seen(id)", TURNED),
            ("SELECT * FROM turned WHERE dear(id)", TURNED),
            ("SELECT * FROM turned WHERE id >>>> 0", TURNED),
            ("SELECT * FROM turned WHERE (id::mark).i > 0", TURNED),
            ("SELECT * FROM fine JOIN turned t ON t.id = fine.id AND seen(t.id)", TURNED),
            ("SELECT * FROM fine LEFT JOIN turned t ON t.id = fine.id AND seen(t.id)", TURNED),
            ("SELECT * FROM fine WHERE EXISTS (SELECT 1 FROM turned t WHERE t.id = fine.id AND seen(t.id))", TURNED),
            ("SELECT * FROM fine WHERE id NOT IN (SELECT id FROM turned WHERE seen(id))", TURNED),
            ("SELECT (SELECT max(id) FROM turned WHERE seen(id) AND x <= fine.id) FROM fine", TURNED),
            // (A policy under a security_barrier view; the view's own conditions, where it is written through.)
            ("SELECT * FROM over_turned WHERE dear(id)", TURNED),
            ("SELECT * FROM fine JOIN over_turned t ON t.id = fine.id AND t.id >>>> 0", TURNED),
            ("SELECT * FROM over_lost WHERE seen(id)", LOST),
            ("DELETE FROM barred_lost WHERE seen(id)", LOST),
            ("DELETE FROM barred_turned WHERE seen(id)", TURNED),
            ("UPDATE barred_turned SET x = 1 WHERE id >>>> 0", TURNED),
            ("SELECT EXISTS (SELECT 1 FROM lost WHERE x = 5)", LOST),
            ("SELECT count(*) FROM fine JOIN lost USING (id)", LOST),
            ("SELECT count(*) FROM fine JOIN (SELECT id, x + 1 AS y FROM lost) g USING (id)", LOST),
            ("SELECT count(*) FROM fine WHERE id IN (SELECT id FROM lost)", LOST),
            ("SELECT count(*) FROM fine WHERE NOT EXISTS (SELECT 1 FROM lost g WHERE g.id = fine.id)", LOST),
            ("SELECT count(*) FROM fine LEFT JOIN lost g ON g.id = fine.id WHERE g.x IS NULL", LOST),
            ("SELECT sum(l.x) FROM fine, LATERAL (SELECT x FROM lost g WHERE g.id = fine.id OFFSET 0) l", LOST),
            ("SELECT id FROM fine UNION SELECT id FROM lost", LOST),
            ("SELECT id FROM fine ORDER BY id % (SELECT max(x) FROM lost)", LOST),
            ("SELECT id FROM fine GROUP BY id HAVING count(*) > (SELECT count(*) FROM lost)", LOST),
            ("SELECT id FROM fine LIMIT (SELECT count(*) FROM lost)", LOST),
            ("SELECT * FROM generate_series(1, (SELECT max(x) FROM lost))", LOST),
            ("VALUES (1), ((SELECT max(x) FROM lost))", LOST),
            ("SELECT * FROM allowed WHERE id IN (SELECT id FROM fine WHERE x IN (SELECT x FROM lost OFFSET 0) OFFSET 0)", LOST),
            // (No run comes to it.)
            ("SELECT CASE WHEN id > 0 THEN 1 ELSE (SELECT max(x) FROM lost) END FROM fine", LOST),
            ("WITH q AS MATERIALIZED (SELECT * FROM lost) SELECT * FROM q", LOST),
            ("WITH d AS (DELETE FROM fine WHERE id IN (SELECT id FROM lost)) SELECT 1", LOST),
            ("INSERT INTO fine SELECT id + 10, x FROM lost", LOST),
            ("INSERT INTO fine VALUES (11, 1) RETURNING (SELECT max(x) FROM lost)", LOST),
            ("INSERT INTO fine VALUES (1, 1) ON CONFLICT (id) DO UPDATE SET x = (SELECT max(x) FROM lost)", LOST),
            ("UPDATE fine SET x = 0 FROM lost g WHERE g.id = fine.id", LOST),
            ("UPDATE lost SET x = 0", LOST),
            ("DELETE FROM lost", LOST),
            ("DELETE FROM turned WHERE seen(id)", TURNED),
            ("MERGE INTO fine USING lost ON lost.id = fine.id WHEN MATCHED AND (SELECT count(*) FROM lost) > 0 THEN DELETE", LOST),
            ("SELECT pg_temp.bump()", LOST),
            ("SELECT * FROM pg_temp.take()", LOST),
            ("SELECT pg_temp.mix()", LOST),
            ("SELECT pg_temp.many()", LOST),
            ("CALL pg_temp.p()", LOST),
            ("EXPLAIN SELECT * FROM lost", LOST),
            ("COPY (SELECT * FROM lost) TO STDOUT", LOST),
            ("DECLARE c SCROLL CURSOR WITH HOLD FOR SELECT * FROM lost", LOST),
        ] {
            s.query("BEGIN; SAVEPOINT a").unwrap();
            let got = run(s, q);
            if !got.starts_with(what) {
                passed.push(format!("{q}: {got}"));
            }
            s.query("ROLLBACK TO a").unwrap();
            assert_eq!(all(s), was, "{q}");
            s.query("COMMIT").unwrap();
        }
        assert!(passed.is_empty(), "{passed:#?}");
        // (A leakproof one may be asked first.)
        assert_eq!(run(s, "SELECT count(*)::text FROM turned WHERE proof(id)"), "2");
        // (A WITH query nothing reads isn't in the plan.)
        assert_eq!(run(s, "WITH q AS (SELECT * FROM lost) SELECT 'ok'"), "ok");
        assert_eq!(run(s, "SELECT count(*)::text FROM barred WHERE seen(id)"), "2");
    });
}

/// A driver's prepared statement: its plan for other values is the one before with its scan chosen again (`Analyzed::rechosen`).
#[test]
fn a_scan_chosen_again_is_looked_at() {
    with(|s| {
        s.query("SET ROLE held; SET plan_cache_mode = force_custom_plan").unwrap();
        s.parse_message("w", "SELECT x FROM lost_later WHERE id > $1 AND id < 9", &[]).unwrap();
        s.sync().unwrap();
        let ask = |s: &mut Session, i: i32| {
            let r = s
                .bind_message("", "w", vec![Some(i.to_string().into_bytes())], &[], Vec::new(), false)
                .and_then(|_| s.execute_portal("", 0))
                .map(|r| if let crate::session::Outcome::Done(q) = r.0 { q.rows.len() } else { panic!("no rows") });
            s.sync().unwrap();
            r.map_err(|e| e.message.clone())
        };
        for _ in 0..4 {
            assert_eq!([ask(s, 0), ask(s, 1)], [Ok(2), Ok(1)]);
        }
        assert!(s.rechosen_custom_uses() > 0, "no scan was chosen again");
        LATER.store(true, Relaxed);
        for i in [2, 0, 1, 0] {
            let got = ask(s, i);
            assert!(matches!(&got, Err(e) if e.starts_with(LOST)), "{i}: {got:?}");
        }
    });
}

/// The tree a grouping may read in place of the join's own is looked at too, whichever this run takes.
#[test]
fn a_joins_other_trees_are_looked_at() {
    with(|s| {
        s.query(
            "CREATE TABLE lost_tree (id int PRIMARY KEY, g int NOT NULL, f float8, t text); INSERT INTO lost_tree SELECT i, i % 97, i / 1000.0, 'r' || (i % 31) FROM generate_series(1, 20000) i;
             CREATE INDEX ON lost_tree (g); CREATE TABLE names (g int PRIMARY KEY, name text, region int); INSERT INTO names SELECT i, 'name' || i, i % 5 FROM generate_series(0, 96) i;
             ALTER TABLE lost_tree ENABLE ROW LEVEL SECURITY; CREATE POLICY p ON lost_tree USING (id > 0); GRANT ALL ON lost_tree, names TO held; ANALYZE lost_tree, names;
             SET max_parallel_workers_per_gather = 0",
        )
        .unwrap();
        let q = "SELECT n.g, count(*) FROM lost_tree n JOIN names m ON m.g = n.g WHERE m.region < 3 GROUP BY n.g";
        let count = format!("SELECT count(*)::text FROM ({q}) s");
        assert_eq!(run(s, &count), "59");
        s.query("SET ROLE held").unwrap();
        assert_eq!(run(s, "SELECT count(*)::text FROM lost_tree n JOIN names m ON m.g = n.g"), "20000", "no other tree");
        for q in [q, &count] {
            let got = run(s, q);
            assert!(got.starts_with(LOST), "{}", &got[..got.len().min(200)]);
        }
    });
}
