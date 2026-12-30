//! `vet`: a statement with a plan that has lost a policy's condition, or asks another one first, gives no row and changes none.

use crate::engine::{Engine, EngineOptions};
use crate::session::Session;
use crate::sql::expr::Expr;
use crate::sql::plan::ScanPlan;
use crate::types::Value;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// The scan the check is given in place of `s`, as a fault of the planner would leave it: of a table `lost..` without its
/// conditions, of one `unlisted..` without the list of them too, of one `turned..` with them the other way round. `.._tree`: in a join's other tree alone; `.._later`: once
/// `LATER` is set; `.._const`: in a plan over constants alone (a custom one).
static LATER: AtomicBool = AtomicBool::new(false);

pub(super) fn fault(s: &ScanPlan, other_tree: bool) -> ScanPlan {
    let mut s = s.clone();
    if s.table.name.ends_with("_tree") && !other_tree || s.table.name.ends_with("_later") && !LATER.load(Relaxed) {
        return s;
    }
    let mut around = false;
    s.filter.iter().for_each(|f| f.walk(&mut |x| around |= matches!(x, Expr::Outer(..) | Expr::Param(..))));
    if s.table.name.ends_with("_const") && around {
        return s;
    }
    if s.table.name.starts_with("unlisted") {
        (s.filter, s.secured) = (None, None);
    }
    if s.table.name.starts_with("emptied") {
        (s.filter, s.secured) = (None, Some(Default::default()));
    }
    if s.table.name.starts_with("hollow") {
        (s.filter, s.secured) = (None, Some(std::sync::Arc::new(vec![Vec::new()])));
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

/// The scan `scanned` is given in place of `s`: of a table `opened..`, whose fault `vet` isn't shown, without its conditions.
pub(super) fn fault_as_opened(s: &ScanPlan) -> ScanPlan {
    let mut s = s.clone();
    if s.table.name.starts_with("opened") && (!s.table.name.ends_with("_later") || LATER.load(Relaxed)) {
        s.filter = None;
    }
    if s.table.name.starts_with("opened_unlisted") {
        s.secured = None;
    }
    s
}

/// As the binder says what came of asking for scan `s`'s policies: of a table `unbound..` it has lost them by then, `emptied..` with
/// their list there, and nobody says it of one `forgotten..` (a new place that makes scans; true: nothing is said).
pub(crate) fn fault_as_asked(s: &mut ScanPlan) -> bool {
    if s.table.name.starts_with("unbound") {
        (s.filter, s.secured) = (None, None);
    }
    if s.table.name.starts_with("unbound_empty") {
        s.secured = Some(Default::default());
    }
    s.table.name.starts_with("forgotten")
}

fn run(s: &mut Session, sql: &str) -> String {
    match s.query(sql) {
        Ok(r) => r.last().unwrap().rows.iter().map(|r| r.iter().map(|v| if let Value::Text(t) = v { t.to_string() } else { format!("{v:?}") }).collect::<Vec<_>>().join("|")).collect::<Vec<_>>().join(";"),
        Err(e) => e.message.clone(),
    }
}

/// Of a table under a policy (`lost`, `turned` and those with an `other tree`), as the role it holds.
fn with(f: impl FnOnce(&mut Session)) {
    with_engine(|_, s| f(s))
}

fn with_engine(f: impl FnOnce(&Engine, &mut Session)) {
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
        ("lost_const", "x < 3"),
        ("opened", "x < 3"),
        ("unlisted", "x < 3"),
        ("opened_unlisted", "x < 3"),
        ("opened_later", "x < 3"),
        ("always", "true"),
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
    f(&eng, &mut s);
}

const LOST: &str = "a row security condition of ";
const UNLISTED: &str = "doesn't know its row security";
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

/// What reads `t` where no statement of its own does: the plan is made as a function runs, for an expression, or for what a
/// written row is checked by.
fn elsewhere(s: &mut Session, t: &str) -> Vec<String> {
    s.query(&format!(
        "SET check_function_bodies = off;
         CREATE TABLE w_{t} (id int); ALTER TABLE w_{t} ENABLE ROW LEVEL SECURITY; CREATE POLICY p ON w_{t} USING (true) WITH CHECK (EXISTS (SELECT 1 FROM {t} s WHERE s.id = w_{t}.id));
         CREATE TABLE pw_{t} (id int) PARTITION BY RANGE (id); CREATE TABLE pw1_{t} PARTITION OF pw_{t} DEFAULT;
         ALTER TABLE pw_{t} ENABLE ROW LEVEL SECURITY; CREATE POLICY p ON pw_{t} USING (true) WITH CHECK (id IN (SELECT id FROM {t}));
         CREATE TABLE f_{t} AS SELECT * FROM fine; CREATE VIEW vc_{t} WITH (security_invoker) AS SELECT * FROM f_{t} WHERE x IN (SELECT id FROM {t}) WITH CHECK OPTION;
         CREATE FUNCTION rd_{t}(a int) RETURNS bigint LANGUAGE sql STABLE AS 'SELECT count(*) FROM {t} WHERE id > $1';
         CREATE FUNCTION srf_{t}(a int) RETURNS SETOF int LANGUAGE sql AS 'SELECT id FROM {t} WHERE id > $1';
         CREATE FUNCTION all_{t}() RETURNS SETOF int LANGUAGE sql AS 'SELECT id FROM {t}';
         CREATE FUNCTION del_{t}(a int) RETURNS SETOF int LANGUAGE sql AS 'DELETE FROM {t} WHERE id > $1 RETURNING id';
         CREATE FUNCTION upd_{t}(a int) RETURNS void LANGUAGE sql AS 'UPDATE {t} SET x = 1 WHERE id > $1';
         CREATE FUNCTION ret_{t}() RETURNS bigint LANGUAGE plpgsql AS 'BEGIN RETURN (SELECT count(*) FROM {t}); END';
         CREATE FUNCTION set_{t}() RETURNS bigint LANGUAGE plpgsql AS 'DECLARE n bigint; BEGIN n := (SELECT count(*) FROM {t}); RETURN n; END';
         CREATE FUNCTION if_{t}() RETURNS bigint LANGUAGE plpgsql AS 'BEGIN IF EXISTS (SELECT 1 FROM {t} WHERE id = 5) THEN RETURN 1; END IF; RETURN 0; END';
         CREATE FUNCTION wh_{t}() RETURNS bigint LANGUAGE plpgsql AS 'DECLARE n int := 0; BEGIN WHILE n < (SELECT max(id) FROM {t}) LOOP n := n + 1; END LOOP; RETURN n; END';
         CREATE FUNCTION say_{t}() RETURNS bigint LANGUAGE plpgsql AS 'BEGIN RAISE NOTICE ''%'', (SELECT max(id) FROM {t}); RETURN 0; END';
         GRANT ALL ON w_{t}, pw_{t}, pw1_{t}, f_{t}, vc_{t} TO held"
    ))
    .unwrap();
    [
        "INSERT INTO w_@ VALUES (5)",
        "INSERT INTO w_@ SELECT 5",
        "INSERT INTO pw_@ VALUES (5)",
        "INSERT INTO pw1_@ SELECT id FROM pw_@ UNION SELECT count(*) FROM @",
        "MERGE INTO w_@ USING (SELECT 5 AS i) s ON w_@.id = s.i WHEN NOT MATCHED THEN INSERT VALUES (s.i)",
        "INSERT INTO vc_@ VALUES (50, 5)",
        "UPDATE vc_@ SET x = 5",
        "SELECT rd_@(0)",
        "SELECT rd_@(id) FROM fine",
        "SELECT * FROM srf_@(0)",
        "SELECT count(*) FROM (SELECT srf_@(0)) q",
        "SELECT id, srf_@(id) FROM fine",
        "SELECT all_@()",
        "SELECT id, all_@() FROM fine",
        "SELECT * FROM all_@()",
        "SELECT count(*) FROM del_@(0)",
        "SELECT del_@(0)",
        "SELECT upd_@(0)",
        "SELECT ret_@()",
        "SELECT set_@()",
        "SELECT if_@()",
        "SELECT wh_@()",
        "SELECT say_@()",
    ]
    .iter()
    .map(|q| q.replace('@', t))
    .collect()
}

/// Each of `q` as `held`, in a transaction that goes on: what isn't the error of a plan that lost its policy, or left something.
fn let_through(s: &mut Session, t: &str, q: &[String]) -> Vec<String> {
    let state = format!("SELECT (SELECT array_agg(x ORDER BY id) FROM {t})::text || (SELECT count(*) FROM w_{t}) || (SELECT count(*) FROM pw_{t}) || (SELECT array_agg(x ORDER BY id) FROM f_{t})::text");
    let was = run(s, &state);
    let mut out = Vec::new();
    for q in q {
        s.query("BEGIN; SAVEPOINT a; SET LOCAL ROLE held").unwrap();
        let got = run(s, q);
        if got.starts_with(LOST) || got.ends_with(UNLISTED) {
            s.query("ROLLBACK TO a").unwrap();
        } else {
            out.push(format!("{q}: {got}"));
        }
        let _ = s.query("RESET ROLE");
        let now = run(s, &state);
        if now != was {
            out.push(format!("{q} left {now} for {was}"));
        }
        s.query("ROLLBACK").unwrap();
    }
    out
}

/// A scan that has lost its policies' conditions and the list of them is no scan of a table without policies.
#[test]
fn a_scan_without_its_list_is_not_read() {
    with(|s| {
        for t in ["unlisted", "opened_unlisted"] {
            let mut q = elsewhere(s, t);
            q.extend(["SELECT * FROM @", "SELECT count(*) FROM @ WHERE seen(id)", "SELECT count(*) FROM fine JOIN @ USING (id)", "UPDATE @ SET x = 0", "DELETE FROM @", "SELECT * FROM @ FOR UPDATE"].map(|q| q.replace('@', t)));
            let bad = let_through(s, t, &q);
            assert!(bad.is_empty(), "{bad:#?}");
        }
        // (Of a column that is never NULL: the planner takes the condition out, on a member as on its parent, with a view's beside it.)
        s.query(
            "RESET ROLE; CREATE TABLE sure (id int NOT NULL, x int) PARTITION BY RANGE (id); CREATE TABLE sure_1 PARTITION OF sure FOR VALUES FROM (0) TO (3); CREATE TABLE sure_2 PARTITION OF sure DEFAULT;
             INSERT INTO sure SELECT i, i FROM generate_series(1, 5) i; ALTER TABLE sure ENABLE ROW LEVEL SECURITY; CREATE POLICY p ON sure USING (id IS NOT NULL); CREATE POLICY q ON sure AS RESTRICTIVE USING (id IS NOT NULL);
             CREATE TABLE both_ways (id int NOT NULL, x int); INSERT INTO both_ways SELECT i, i FROM generate_series(1, 5) i; ALTER TABLE both_ways ENABLE ROW LEVEL SECURITY; CREATE POLICY p ON both_ways USING (id IS NOT NULL);
             CREATE POLICY q ON both_ways AS RESTRICTIVE USING (x < 3); CREATE VIEW over_sure WITH (security_barrier, security_invoker) AS SELECT * FROM sure WHERE x < 4; GRANT ALL ON sure, both_ways, over_sure TO held; SET ROLE held",
        )
        .unwrap();
        for (q, n) in [
            ("SELECT count(*)::text FROM sure WHERE seen(id)", "5"),
            ("SELECT count(*)::text FROM sure a JOIN sure b USING (id)", "5"),
            ("SELECT count(*)::text FROM both_ways WHERE seen(id)", "2"),
            ("SELECT count(*)::text FROM over_sure WHERE seen(id)", "3"),
            ("WITH d AS (UPDATE over_sure SET x = x RETURNING 1) SELECT count(*)::text FROM d", "3"),
            ("WITH d AS (UPDATE both_ways SET x = x RETURNING 1) SELECT count(*)::text FROM d", "2"),
            ("WITH d AS (UPDATE sure SET x = x RETURNING 1) SELECT count(*)::text FROM d", "5"),
            ("WITH d AS (DELETE FROM sure USING both_ways b WHERE b.id = sure.id RETURNING 1) SELECT count(*)::text FROM d", "2"),
        ] {
            assert_eq!(run(s, q), n, "{q}");
        }
        s.query("RESET ROLE").unwrap();
        // (The conditions of a security barrier view that a statement or a rule writes through are on its table's scan, asked for or not.)
        s.query(
            "RESET ROLE; CREATE TABLE note (x int); CREATE TABLE opened_unlisted_base AS SELECT * FROM fine; CREATE TABLE ruled AS SELECT * FROM fine; CREATE RULE d AS ON DELETE TO ruled DO INSTEAD INSERT INTO note VALUES (old.x);
             CREATE VIEW over_ruled WITH (security_barrier) AS SELECT * FROM ruled WHERE x < 3; CREATE VIEW over_base WITH (security_barrier) AS SELECT * FROM opened_unlisted_base WHERE x < 3;
             CREATE TABLE unlisted_ruled AS SELECT * FROM fine; CREATE RULE d AS ON DELETE TO unlisted_ruled DO INSTEAD INSERT INTO note VALUES (old.x); CREATE VIEW over_unlisted WITH (security_barrier) AS SELECT * FROM unlisted_ruled WHERE x < 3",
        )
        .unwrap();
        s.query("DELETE FROM over_ruled WHERE seen(id)").unwrap();
        assert_eq!(run(s, "SELECT count(*)::text FROM note"), "2");
        for q in ["DELETE FROM over_unlisted WHERE seen(id)", "DELETE FROM over_base WHERE seen(id)", "UPDATE over_base SET x = 1 FROM fine WHERE fine.id = over_base.id AND seen(over_base.id)"] {
            let got = run(s, q);
            assert!(got.ends_with(UNLISTED), "{q}: {got}");
        }
        // (A policy that is always true asks nothing; nor does any of who isn't held by them.)
        assert_eq!(run(s, "SELECT count(*)::text FROM unlisted WHERE seen(id)"), "5");
        s.query("SET ROLE held").unwrap();
        for q in ["SELECT count(*)::text FROM always WHERE seen(id)", "WITH d AS (DELETE FROM always WHERE seen(id) RETURNING id) SELECT count(*)::text FROM d"] {
            assert_eq!(run(s, q), "5", "{q}");
        }
    });
}

/// However a scan lost its policies, and whether they are its table's own or those of the one it is a partition or child of (whose
/// members say nothing of them): it is not read and nothing is written by it. RUN THIS WITHOUT DEBUG ASSERTIONS TOO.
#[test]
fn a_scan_without_policies_runs_in_no_build() {
    with(|s| {
        for t in ["ok", "lost", "unlisted", "emptied", "hollow", "opened_unlisted", "unbound", "unbound_empty", "forgotten"] {
            for (shape, make) in [
                ("own", "CREATE TABLE @ (id int, x int)"),
                ("part", "CREATE TABLE @ (id int, x int) PARTITION BY RANGE (id); CREATE TABLE @_1 PARTITION OF @ FOR VALUES FROM (0) TO (3); CREATE TABLE @_2 (x int, gone int, id int); ALTER TABLE @_2 DROP gone; ALTER TABLE @ ATTACH PARTITION @_2 DEFAULT"),
                ("child", "CREATE TABLE @ (id int, x int); CREATE TABLE @_1 () INHERITS (@)"),
            ] {
                let name = format!("{t}_{shape}");
                let fill = if shape == "child" { "INSERT INTO @ SELECT i, i FROM generate_series(1, 2) i; INSERT INTO @_1 SELECT i, i FROM generate_series(3, 10) i" } else { "INSERT INTO @ SELECT i, i FROM generate_series(1, 10) i" };
                s.query(&format!("{make}; {fill}; ALTER TABLE @ ENABLE ROW LEVEL SECURITY; CREATE POLICY p ON @ USING (x <= 3); GRANT ALL ON @ TO held; ANALYZE @").replace('@', &name)).unwrap();
                let state = format!("SELECT (SELECT array_agg(x ORDER BY id) FROM {name})::text || (SELECT array_agg(x ORDER BY id) FROM fine)::text");
                let was = run(s, &state);
                let mut bad = Vec::new();
                for (q, right) in [
                    ("SELECT count(*)::text FROM @", "3"),
                    ("SELECT count(*)::text FROM @ WHERE id > 1", "2"),
                    ("SELECT count(*)::text FROM fine JOIN @ USING (id)", "3"),
                    ("SELECT count(*)::text FROM fine WHERE EXISTS (SELECT 1 FROM @ t WHERE t.id = fine.id)", "3"),
                    ("WITH d AS (UPDATE @ SET x = 1 RETURNING 1) SELECT count(*)::text FROM d", "3"),
                    ("WITH d AS (DELETE FROM @ RETURNING 1) SELECT count(*)::text FROM d", "3"),
                    ("WITH d AS (UPDATE fine SET x = 0 FROM @ t WHERE t.id = fine.id RETURNING 1) SELECT count(*)::text FROM d", "3"),
                    ("WITH d AS (DELETE FROM fine USING @ t WHERE t.id = fine.id RETURNING 1) SELECT count(*)::text FROM d", "3"),
                    ("WITH d AS (DELETE FROM fine USING fine f JOIN @ t USING (id) WHERE t.id = fine.id RETURNING 1) SELECT count(*)::text FROM d", "3"),
                    ("WITH d AS (DELETE FROM @ USING fine WHERE fine.id = @.id RETURNING 1) SELECT count(*)::text FROM d", "3"),
                    ("WITH d AS (MERGE INTO @ t USING fine f ON f.id = t.id WHEN MATCHED THEN DELETE RETURNING 1) SELECT count(*)::text FROM d", "3"),
                    ("WITH d AS (MERGE INTO fine f USING @ t ON f.id = t.id WHEN MATCHED THEN DELETE RETURNING 1) SELECT count(*)::text FROM d", "3"),
                ] {
                    let q = q.replace('@', &name);
                    s.query("BEGIN; SAVEPOINT a; SET LOCAL ROLE held").unwrap();
                    let got = run(s, &q);
                    let refused = got.starts_with(LOST) || got.ends_with(UNLISTED);
                    if refused {
                        s.query("ROLLBACK TO a").unwrap();
                    }
                    s.query("RESET ROLE").unwrap();
                    if if t == "ok" { got != right } else { !refused || run(s, &state) != was } {
                        bad.push(format!("{q}: {got}"));
                    }
                    s.query("ROLLBACK").unwrap();
                }
                assert!(bad.is_empty(), "{bad:#?}");
            }
        }
    });
}

/// A plan of a statement only analyzed, whose policies nobody asked for, is made and doesn't run.
#[test]
fn a_plan_only_analyzed_does_not_run() {
    with(|s| {
        s.query("SET ROLE held").unwrap();
        s.with_ctx(&[], |ctx| {
            let n = crate::sql::parse::parse("SELECT * FROM opened_later")?.remove(0).stmt.expect("a statement");
            let mut b = crate::sql::binder::Binder::new(ctx, Vec::new());
            b.unplanned = true;
            let plan = b.bind_statement(&n)?.plan;
            assert!(crate::exec::collect(&plan, ctx, None).is_err_and(|e| e.message.ends_with(UNLISTED)));
            Ok(())
        })
        .unwrap();
    });
}

#[test]
fn a_plan_made_elsewhere_is_looked_at_too() {
    with(|s| {
        let q = elsewhere(s, "lost");
        let bad = let_through(s, "lost", &q);
        assert!(bad.is_empty(), "{bad:#?}");
        // (The plan with the arguments' values in, a function's own choice as it runs, is the only one at fault.)
        let q: Vec<String> = elsewhere(s, "lost_const").into_iter().filter(|q| ["rd_", "srf_", "del_", "upd_"].iter().any(|f| q.contains(f)) && !q.contains("fine")).collect();
        let bad = let_through(s, "lost_const", &q);
        assert!(bad.is_empty(), "{bad:#?}");
    });
}

/// What no `vet` is shown: a run doesn't read the table all the same, whatever reads it.
#[test]
fn a_faulty_scan_is_not_read() {
    with(|s| {
        s.query("CREATE INDEX ON opened (x); CREATE TABLE much AS SELECT i % 5 AS id, i AS n FROM generate_series(1, 3000) i; ANALYZE much, opened; GRANT ALL ON much TO held").unwrap();
        let mut q = elsewhere(s, "opened");
        q.extend(
            [
                "SELECT * FROM opened",
                "SELECT x FROM opened WHERE id = 5",
                "SELECT count(*) FROM opened",
                "SELECT max(x), min(id) FROM opened",
                "SELECT x, count(*) FROM opened GROUP BY x",
                "SELECT DISTINCT x FROM opened ORDER BY x LIMIT 1",
                "SELECT count(*) FROM much JOIN opened o ON o.id = much.id",
                "SELECT sum(o.x) FROM much LEFT JOIN opened o ON o.x = much.id",
                "SELECT count(*) FROM much WHERE EXISTS (SELECT 1 FROM opened o WHERE o.id = much.id)",
                "SELECT count(*) FROM much WHERE id NOT IN (SELECT id FROM opened)",
                "SELECT (SELECT x FROM opened o WHERE o.id = much.id) FROM much",
                "SET LOCAL enable_hashjoin = off; SET LOCAL enable_mergejoin = off; SELECT count(*) FROM much JOIN opened o ON o.id = much.id",
                "SET LOCAL enable_hashjoin = off; SET LOCAL enable_nestloop = off; SELECT count(*) FROM much JOIN opened o ON o.id = much.id",
                "SET LOCAL enable_seqscan = off; SELECT count(*) FROM opened WHERE x > 0",
                "SET LOCAL enable_seqscan = off; SET LOCAL enable_indexscan = off; SELECT count(*) FROM opened WHERE x > 0",
                "SELECT count(*) OVER () FROM opened",
                "UPDATE opened SET x = 0",
                "DELETE FROM opened",
                "SELECT * FROM opened FOR UPDATE",
                "DECLARE c SCROLL CURSOR FOR SELECT * FROM opened; FETCH LAST FROM c",
                // (A condition that can't be asked twice is asked above the scan: `session::cursor`.)
                "DECLARE c SCROLL CURSOR FOR SELECT * FROM opened WHERE seen(id); FETCH LAST FROM c",
            ]
            .map(String::from),
        );
        let bad = let_through(s, "opened", &q);
        assert!(bad.is_empty(), "{bad:#?}");
    });
}

/// A join that reads its inner side by an index itself, no scan opened (`exec::lookup`).
#[test]
fn a_faulty_scan_is_not_looked_up_in() {
    with(|s| {
        for t in ["opened_big", "sound_big"] {
            s.query(&format!("CREATE TABLE {t} AS SELECT i AS id, i % 9 AS x FROM generate_series(1, 20000) i; CREATE UNIQUE INDEX ON {t} (id); ALTER TABLE {t} ENABLE ROW LEVEL SECURITY; CREATE POLICY p ON {t} USING (x < 3); GRANT ALL ON {t} TO held")).unwrap();
            s.query(&format!("VACUUM ANALYZE {t}")).unwrap();
        }
        s.query("SET ROLE held; SET enable_hashjoin = off; SET enable_mergejoin = off; SET enable_memoize = off; SET enable_material = off; SET enable_bitmapscan = off; SET max_parallel_workers_per_gather = 0").unwrap();
        let q = |t: &str| format!("SELECT count(b.x)::text FROM generate_series(1, 3000) g JOIN {t} b ON b.id = g");
        let looked_up = crate::exec::lookup::serial_started();
        assert_eq!(run(s, &q("sound_big")), "1001");
        assert!(crate::exec::lookup::serial_started() > looked_up, "the join opened its inner scan: {}", run(s, &format!("EXPLAIN {}", q("sound_big"))));
        let got = run(s, &q("opened_big"));
        assert!(got.starts_with(LOST), "{got}");
    });
}

/// What a partition's rows are checked by is bound again where another session changed it while the statement waited.
#[test]
fn rules_bound_late_are_looked_at() {
    with_engine(|eng, s| {
        s.query(
            "CREATE TABLE lost_late (id int, x int); INSERT INTO lost_late VALUES (1, 1), (5, 5); ALTER TABLE lost_late ENABLE ROW LEVEL SECURITY; CREATE POLICY p ON lost_late USING (x < 3); GRANT ALL ON lost_late TO held;
             CREATE FUNCTION known() RETURNS bool LANGUAGE sql STABLE AS 'SELECT count(*) > 0 FROM lost_late WHERE id = 5';
             CREATE TABLE parts (id int) PARTITION BY RANGE (id); CREATE TABLE part PARTITION OF parts DEFAULT; GRANT ALL ON parts, part TO held",
        )
        .unwrap();
        s.query("BEGIN; ALTER TABLE part ADD CHECK (known() OR id < 0) NOT VALID").unwrap();
        std::thread::scope(|scope| {
            let other = scope.spawn(|| {
                let mut o = eng.connect(2, "postgres", "postgres", "vet-test-2").unwrap();
                o.query("SET ROLE held").unwrap();
                run(&mut o, "INSERT INTO parts VALUES (5)")
            });
            for _ in 0..200 {
                if run(s, "SELECT count(*)::text FROM pg_locks WHERE NOT granted") != "0" {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            s.query("COMMIT").unwrap();
            let got = other.join().unwrap();
            assert!(got.starts_with(LOST), "{got}");
        });
        assert_eq!(run(s, "SELECT count(*)::text FROM parts"), "0");
    });
}

/// A plan known to be wrong that nobody judged: what is opened next fails.
#[test]
fn an_unjudged_plan_does_not_run() {
    with(|s| {
        s.with_ctx(&[], |ctx| {
            let n = crate::sql::parse::parse("SELECT * FROM fine")?.remove(0).stmt.expect("a statement");
            let plan = crate::sql::binder::Binder::new(ctx, Vec::new()).bind_statement(&n)?.plan;
            assert_eq!(crate::exec::collect(&plan, ctx, None)?.len(), 5);
            ctx.bad_plan(|| crate::error::internal("a test's wrong plan"));
            assert!(crate::exec::collect(&plan, ctx, None).is_err_and(|e| e.message == "a test's wrong plan"));
            Ok(())
        })
        .unwrap();
    });
}

/// `check_security_order` and what goes with it, of plans changed by hand.
#[test]
fn a_changed_plan_is_told() {
    use crate::sql::binder::Binder;
    use crate::sql::binder::optimize::check_security_order;
    use crate::sql::plan::{Access, FdwAlt, IndexQual, Plan};
    use std::sync::Arc;
    with(|s| {
        s.query("CREATE TABLE big AS SELECT i AS id, i % 9 AS x FROM generate_series(1, 5000) i; CREATE INDEX ON big (id); ALTER TABLE big ENABLE ROW LEVEL SECURITY; CREATE POLICY p ON big USING (x < 3); GRANT ALL ON big TO held; ANALYZE big; SET ROLE held; SET max_parallel_workers_per_gather = 0").unwrap();
        s.with_ctx(&[], |ctx| {
            let plan = |q: &str| {
                let n = crate::sql::parse::parse(q)?.remove(0).stmt.expect("a statement");
                Ok::<_, crate::error::Error>((*Binder::new(ctx, Vec::new()).bind_statement(&n)?.plan).clone())
            };
            fn scan(p: &mut Plan) -> &mut ScanPlan {
                match p {
                    Plan::Scan(s) => s,
                    p => scan(Arc::make_mut(crate::sql::explain::plan_inputs_mut(p).remove(0))),
                }
            }
            let cat = ctx.catalog();
            let told = |s: &ScanPlan| check_security_order(&cat, s).is_err();
            let leaky = scan(&mut plan("SELECT * FROM fine WHERE seen(id)")?).filter.clone().expect("a condition");
            // The rows an index finds are asked what it finds them by before the policy.
            let mut p = plan("SELECT * FROM big WHERE id = 7")?;
            let by = scan(&mut p);
            assert!(!told(by));
            let Access::Index { quals, .. } = &mut by.access else { panic!("no index scan: {:?}", by.access) };
            quals.push(IndexQual { orig: leaky.clone(), ..quals[0].clone() });
            assert!(told(by), "an index condition");
            // A copy of a scan that was found right is changed: it is asked anew.
            let sound = plan("SELECT * FROM big WHERE id = 7")?;
            super::vet(&sound, ctx)?;
            let Plan::Scan(by) = &(match sound { Plan::Project { input, .. } => (*input).clone(), p => p }) else { panic!("a scan") };
            super::scanned(by, ctx)?;
            let mut copy = by.clone();
            copy.filter = None;
            assert!(super::scanned(&copy, ctx).is_err(), "a copy");
            // Under row security by a policy that isn't on the scan, nothing that can leak is.
            let mut bare = scan(&mut plan("SELECT * FROM fine WHERE id < 3")?).clone();
            bare.secured = Some(Arc::new(Vec::new()));
            assert!(!told(&bare));
            bare.filter = Some(leaky.clone());
            assert!(told(&bare), "no level");
            // A policy's condition is no hash key.
            let Plan::Project { exprs, .. } = plan("SELECT (EXISTS (SELECT 1 FROM fine f WHERE f.id = a.id)) FROM allowed a")? else { panic!("a projection") };
            let Expr::Subquery(sub) = &exprs[0] else { panic!("a sub-select: {exprs:?}") };
            let mut inner = (*sub.plan).clone();
            assert!(crate::sql::explain::exists_hashed_from(&inner, true).is_some());
            let on = scan(&mut inner);
            on.secured = Some(Arc::new(vec![vec![on.filter.clone().expect("the key")]]));
            assert!(crate::sql::explain::exists_hashed_from(&inner, true).is_none(), "a hash key");
            // Each of a join's other trees; a sub-select only an index is asked by.
            let lost = Arc::new(plan("SELECT * FROM barred")?);
            let mut faulty = (*lost).clone();
            let on = scan(&mut faulty);
            on.secured = Some(Arc::new(vec![vec![leaky.clone()]]));
            let faulty = Arc::new(faulty);
            let mut top = Arc::new(plan("SELECT count(*) FROM fine JOIN allowed USING (id)")?);
            while !matches!(*top, Plan::Join { .. }) {
                top = crate::sql::explain::plan_inputs(&top)[0].clone();
            }
            assert!(super::vet(&top, ctx).is_ok());
            for k in 0..4 {
                let mut j = (*top).clone();
                let Plan::Join { meta, .. } = &mut j else { unreachable!() };
                *[&mut meta.fdw_alt, &mut meta.par_alt, &mut meta.ord_alt, &mut meta.ord_alt_start][k] = FdwAlt(Some(faulty.clone()));
                assert!(super::vet(&j, ctx).is_err(), "tree {k}");
            }
            let mut p = plan("SELECT * FROM big WHERE id = 7")?;
            let by = scan(&mut p);
            let mut asks = sub.clone();
            asks.plan = faulty.clone();
            let Access::Index { quals, .. } = &mut by.access else { unreachable!() };
            quals[0].expr = Expr::Subquery(asks);
            assert!(super::vet(&p, ctx).is_err(), "a sub-select in an index's condition");
            Ok(())
        })
        .unwrap();
    });
}

/// A driver's prepared statement: its plan for other values is the one before with its scan chosen again (`Analyzed::rechosen`).
#[test]
fn a_scan_chosen_again_is_looked_at() {
    // (The fault is shown to `vet`; to `scanned` alone, as the nodes kept from the run before take the new scan in.)
    for t in ["lost_later", "opened_later"] {
        LATER.store(false, Relaxed);
        with(|s| {
            s.query("SET ROLE held; SET plan_cache_mode = force_custom_plan; SET enable_seqscan = off; SET enable_bitmapscan = off").unwrap();
            s.parse_message("w", &format!("SELECT x FROM {t} WHERE id > $1 AND id < 9"), &[]).unwrap();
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
                assert!(matches!(&got, Err(e) if e.starts_with(LOST)), "{t} {i}: {got:?}");
            }
        });
    }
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
