//! Foreign keys' actions beside other sessions' changes of the referencing rows. (An action locked a row, waited for
//! the transaction that had changed it, and wrote back the copy it had read before the wait: committed updates were
//! lost, and rows that had moved to another parent went with the old one. What each action does step by step:
//! `ddl_scenarios/actions_wait.txt`.)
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
