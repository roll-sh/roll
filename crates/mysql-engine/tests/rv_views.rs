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

/// A view of a long sum is taken into its reader: that must never refuse a statement which a table of its own would let
/// through, nor answer anything else. Alone and on one another, and with a reader that is high itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn v4_high_views_answer_as_tables() {
    let heights = [(60, 1), (120, 1), (127, 1), (130, 1), (200, 1), (240, 1), (60, 3), (100, 5), (120, 4), (200, 2), (200, 3), (240, 2), (240, 3), (50, 12)];
    let mut each = tokio::task::JoinSet::new();
    for part in 0..3 {
        each.spawn(async move { high_views(&heights.into_iter().skip(part).step_by(3).collect::<Vec<_>>()).await });
    }
    let wrong: Vec<String> = each.join_all().await.into_iter().flatten().collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

async fn high_views(heights: &[(usize, usize)]) -> Vec<String> {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "SET cte_max_recursion_depth = 5000; SET max_execution_time = 10000; CREATE TABLE t (id INT PRIMARY KEY, n BIGINT, k INT, KEY k (k)); INSERT INTO t WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 500) SELECT n, n % 50, n % 100 FROM q; CREATE TABLE into_it (id INT PRIMARY KEY, a BIGINT)").await;
    all(&mut c, "CREATE FUNCTION f(x BIGINT) RETURNS BIGINT NO SQL RETURN x + 1").await;
    let sum = |of: &str, n: usize| format!("{of}{}", " + 1".repeat(n));
    let (mut wrong, mut asked, mut slowest) = (Vec::new(), 0, (Duration::ZERO, String::new()));
    for &(high, on) in heights {
        let all_of = Instant::now();
        for i in 1..=20 { c.run(&format!("DROP VIEW IF EXISTS v{i}")).await; }
        let mut below = "(SELECT id, n AS a, k FROM t) z".to_string();
        let mut made = String::new();
        for i in 1..=on {
            made = c.run(&format!("CREATE VIEW v{i} AS SELECT id, {} AS a, k FROM {below}", sum("a", high))).await;
            below = format!("v{i}");
        }
        if failed(&made) {
            println!("{high} on {on}: the view isn't made: {}", made.chars().take(120).collect::<String>());
            continue;
        }
        all(&mut c, &format!("DROP TABLE IF EXISTS w; CREATE TABLE w (id INT PRIMARY KEY, a BIGINT, k INT, KEY k (k)); INSERT INTO w SELECT id, n + {}, k FROM t", high * on)).await;
        for own in [0, 40, 100, 200] {
            let a = sum("a", own);
            for q in [
                format!("SELECT id, {a} AS x FROM @ WHERE k = 77 ORDER BY id"), format!("SELECT id FROM @ WHERE {a} > 40 AND k = 7 ORDER BY id"), format!("SELECT {a} AS x, COUNT(*) FROM @ GROUP BY x ORDER BY x"), format!("SELECT SUM({a}), MAX(a) FROM @"),
                format!("SELECT id FROM @ ORDER BY {a} DESC, id LIMIT 5"), format!("SELECT x.id, y.id FROM @ x JOIN @ y ON x.a = y.a WHERE x.id = 5 AND y.id < 200 AND x.a < {} ORDER BY 1, 2", a.replacen('a', "y.a + 5", 1)), format!("SELECT id, SUM({a}) OVER (PARTITION BY k ORDER BY id) AS r FROM @ WHERE k < 5 ORDER BY id"),
                format!("SELECT id FROM t WHERE id < 50 AND n < (SELECT {a} FROM @ q WHERE q.id = t.id) ORDER BY id"), format!("SELECT {a} FROM @ WHERE id = 3 UNION SELECT a FROM @ WHERE id = 4"), format!("SELECT DISTINCT {a} FROM @ ORDER BY 1 LIMIT 3"), format!("SELECT f({a}) FROM @ WHERE id = 5"),
                format!("SELECT SQL_CALC_FOUND_ROWS {a} AS x FROM @ ORDER BY id LIMIT 1"), format!("INSERT INTO into_it SELECT id, {a} FROM @ WHERE k = 9"), format!("UPDATE t JOIN @ q ON q.id = t.id SET t.k = {a} WHERE t.id = 8", a = a.replacen('a', "q.a", 1)), format!("DELETE t FROM t JOIN @ q ON q.id = t.id WHERE q.a = {a}", a = sum("t.n", own)),
            ] {
                let change = !q.starts_with("SELECT");
                let mut both = Vec::new();
                for from in [format!("v{on}"), "w".into()] {
                    if change { all(&mut c, "BEGIN").await; }
                    let began = Instant::now();
                    let mut said = c.run(&q.replace('@', &from)).await;
                    if began.elapsed() > Duration::from_secs(1) { println!("{high} on {on}, the reader {own}, {from}: {:.1?}: {}", began.elapsed(), q.chars().take(90).collect::<String>()); }
                    if from != "w" && began.elapsed() > slowest.0 { slowest = (began.elapsed(), format!("{high} on {on}, {own}: {}", q.chars().take(60).collect::<String>())); }
                    if change {
                        said += &c.run("SELECT SUM(id * 7 + n * 3 + k), COUNT(*) FROM t").await;
                        said += &c.run("SELECT SUM(id * a), COUNT(*) FROM into_it").await;
                        c.run("ROLLBACK").await;
                    }
                    both.push(said);
                }
                asked += 1;
                if both[0] != both[1] {
                    wrong.push(format!("{high} on {on}, the reader {own}: {}…: {:?}, not {:?}", q.chars().take(70).collect::<String>(), both[0].chars().take(110).collect::<String>(), both[1].chars().take(60).collect::<String>()));
                }
            }
        }
        println!("{high} on {on}: {:.1?}, {asked} asked so far, {} wrong; the slowest {:.1?}: {}", all_of.elapsed(), wrong.len(), slowest.0, slowest.1);
    }
    wrong
}

/// How long a statement over a high view is planned, and how long another connection waits meanwhile. (A measurement:
/// it only prints.)
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn v5_planning_high_views() {
    let s = std::sync::Arc::new(Server::start().await);
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "CREATE TABLE t (id INT PRIMARY KEY, n BIGINT, k INT, KEY k (k)); INSERT INTO t VALUES (1, 1, 1), (2, 2, 2), (3, 3, 3)").await;
    let sum = |of: &str, n: usize| format!("{of}{}", " + 1".repeat(n));
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    // The one worker is both's: what the other waits is what the statement doesn't pause.
    let longest = std::sync::Arc::new(std::sync::Mutex::new(Duration::ZERO));
    let (s2, l2, o2) = (s.clone(), longest.clone(), stop.clone());
    let other = tokio::spawn(async move {
        let mut c = s2.connect(Some("test")).await;
        while !o2.load(std::sync::atomic::Ordering::Relaxed) {
            let began = Instant::now();
            tokio::time::sleep(Duration::from_millis(1)).await;
            c.run("SELECT 1").await;
            let mut l = l2.lock().unwrap();
            *l = l.max(began.elapsed());
        }
    });
    for (high, on) in [(60, 1), (120, 1), (200, 1), (240, 1), (120, 2), (200, 2), (100, 4), (100, 5), (200, 3)] {
        for i in 1..=5 { c.run(&format!("DROP VIEW IF EXISTS v{i}")).await; }
        let mut below = "(SELECT id, n AS a, k FROM t) z".to_string();
        for i in 1..=on {
            let said = c.run(&format!("CREATE VIEW v{i} AS SELECT id, {} AS a, k FROM {below}", sum("a", high))).await;
            assert!(!failed(&said), "{said}");
            below = format!("v{i}");
        }
        for own in [0, 100, 200] {
            let a = sum("a", own);
            for (what, q) in [("a row", format!("SELECT id, {a} AS x FROM v{on} WHERE k = 2")), ("a sum", format!("SELECT SUM({a}), MAX(a) FROM v{on}")), ("a join", format!("SELECT x.id FROM v{on} x JOIN v{on} y ON x.a = y.a WHERE x.id = 1 AND x.a < {}", a.replacen('a', "y.a + 5", 1))), ("a subquery", format!("SELECT id FROM t WHERE n < (SELECT {a} FROM v{on} q WHERE q.id = t.id)"))] {
                let mut best = (Duration::MAX, Duration::MAX);
                let mut said = String::new();
                for _ in 0..3 {
                    *longest.lock().unwrap() = Duration::ZERO;
                    let began = Instant::now();
                    said = c.run(&q).await;
                    best.0 = best.0.min(began.elapsed());
                    tokio::time::sleep(Duration::from_millis(3)).await;
                    best.1 = best.1.min(*longest.lock().unwrap());
                }
                println!("{:>4} high, the reader {own:>3}, {what:<10}: {:>8.1?}, another waits {:>8.1?}{}", high * on, best.0, best.1, if failed(&said) { format!(": {}", said.chars().take(90).collect::<String>()) } else { String::new() });
            }
        }
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    other.await.unwrap();
}
<<<<<<< HEAD

/// A SELECT that turns out to be one group, because a query inside it asks for an aggregate of its rows, is remembered by
/// where it stands. A view's query stands in a text of its own: one at the same place must stay what it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v6_a_view_at_the_same_place_is_no_group() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "CREATE TABLE t (id INT PRIMARY KEY, n INT); INSERT INTO t VALUES (1, 10), (2, 20), (3, 30); CREATE VIEW v AS SELECT 1 AS a FROM t LIMIT 100; CREATE VIEW w AS SELECT id AS a FROM t UNION ALL SELECT 5 FROM t; CREATE VIEW d AS SELECT DISTINCT n AS a FROM t").await;
    let mut wrong = Vec::new();
    for mode in ["DEFAULT", "''"] {
        all(&mut c, &format!("SET sql_mode = {mode}")).await;
        for (from, sum) in [("v", 3), ("w", 21), ("d", 60)] {
            // The view's text is longer than it was written: the statement goes through every length it may have.
            for pad in 0..260 {
                let q = format!("SELECT (SELECT SUM({from}.a)) AS s{} FROM {from}", "x".repeat(pad % 60) + &" ".repeat(pad - pad % 60));
                let said = c.run(&q).await;
                if said != sum.to_string() { wrong.push(format!("{mode}, {from}, {} long: {said:?}, not {sum}", q.len())); }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
||||||| merged common ancestors
=======

/// A SELECT that turns out to be one group, because a query inside it asks for an aggregate of its rows, is remembered by
/// where it stands. A view's query stands in a text of its own: one at the same place must stay what it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v6_a_view_at_the_same_place_is_no_group() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "CREATE TABLE t (id INT PRIMARY KEY, n INT); INSERT INTO t VALUES (1, 10), (2, 20), (3, 30); CREATE VIEW v AS SELECT 1 AS a FROM t LIMIT 100; CREATE VIEW w AS SELECT id AS a FROM t UNION ALL SELECT 5 FROM t; CREATE VIEW d AS SELECT DISTINCT n AS a FROM t").await;
    let mut wrong = Vec::new();
    for mode in ["DEFAULT", "''"] {
        all(&mut c, &format!("SET sql_mode = {mode}")).await;
        for (from, sum) in [("v", 3), ("w", 21), ("d", 60)] {
            // The view's text is longer than it was written: the statement goes through every length it may have.
            for pad in 0..260 {
                let q = format!("SELECT (SELECT SUM({from}.a)) AS s{} FROM {from}", "x".repeat(pad % 60) + &" ".repeat(pad - pad % 60));
                let said = c.run(&q).await;
                if said != sum.to_string() { wrong.push(format!("{mode}, {from}, {} long: {said:?}, not {sum}", q.len())); }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// As in rolld: an engine opens only where the allocator counts.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);
>>>>>>> review/rv-engine
