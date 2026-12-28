//! What a statement does with rows that others change while it waits for them, under load. Foreign keys' actions beside
//! other sessions' changes of the referencing rows, and statements with joins and sub-selects
//! (`a_row_changed_meanwhile_is_asked_again`).
//!
//! (An action locked a row, waited for the transaction that had changed it, and wrote back the copy it had read before
//! the wait: committed updates were lost, and rows that had moved to another parent went with the old one. A join, and a
//! condition on xmin, weren't asked again after a wait. Step by step: `ddl_scenarios/actions_wait.txt`, `asked_again.txt`.)
use pg_engine::engine::{Engine, EngineOptions};
use pg_engine::session::Session;
use pg_engine::types::Value;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

fn ints(s: &mut Session, sql: &str) -> Vec<i64> {
    let r = s.query(sql).unwrap_or_else(|e| panic!("{sql}: {e:?}"));
    let int = |v: &Value| match v {
        Value::Int8(i) => *i,
        Value::Int4(i) => *i as i64,
        Value::Null => i64::MIN,
        v => panic!("{sql}: {v:?}"),
    };
    r.last().unwrap().rows.iter().flat_map(|r| r.iter().map(int)).collect()
}

/// Parents are deleted, made again and given other keys while other sessions change their children: every amount
/// added and committed is there at the end, every reference has its row, and each index has the table's rows.
#[test]
fn actions_keep_what_others_commit() {
    // (The engine's sessions have big stacks.)
    std::thread::Builder::new().stack_size(64 << 20).spawn(load).unwrap().join().unwrap();
}

fn load() {
    const PARENTS: u64 = 6;
    const ROWS: u64 = 24;
    let dir = tempfile::tempdir().unwrap();
    let settings = vec![("deadlock_timeout".into(), "20ms".into())];
    let e = Engine::open(EngineOptions { data_dir: dir.path().to_path_buf(), sync: false, password: None, settings, ..Default::default() }).unwrap();
    let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(&format!(
        "CREATE TABLE p(id int PRIMARY KEY); INSERT INTO p SELECT generate_series(0, {PARENTS});
         CREATE TABLE kept(id int PRIMARY KEY, r int REFERENCES p ON DELETE SET NULL ON UPDATE CASCADE, amount bigint, u int UNIQUE);
         CREATE TABLE dflt(id int PRIMARY KEY, r int DEFAULT 0 REFERENCES p ON DELETE SET DEFAULT ON UPDATE CASCADE, amount bigint, u int UNIQUE);
         CREATE TABLE part(id int, r int DEFAULT 0 REFERENCES p ON DELETE SET DEFAULT ON UPDATE CASCADE, amount bigint, u int) PARTITION BY LIST (r);
         CREATE TABLE part0 PARTITION OF part FOR VALUES IN (0, 1); CREATE TABLE part2 PARTITION OF part FOR VALUES IN (2, 3); CREATE TABLE partd PARTITION OF part DEFAULT;
         CREATE TABLE gone(id int PRIMARY KEY, r int REFERENCES p ON DELETE CASCADE ON UPDATE CASCADE, amount bigint, u int UNIQUE);"
    ))
    .unwrap();
    for t in ["kept", "dflt", "part", "gone"] {
        s.query(&format!(
            "CREATE INDEX ON {t}(r); CREATE INDEX ON {t}(amount); INSERT INTO {t} SELECT i, 1 + i % {PARENTS}, 1000, i FROM generate_series(1, {ROWS}) i"
        ))
        .unwrap();
    }
    let added = [const { AtomicI64::new(0) }; 3];
    let changed = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for w in 0..8u64 {
            let (e, added, changed) = (&e, &added, &changed);
            std::thread::Builder::new()
                .stack_size(64 << 20)
                .spawn_scoped(scope, move || {
                    let mut s = e.connect(10 + w as i32, "postgres", "postgres", "t").unwrap();
                    let mut x = 0x9e37_79b9_7f4a_7c15u64 ^ (w + 1) * 7919;
                    let mut rnd = |n: u64| {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        x % n
                    };
                    for _ in 0..250 {
                        let (parent, row, by) = (1 + rnd(PARENTS), 1 + rnd(ROWS), 1 + rnd(50) as i64);
                        if w < 3 {
                            // (Errors here are the action's: a deadlock, a key taken. Undone whole.)
                            let _ = match rnd(4) {
                                0 => s.query(&format!("DELETE FROM p WHERE id = {parent}")),
                                1 => s.query(&format!("UPDATE p SET id = id + 100 WHERE id = {parent}")),
                                2 => s.query(&format!("UPDATE p SET id = id - 100 WHERE id = {}", parent + 100)),
                                _ => s.query(&format!("INSERT INTO p VALUES ({parent}) ON CONFLICT DO NOTHING")),
                            };
                            continue;
                        }
                        let t = rnd(4) as usize;
                        let name = ["kept", "dflt", "part", "gone"][t];
                        let mut run = |sql: &str| s.query(sql).map(|r| r.last().map_or(String::new(), |r| r.tag.clone()));
                        let done = (|| {
                            run("BEGIN")?;
                            let n = run(&format!("UPDATE {name} SET amount = amount + {by}, u = u + 1000 WHERE id = {row}"))?;
                            if rnd(3) == 0 {
                                run(&format!("UPDATE {name} SET r = {parent} WHERE id = {}", 1 + rnd(ROWS)))?;
                            }
                            run("COMMIT").map(|c| n == "UPDATE 1" && c == "COMMIT")
                        })();
                        match done {
                            Ok(true) => {
                                changed.fetch_add(1, Ordering::Relaxed);
                                if t < 3 {
                                    added[t].fetch_add(by, Ordering::Relaxed);
                                }
                            }
                            Ok(false) => {}
                            Err(err) => {
                                assert!(["40P01", "23503", "40001"].contains(&err.code), "{name}: {err:?}");
                                let _ = s.query("ROLLBACK");
                            }
                        }
                    }
                })
                .unwrap();
        }
    });
    assert!(changed.load(Ordering::Relaxed) > 100, "too few changes: {changed:?}");
    for (t, added) in ["kept", "dflt", "part"].into_iter().zip(&added) {
        let want = [ROWS as i64, ROWS as i64 * 1000 + added.load(Ordering::Relaxed)];
        assert_eq!(ints(&mut s, &format!("SELECT count(*), sum(amount)::bigint FROM {t}")), want, "{t}: its rows and what was added to them");
    }
    for t in ["kept", "dflt", "part", "gone"] {
        assert_eq!(ints(&mut s, &format!("SELECT count(*) FROM {t} WHERE r IS NOT NULL AND r NOT IN (SELECT id FROM p)")), [0], "{t}: rows without a parent");
        for col in ["r", "amount", "u"].into_iter().filter(|c| t != "part" || *c != "u") {
            let by = |s: &mut Session, how: &str| {
                s.query(&format!("SET enable_seqscan = {how}; SET enable_bitmapscan = off")).unwrap();
                ints(s, &format!("SELECT {col} FROM {t} WHERE {col} > -1 ORDER BY {col}"))
            };
            assert_eq!(by(&mut s, "off"), by(&mut s, "on"), "{t}: the index on {col} and the table");
        }
        s.query("RESET enable_seqscan; RESET enable_bitmapscan").unwrap();
    }
    drop(s);
    e.shutdown();
}

/// Rows move between groups, open and closed ones; others change and delete the rows of the open groups, through joins,
/// sub-selects, MERGE, a view, row security and FOR UPDATE. Nobody touches a row that is in a closed group by then: a
/// trigger, which sees the row as it is, says so. And the count each row keeps of its changes is theirs.
#[test]
fn a_row_changed_meanwhile_is_asked_again() {
    std::thread::Builder::new().stack_size(64 << 20).spawn(changed_rows).unwrap().join().unwrap();
}

fn changed_rows() {
    const ROWS: u64 = 12;
    let dir = tempfile::tempdir().unwrap();
    let settings = vec![("deadlock_timeout".into(), "20ms".into())];
    let e = Engine::open(EngineOptions { data_dir: dir.path().to_path_buf(), sync: false, password: None, settings, ..Default::default() }).unwrap();
    let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
    s.query(&format!(
        "CREATE TABLE grp(k int, open bool, m int); INSERT INTO grp VALUES (1, true, 1), (2, true, 2), (3, false, 3), (4, false, 4), (1, true, 5);
         CREATE TABLE t(id int, k int, n int NOT NULL DEFAULT 0, u int); CREATE UNIQUE INDEX ON t(id); CREATE INDEX ON t(k);
         CREATE TABLE part(id int, k int, n int NOT NULL DEFAULT 0, u int) PARTITION BY RANGE (id); CREATE TABLE part1 PARTITION OF part FOR VALUES FROM (0) TO (5); CREATE TABLE part2 PARTITION OF part DEFAULT;
         INSERT INTO t SELECT i, 1 + i % 4 FROM generate_series(1, {ROWS}) i; INSERT INTO part SELECT id, k FROM t;
         CREATE FUNCTION asks() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
             IF NOT EXISTS (SELECT FROM grp WHERE grp.k = OLD.k AND open) THEN RAISE 'a row of closed group % changed', OLD.k USING ERRCODE = 'U0002'; END IF;
             IF TG_OP = 'DELETE' THEN RETURN OLD; END IF; NEW.u := OLD.n; RETURN NEW; END $$;
         CREATE TRIGGER t1 BEFORE UPDATE OF n OR DELETE ON t FOR EACH ROW EXECUTE FUNCTION asks(); CREATE TRIGGER t1 BEFORE UPDATE OF n OR DELETE ON part FOR EACH ROW EXECUTE FUNCTION asks();
         CREATE VIEW opened AS SELECT * FROM t WHERE k IN (SELECT k FROM grp WHERE open);
         CREATE ROLE asked; GRANT ALL ON t, part, grp, opened TO asked; ALTER TABLE t ENABLE ROW LEVEL SECURITY; CREATE POLICY p ON t USING (k < 3) WITH CHECK (true)"
    ))
    .unwrap();
    let statements = [
        "UPDATE {t} SET n = n + 1 FROM grp WHERE grp.k = {t}.k AND open AND id = {i}",
        "UPDATE {t} SET n = n + 1 FROM (SELECT DISTINCT k FROM grp WHERE open) g WHERE g.k = {t}.k AND id BETWEEN {i} AND {i} + 1",
        "UPDATE {t} SET n = n + 1 WHERE k IN (SELECT k FROM grp WHERE open) AND id = {i}",
        "UPDATE {t} SET n = n + 1 WHERE EXISTS (SELECT FROM grp WHERE grp.k = {t}.k AND open) AND id = {i}",
        "UPDATE {t} SET n = n + 1 FROM (VALUES (1), (2)) g(k) LEFT JOIN grp ON grp.k = g.k WHERE g.k = {t}.k AND id = {i}",
        "UPDATE {t} SET n = n + 1 WHERE k < 3 AND id = {i}",
        "MERGE INTO {t} USING (SELECT DISTINCT k FROM grp WHERE open) g ON g.k = {t}.k AND id = {i} WHEN MATCHED THEN UPDATE SET n = n + 1",
        "WITH g AS MATERIALIZED (SELECT DISTINCT k FROM grp WHERE open), l AS (SELECT id FROM {t}, g WHERE g.k = {t}.k AND id = {i} FOR UPDATE OF {t}) UPDATE {t} SET n = n + 1 FROM l WHERE l.id = {t}.id",
        "UPDATE opened SET n = n + 1 WHERE id = {i}",
        "DELETE FROM {t} USING grp WHERE grp.k = {t}.k AND open AND id = {i}",
        "DELETE FROM {t} WHERE k IN (SELECT k FROM grp WHERE open) AND id = {i}",
    ];
    let wrote = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for w in 0..8u64 {
            let (e, wrote) = (&e, &wrote);
            std::thread::Builder::new()
                .stack_size(64 << 20)
                .spawn_scoped(scope, move || {
                    let mut s = e.connect(10 + w as i32, "postgres", "postgres", "t").unwrap();
                    if w % 4 == 3 {
                        s.query("SET ROLE asked").unwrap();
                    }
                    let mut x = 0x9e37_79b9_7f4a_7c15u64 ^ (w + 1) * 7919;
                    let mut rnd = |n: u64| {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        x % n
                    };
                    for _ in 0..250 {
                        let (i, t) = (1 + rnd(ROWS), ["t", "part"][rnd(2) as usize]);
                        let sql = match w {
                            0 => format!("BEGIN; UPDATE {t} SET k = 1 + (k + {}) % 4 WHERE id = {i}; COMMIT", rnd(4)),
                            1 => format!("BEGIN; UPDATE {t} SET k = {} WHERE id = {i}; UPDATE {t} SET k = {} WHERE id = {}; COMMIT", 1 + rnd(4), 1 + rnd(4), 1 + rnd(ROWS)),
                            2 => format!("INSERT INTO {t} SELECT {i}, {} WHERE NOT EXISTS (SELECT FROM {t} WHERE id = {i})", 1 + rnd(4)),
                            // (Under its role the policy is the condition, too.)
                            7 if rnd(2) == 0 => format!("UPDATE t SET n = n + 1 WHERE id = {i}"),
                            _ => statements[rnd(statements.len() as u64) as usize].replace("{t}", t).replace("{i}", &i.to_string()),
                        };
                        match s.query(&sql) {
                            Ok(_) => {
                                wrote.fetch_add(1, Ordering::Relaxed);
                            }
                            Err(err) => {
                                assert!(["40P01", "23505"].contains(&err.code), "{sql}: {err:?}");
                                let _ = s.query("ROLLBACK");
                            }
                        }
                    }
                })
                .unwrap();
        }
    });
    assert!(wrote.load(Ordering::Relaxed) > 1000, "too few statements: {wrote:?}");
    for t in ["t", "part"] {
        assert_eq!(ints(&mut s, &format!("SELECT count(*) FROM {t} WHERE u IS DISTINCT FROM nullif(n - 1, -1)")), [0], "{t}: a change on top of another's");
    }
    drop(s);
    e.shutdown();
}

/// A partition whose columns are in another order than its partitioned table's: ON DELETE SET NULL (b) and SET DEFAULT (b) are of its
/// column b, as a partition, detached, and attached again. **Not a golden: PostgreSQL 18.6 is wrong here**, it takes the column's
/// number for the partition's, so that another column is set and pg_get_constraintdef shows that one. Don't follow it.
#[test]
fn set_null_of_a_column_is_that_column_in_a_partition_too() {
    let dir = tempfile::tempdir().unwrap();
    let e = Engine::open(EngineOptions { data_dir: dir.path().to_path_buf(), sync: false, password: None, ..Default::default() }).unwrap();
    let mut s = e.connect(1, "postgres", "postgres", "t").unwrap();
    for (action, left) in [("NULL", i64::MIN), ("DEFAULT", 0)] {
        s.query(&format!(
            "DROP SCHEMA public CASCADE; CREATE SCHEMA public; CREATE TABLE pk (a int, b int, PRIMARY KEY (a, b)); INSERT INTO pk SELECT g, x FROM generate_series(1, 4) g, unnest(ARRAY[0, g]) x;
             CREATE TABLE fk (x int, a int, b int DEFAULT 0, CONSTRAINT k FOREIGN KEY (a, b) REFERENCES pk ON DELETE SET {action} (b)) PARTITION BY LIST (x);
             CREATE TABLE f (b int DEFAULT 0, gone int, a int, x int); ALTER TABLE f DROP gone"
        ))
        .unwrap();
        for (n, ddl) in ["ATTACH PARTITION f FOR VALUES IN (1)", "DETACH PARTITION f", "ATTACH PARTITION f DEFAULT", "DETACH PARTITION f"].iter().enumerate() {
            let n = n + 1;
            s.query(&format!("ALTER TABLE fk {ddl}; INSERT INTO f (x, a, b) VALUES (1, {n}, {n}); DELETE FROM pk WHERE a = {n} AND b = {n}")).unwrap();
            assert_eq!(ints(&mut s, &format!("SELECT a, b FROM f WHERE a = {n}")), [n as i64, left], "SET {action}, after {ddl}");
            let shown = format!("SELECT count(*) FROM pg_constraint WHERE conrelid = 'f'::regclass AND contype = 'f' AND pg_get_constraintdef(oid) LIKE '%SET {action} (b)'");
            assert_eq!(ints(&mut s, &shown), [1], "SET {action}, after {ddl}");
        }
    }
    drop(s);
    e.shutdown();
}
