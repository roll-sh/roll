//! Review rv-engine: views whose columns name each other, taken into their reader or read as tables of their own: the
//! same rows, the same changes, and never a column that is quietly something else.
//!
//! `cargo test --profile fleet -p mysql-engine --test rv_views -- --test-threads=1 --nocapture`

mod support;

use std::time::{Duration, Instant};
use support::{Client, Server};

fn failed(said: &str) -> bool {
    said.lines().any(|l| l.split_once(' ').is_some_and(|(w, _)| w.len() == 4 && w.parse::<u32>().is_ok()))
}

async fn all(c: &mut Client, sql: &str) {
    for s in sql.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        let said = c.run(s).await;
        assert!(!failed(&said), "{}: {said}", s.chars().take(300).collect::<String>());
    }
}

/// `v0` to `v<n>`: `a` is `each` of the one before, `k` and `o` stay what they are. And `w0` to `w<n>`, tables with the
/// same rows.
async fn made(c: &mut Client, n: usize, each: &str) {
    all(c, "DROP TABLE IF EXISTS t; CREATE TABLE t (id INT PRIMARY KEY, n BIGINT, k INT, o INT, KEY k (k), KEY n (n)); SET cte_max_recursion_depth = 5000; INSERT INTO t WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 60) SELECT n, n % 7 - 3, n % 20, n % 3 FROM q; UPDATE t SET n = NULL WHERE id % 25 = 0").await;
    all(c, "DROP VIEW IF EXISTS v0; DROP TABLE IF EXISTS w0; CREATE VIEW v0 AS SELECT id, n AS a, k, o FROM t; CREATE TABLE w0 AS SELECT id, n AS a, k, o FROM t").await;
    for i in 1..=n {
        let o = i - 1;
        all(c, &format!("DROP VIEW IF EXISTS v{i}; DROP TABLE IF EXISTS w{i}; CREATE VIEW v{i} AS SELECT id, {each} AS a, k, o FROM v{o} b; CREATE TABLE w{i} (id INT PRIMARY KEY, a BIGINT, k INT, o INT); INSERT INTO w{i} SELECT id, {each}, k, o FROM w{o} b")).await;
    }
}

/// Every way to read a view, beside a table with its rows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v1_views_answer_as_tables() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    let mut wrong = Vec::new();
    let mut asked = 0;
    for (each, depths) in [("(a + a) % 1000", &[2, 6, 9, 10, 11, 12, 14, 20][..]), ("IF(a > 5, a - 7, a + 3)", &[3, 6, 7, 8, 12]), ("a + 1", &[5, 40, 60]), ("CASE WHEN a IS NULL THEN 0 ELSE a * 2 % 97 END", &[5, 8, 12]), ("(SELECT MAX(y.n) FROM t y WHERE y.id = b.id) % 50 + b.a", &[1, 2, 3])] {
        let most = *depths.last().unwrap();
        made(&mut c, most, each).await;
        for &n in depths {
            for q in [
                "SELECT * FROM @ ORDER BY id", "SELECT a FROM @ WHERE a > 3 ORDER BY id", "SELECT id FROM @ WHERE k = 7 ORDER BY id", "SELECT id, a FROM @ WHERE k = 7 AND a <> 5 ORDER BY id", "SELECT a, COUNT(*) FROM @ GROUP BY a HAVING a > 1 ORDER BY a", "SELECT SUM(a), MAX(a), COUNT(DISTINCT a) FROM @", "SELECT DISTINCT a FROM @ ORDER BY a DESC LIMIT 5",
                "SELECT x.id, y.a FROM @ x JOIN @ y USING (id) ORDER BY x.id", "SELECT * FROM @ x JOIN @ y USING (id, a) ORDER BY x.id", "SELECT * FROM @ x NATURAL JOIN @ y ORDER BY x.id LIMIT 20", "SELECT x.id, y.a FROM t x LEFT JOIN @ y ON x.id = y.id AND y.a > 4 ORDER BY x.id", "SELECT x.id FROM t x LEFT JOIN @ y ON x.id = y.a ORDER BY x.id, y.id", "SELECT y.id, y.a FROM @ x RIGHT JOIN @ y ON x.id = y.id + 30 WHERE x.a IS NULL ORDER BY y.id",
                "SELECT id, (SELECT MAX(z.a) FROM @ z WHERE z.id <= t.id) AS m FROM t WHERE id < 20 ORDER BY id", "SELECT id FROM t WHERE EXISTS (SELECT 1 FROM @ z WHERE z.a = t.k) ORDER BY id", "SELECT id FROM t WHERE k IN (SELECT a FROM @) ORDER BY id", "SELECT id FROM @ z WHERE a = (SELECT MIN(a) FROM @ y WHERE y.o = z.o) ORDER BY id",
                "SELECT id, SUM(a) OVER (PARTITION BY o ORDER BY id) AS r FROM @ ORDER BY id", "SELECT a FROM @ WHERE id < 5 UNION SELECT a FROM @ WHERE id > 55 ORDER BY a", "WITH q AS (SELECT a, o FROM @ WHERE a > 0) SELECT q.o, COUNT(*) FROM q JOIN q r ON q.a = r.a GROUP BY q.o ORDER BY q.o", "SELECT * FROM (SELECT a + 1 AS b, id FROM @) d WHERE b > 5 ORDER BY id", "SELECT o, GROUP_CONCAT(a ORDER BY id) FROM @ GROUP BY o WITH ROLLUP",
                "SELECT COUNT(*) FROM @ x, @ y WHERE x.a = y.a", "SELECT id FROM @ HAVING id > 50 ORDER BY id", "SELECT a AS z FROM @ HAVING z > 10 ORDER BY z, id", "SELECT id, a FROM @ ORDER BY a, id LIMIT 10, 10", "SELECT id FROM @ WHERE id = 57", "SELECT id, a FROM @ WHERE id IN (3, 50, 57) FOR UPDATE",
            ] {
                let began = Instant::now();
                let v = c.run(&q.replace('@', &format!("v{n}"))).await;
                if began.elapsed() > Duration::from_secs(1) { println!("{:.1?} for {each}, {n}: {q}", began.elapsed()); }
                let w = c.run(&q.replace('@', &format!("w{n}"))).await;
                asked += 1;
                if v != w {
                    wrong.push(format!("{each}, {n}: {}: {:?}, not {:?}", q.replace('@', &format!("v{n}")), v.chars().take(120).collect::<String>(), w.chars().take(120).collect::<String>()));
                }
            }
        }
    }
    println!("{asked} asked, {} wrong", wrong.len());
    assert!(wrong.is_empty(), "{}", wrong.iter().take(25).cloned().collect::<Vec<_>>().join("\n"));
}

/// Rows are changed through a view as through a table with its columns, or refused; never by a column that is NULL
/// because it was too large.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v2_changes_through_views() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    let mut wrong = Vec::new();
    let (mut same, mut refused) = (0, 0);
    for n in [2, 9, 12, 14, 15, 16, 18, 24] {
        for q in [
            "UPDATE @ SET k = 99 WHERE id < 10", "UPDATE @ SET k = a WHERE id < 10", "UPDATE @ SET k = 1 WHERE a IS NULL", "UPDATE @ SET k = 1 WHERE a > 10", "UPDATE @ SET k = 1 WHERE NOT a <=> NULL", "UPDATE @ SET k = COALESCE(a, -1)", "UPDATE @ SET k = 5 ORDER BY a, id LIMIT 7", "UPDATE @ x JOIN t y ON x.id = y.id SET x.k = y.o + 50 WHERE x.a > 0", "UPDATE @ x JOIN @ y USING (id) SET x.k = y.a", "UPDATE @ x NATURAL JOIN (SELECT 5 AS id) y SET x.k = 3",
            "UPDATE @ SET k = (SELECT 7) WHERE id = 3", "UPDATE @ SET k = IF(a IS NULL, 1, 2)", "DELETE FROM @ WHERE a IS NULL", "DELETE FROM @ WHERE a > 3", "DELETE FROM @ WHERE id > 40", "DELETE FROM @ ORDER BY a DESC, id LIMIT 3", "DELETE x FROM @ x JOIN t y ON x.id = y.id WHERE x.a = y.o", "INSERT INTO @ (id, k) VALUES (1000, 5)", "INSERT INTO @ (id, k) VALUES (1, 5) ON DUPLICATE KEY UPDATE k = a", "INSERT INTO @ (id, k) VALUES (1, 5) ON DUPLICATE KEY UPDATE k = IFNULL(a, -7)", "REPLACE INTO @ (id, k) VALUES (2, 8)", "INSERT INTO @ (id, a) VALUES (1001, 1)", "UPDATE @ SET a = 1 WHERE id = 1",
            "UPDATE c@ SET k = 60 WHERE id < 10", "UPDATE c@ SET k = -5 WHERE id < 10", "INSERT INTO c@ (id, k) VALUES (1002, -1)", "DELETE FROM c@ WHERE k = 7", "UPDATE d@ SET k = 60 WHERE id < 10", "UPDATE d@ SET k = 1 WHERE id < 100",
        ] {
            // Undone after each: the tables stay.
            if q == "UPDATE @ SET k = 99 WHERE id < 10" {
                made(&mut c, n, "(a + a) % 1000").await;
                for (l, on) in [("c", "k >= 0"), ("d", "a IS NOT NULL")] {
                    let said = c.run(&format!("DROP VIEW IF EXISTS {l}v{n}; CREATE VIEW {l}v{n} AS SELECT id, a, k, o FROM v{n} WHERE {on} WITH CASCADED CHECK OPTION")).await;
                    if failed(&said) { println!("{l}v{n}: {said}"); }
                }
            }
            all(&mut c, "BEGIN").await;
            let v = c.run(&q.replace("c@", &format!("cv{n}")).replace("d@", &format!("dv{n}")).replace('@', &format!("v{n}"))).await;
            let rows = c.run("SELECT id, k FROM t ORDER BY id").await;
            c.run("ROLLBACK").await;
            if failed(&v) {
                refused += 1;
                println!("{n}: {q}: {}", v.chars().take(110).collect::<String>());
                continue;
            }
            // What it should have done: the same with the values computed, by the table beside it.
            all(&mut c, "BEGIN").await;
            let on = |l: &str, cond: &str| format!("(SELECT id, a, k, o FROM w{n} WHERE {cond}) {l}");
            let what = if q.contains("c@") || q.contains("d@") || q.starts_with("INSERT") || q.starts_with("REPLACE") { None } else { Some(on("", "1")) };
            if what.is_some() {
                let w = c.run(&q.replace('@', &format!("w{n}"))).await;
                let theirs = c.run(&format!("SELECT id, k FROM w{n} ORDER BY id")).await;
                if w != v || theirs != rows {
                    wrong.push(format!("{n}: {q}: {v}, beside a table {w}; the rows {}", if theirs == rows { "are the same" } else { "DIFFER" }));
                } else {
                    same += 1;
                }
            } else {
                println!("{n}: {q}: {v}: {}", c.run("SELECT 1").await);
                let ok = match q {
                    q if q.contains("k = a") => rows.lines().next() == Some(&format!("1|{}", c.run(&format!("SELECT a FROM w{n} WHERE id = 1")).await)[..]),
                    q if q.contains("IFNULL") => rows.lines().next() == Some(&format!("1|{}", c.run(&format!("SELECT IFNULL(a, -7) FROM w{n} WHERE id = 1")).await)[..]),
                    q if q.contains("k = -5") || q.contains("(1002, -1)") => false,
                    _ => true,
                };
                if ok { same += 1 } else { wrong.push(format!("{n}: {q}: {v}, {:?}", rows.lines().next())) }
            }
            c.run("ROLLBACK").await;
        }
    }
    println!("{same} the same, {refused} refused");
    assert!(wrong.is_empty(), "{}", wrong.iter().take(25).cloned().collect::<Vec<_>>().join("\n"));
}

/// A condition on a view still finds its index, also when the view has a large column by its own text, or one that keeps
/// it a table.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v3_views_still_use_indexes() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "SET cte_max_recursion_depth = 200000; CREATE TABLE t (id INT PRIMARY KEY, n INT, k INT, KEY k (k)); INSERT INTO t WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 30000) SELECT n, n % 100, n % 3000 FROM q; ANALYZE TABLE t").await;
    let case = |n: usize| format!("CASE {} ELSE 0 END", (0..n).map(|i| format!("WHEN n = {i} THEN {}", i * 2)).collect::<Vec<_>>().join(" "));
    let mut wrong = Vec::new();
    for (name, view) in [("small", "SELECT id, k, n AS a FROM t".to_string()), ("a CASE of 100", format!("SELECT id, k, {} AS a FROM t", case(100))), ("a CASE of 1,500", format!("SELECT id, k, {} AS a FROM t", case(1_500))), ("a CASE of 1,500, read twice", format!("SELECT id, k, {} AS a, {} AS b FROM t", case(1_500), case(1_500))), ("a sum of 200", format!("SELECT id, k, {} AS a FROM t", vec!["n"; 200].join(" + "))),
        ("on another", "SELECT id, k, a + a + a AS a FROM big".to_string()), ("on another, five times", format!("SELECT id, k, {} AS a FROM big", vec!["a"; 5].join(" + "))), ("a large WHERE", format!("SELECT id, k, n AS a FROM t WHERE {} >= 0", case(1_500)))] {
        if name == "on another" { all(&mut c, &format!("CREATE VIEW big AS SELECT id, k, {} AS a FROM t", case(1_000))).await; }
        all(&mut c, &format!("DROP VIEW IF EXISTS v; CREATE VIEW v AS {view}")).await;
        for q in ["SELECT id, a FROM v WHERE k = 77 ORDER BY id", "SELECT a FROM v WHERE id = 5", "SELECT COUNT(a) FROM v WHERE k = 7 AND a >= 0"] {
            let began = Instant::now();
            for _ in 0..5 { assert!(!failed(&c.run(q).await), "{name}: {q}: {}", c.run(q).await.chars().take(200).collect::<String>()); }
            let took = began.elapsed() / 5;
            let plan = c.run(&format!("EXPLAIN {q}")).await.lines().map(|l| l.split('|').skip(2).take(5).collect::<Vec<_>>().join("|")).collect::<Vec<_>>().join(" / ");
            println!("{name}: {q}: {took:.1?}: {plan}");
            if took > Duration::from_millis(40) { wrong.push(format!("{name}: {q}: {took:.1?}: {plan}")); }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
