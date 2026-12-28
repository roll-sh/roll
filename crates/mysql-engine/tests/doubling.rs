//! Short texts whose work could double with each level: none does, and any that takes long ends when it's told to.
//!
//! `DOUBLING=look` goes through every family in several statements and says which grow fast, and where; `DOUBLING=stop`
//! has one (`DOUBLING_SQL`, a file) end in each way while another connection asks on the same worker.
#![cfg(not(debug_assertions))]

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};
use support::Server;

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

fn around(open: &str, middle: &str, close: &str, n: usize) -> String {
    format!("{}{middle}{}", open.repeat(n), close.repeat(n))
}

fn list(n: usize, f: impl Fn(usize) -> String, by: &str) -> String {
    (0..n).map(f).collect::<Vec<_>>().join(by)
}

type Made = Box<dyn Fn(usize) -> String + Send + Sync>;

/// Expressions that hold themselves.
fn expressions() -> Vec<(String, Made)> {
    let mut all: Vec<(String, Made)> = Vec::new();
    for (open, close) in [
        ("- ", ""), ("~", ""), ("!", ""), ("NOT ", ""), ("BINARY ", ""), ("- - (", ")"), ("(", " IS NULL)"), ("(", " IS NOT TRUE)"), ("(", " COLLATE utf8mb4_bin)"), ("(", " + 1)"), ("(1 + ", ")"), ("(", " = 1)"), ("(", " <=> 1)"), ("(", " AND 1 OR 0)"), ("(", " XOR 1)"), ("(", " LIKE 1)"), ("(", " NOT LIKE 1 ESCAPE '|')"), ("(", " REGEXP 1)"), ("(", " IN (1))"), ("(", " IN (1, id))"), ("(", " NOT IN (1, 2))"), ("(", " BETWEEN 0 AND 1)"), ("(1 BETWEEN ", " AND 2)"), ("(1 BETWEEN 0 AND ", ")"),
        ("(", " SOUNDS LIKE 1)"), ("(", " MEMBER OF ('[1]'))"), ("(", " DIV 1)"), ("(", " << 0)"), ("('2020-01-01' + INTERVAL ", " DAY)"), ("(", " + INTERVAL 1 DAY)"), ("(INTERVAL 1 DAY + ", ")"), ("CONVERT(", ", SIGNED)"), ("CONVERT(", " USING latin1)"), ("SUBSTRING(", " FROM 1 FOR 1)"), ("TRIM(BOTH 'a' FROM ", ")"), ("POSITION(1 IN ", ")"), ("EXTRACT(DAY FROM ", ")"),
        ("(ROW(1, ", ") = ROW(1, 1))"), ("((1, ", ") IN ((1, 1)))"), ("((1, ", ") IN ((1, 1), (id, 2)))"), ("((1, ", ") < (1, 1))"), ("JSON_ARRAY(", ")"), ("JSON_OBJECT('a', ", ")"), ("JSON_EXTRACT(JSON_ARRAY(", "), '$[0]')"), ("JSON_MERGE_PRESERVE('[]', ", ")"), ("CAST(JSON_ARRAY(", ") AS CHAR)"), ("JSON_SCHEMA_VALID('{}', JSON_ARRAY(", "))"), ("@a := (", ")"), ("@a := (", ") + 1"), ("LAST_INSERT_ID(", ")"), ("INTERVAL(1, ", ")"), ("FIELD(1, ", ")"), ("ELT(1, ", ")"), ("CHAR(", " USING utf8mb4)"), ("WEIGHT_STRING(", ")"),
        ("IFNULL(NULL, ", ")"), ("IFNULL(", ", 1)"), ("COALESCE(", ", 1)"), ("NULLIF(", ", 3)"), ("NULLIF(3, ", ")"), ("IF(", ", 1, 2)"), ("IF(1, ", ", 2)"), ("REGEXP_REPLACE(", ", 'a', 'b')"), ("CASE WHEN 0 THEN 1 ELSE ", " END"), ("CASE ", " WHEN 1 THEN 1 WHEN 2 THEN 2 END"), ("CASE 1 WHEN ", " THEN 1 END"), ("ANY_VALUE(", ")"), ("CONCAT(", ", 'a')"), ("CONCAT_WS(',', ", ", 'a')"), ("GREATEST(", ", 1)"), ("LEAST(1, ", ")"), ("REPLACE(", ", 'a', 'b')"), ("DATE_FORMAT(", ", '%Y')"), ("ROUND(", ")"), ("ROUND(1, ", ")"), ("HEX(", ")"), ("QUOTE(", ")"), ("JSON_QUOTE(", ")"), ("TO_BASE64(", ")"), ("REPEAT(", ", 2)"), ("JSON_SET('[1]', '$[0]', CAST(", " AS CHAR))"), ("JSON_OBJECT('a', CAST(", " AS CHAR))"), ("(SELECT ", " AS a FROM t GROUP BY a HAVING a + 1 > 0 ORDER BY a + 1 LIMIT 1)"), ("(SELECT ", " AS a HAVING a + 1 > 0 ORDER BY a + 1)"), ("(SELECT ", " AS a FROM t HAVING a > 0 AND COUNT(*) > 0)"),
        // The other sides of what has several.
        ("((1, 2) IN ((", ", 2), (3, 4)))"), ("((1, 2) IN ((3, 4), (", ", 2)))"), ("((id, 2) IN ((1, ", "), (3, 4), (5, 6)))"), ("((1, 2) = (", ", 2))"), ("((1, 2) < (1, ", "))"), ("((", ", 2) >= (1, 2))"), ("(1 IN (", "))"), ("(1 IN (", ", id))"), ("(1 IN (id, 2, ", "))"), ("(id BETWEEN ", " AND 5)"), ("(id NOT BETWEEN 0 AND ", ")"),
        ("(1 = ", ")"), ("(1 <=> ", ")"), ("(id < ", ")"), ("(1 AND ", ")"), ("(0 OR ", ")"), ("(1 XOR ", ")"), ("(1 LIKE ", ")"), ("('a' LIKE 'b' ESCAPE ", ")"), ("(1 REGEXP ", ")"), ("(1 DIV ", ")"), ("(1 - ", ")"), ("(1 MEMBER OF (CAST(", " AS JSON)))"), ("COALESCE(NULL, ", ")"), ("IF(0, 1, ", ")"), ("CASE WHEN ", " THEN 1 ELSE 0 END"), ("CASE 1 WHEN 2 THEN 0 ELSE ", " END"), ("CASE 1 WHEN 1 THEN ", " END"),
        ("CONCAT('a', ", ")"), ("CONCAT_WS(", ", 'a', 'b')"), ("GREATEST(1, ", ")"), ("LEAST(", ", 1)"), ("FIELD(", ", 1, 2)"), ("ELT(", ", 1, 2)"), ("INTERVAL(", ", 1, 2)"), ("REPLACE('a', ", ", 'b')"), ("DATE_ADD('2020-01-01', INTERVAL ", " DAY)"), ("DATE_ADD(", ", INTERVAL 1 DAY)"), ("TIMESTAMPDIFF(DAY, ", ", '2020-01-01')"), ("MOD(5, ", ")"), ("JSON_CONTAINS('[1]', CAST(", " AS JSON))"),
        ("((", ", 1) IN (SELECT 1, 1))"), ("((1, ", ") IN (SELECT 1, 1))"), ("(1 < ANY (SELECT ", "))"), ("((SELECT 1 LIMIT 1) + ", ")"), ("(SELECT 1 UNION SELECT ", " LIMIT 1)"), ("(SELECT COUNT(DISTINCT ", ") FROM t)"), ("(SELECT GROUP_CONCAT(", " ORDER BY 1) FROM t)"), ("(SELECT RANK() OVER (PARTITION BY ", " ORDER BY id) FROM t LIMIT 1)"), ("(SELECT LAG(1, 1, ", ") OVER (ORDER BY id) FROM t LIMIT 1)"),
        ("(SELECT 1 FROM t GROUP BY id HAVING ", " LIMIT 1)"), ("(SELECT 1 FROM t a LEFT JOIN (SELECT ", " AS b) c ON 1 LIMIT 1)"), ("(SELECT (1, 2) IN ((", ", 2), (3, 4)))"),
        ("(SELECT ", ")"), ("(SELECT * FROM (SELECT ", ") x)"), ("(SELECT ", " UNION SELECT 1 LIMIT 1)"), ("(SELECT ", " HAVING 1)"), ("(SELECT ", " GROUP BY 1)"), ("(SELECT ", " AS a ORDER BY a)"), ("(SELECT ", " AS a HAVING a)"), ("(SELECT ", " AS a HAVING a > 0 ORDER BY a)"), ("(SELECT SUM(", ") AS a HAVING a > 0 ORDER BY a)"), ("(SELECT DISTINCT ", " AS a ORDER BY a)"), ("(SELECT ", " AS a FROM t GROUP BY a WITH ROLLUP HAVING a > 0 LIMIT 1)"), ("(SELECT ", " AS a UNION SELECT 1 ORDER BY a LIMIT 1)"), ("(SELECT ", " AS a FROM t GROUP BY a HAVING a > 0 LIMIT 1)"), ("(SELECT DISTINCT ", ")"), ("(SELECT ", " FROM DUAL WHERE 1 GROUP BY 1 HAVING 1)"), ("(SELECT 1 FROM t WHERE ", " LIMIT 1)"), ("(SELECT 1 FROM t ORDER BY ", " LIMIT 1)"), ("(SELECT 1 FROM t GROUP BY ", " LIMIT 1)"), ("(SELECT 1 HAVING ", ")"), ("(SELECT SUM(", ") OVER ())"), ("(SELECT SUM(", "))"), ("(SELECT SUM(1) OVER (ORDER BY ", "))"), ("(VALUES ROW(", "))"), ("(WITH a AS (SELECT ", " AS b) SELECT b FROM a)"), ("(1 > ALL (SELECT ", "))"), ("(1 = ANY (SELECT ", "))"), ("(1 IN (SELECT ", "))"), ("(", " IN (SELECT 1))"), ("(", " > ALL (SELECT 0))"), ("((1, 1) IN (SELECT 1, ", "))"), ("EXISTS (SELECT ", ")"), ("EXISTS (SELECT 1 FROM t WHERE ", ")"), ("(NOT EXISTS (SELECT 1 FROM t WHERE ", "))"),
        ("(SELECT GROUP_CONCAT(1 ORDER BY ", "))"), ("(SELECT a FROM JSON_TABLE(JSON_ARRAY(", "), '$[*]' COLUMNS (a INT PATH '$')) j)"), ("EXISTS (SELECT 1 FROM t a LEFT JOIN t b ON ", ")"), ("EXISTS (SELECT 1 FROM t a JOIN t b ON ", ")"), ("(SELECT MAX(", ") FROM t WHERE id = 1)"), ("(SELECT 1 + (", "))"), ("(SELECT SUM(", ") OVER (ORDER BY id) FROM t LIMIT 1)"), ("(SELECT * FROM (SELECT CASE WHEN 1 THEN ", " END AS a) x)"),
    ] {
        all.push((format!("{open}…{close}"), Box::new(move |n| around(open, "1", close, n))));
        // What a row changes takes other ways than constants.
        all.push((format!("{open}…{close} of id"), Box::new(move |n| around(open, "id", close, n))));
    }
    all
}

/// What stands after FROM.
fn tables() -> Vec<(String, Made)> {
    vec![
        ("commas in parentheses".into(), Box::new(|n| format!("{}t z{}", list(n, |i| format!("(t a{i}, "), ""), ")".repeat(n))) as Made),
        ("joins in parentheses to the left".into(), Box::new(|n| format!("{}t z{}", "(".repeat(n), list(n, |i| format!(" JOIN t a{i})"), "")))),
        ("joins in parentheses to the right".into(), Box::new(|n| format!("{}t z{}", list(n, |i| format!("(t a{i} JOIN "), ""), ")".repeat(n)))),
        ("LEFT JOINs to the right".into(), Box::new(|n| format!("{}t z{}", list(n, |i| format!("t a{i} LEFT JOIN ("), ""), ") ON 1".repeat(n)))),
        ("LEFT JOINs".into(), Box::new(|n| format!("t z {}", list(n, |i| format!("LEFT JOIN t a{i} ON a{i}.id = z.id"), " ")))),
        ("RIGHT JOINs".into(), Box::new(|n| format!("t z {}", list(n, |i| format!("RIGHT JOIN t a{i} ON 1"), " ")))),
        ("RIGHT JOINs by id".into(), Box::new(|n| format!("t z {}", list(n, |i| format!("RIGHT JOIN t a{i} ON a{i}.id = z.id"), " ")))),
        ("JOINs".into(), Box::new(|n| format!("t z {}", list(n, |i| format!("JOIN t a{i} ON a{i}.id = z.id"), " ")))),
        ("JOINs without a condition".into(), Box::new(|n| format!("t z {}", list(n, |i| format!("JOIN t a{i}"), " ")))),
        ("NATURAL".into(), Box::new(|n| format!("t z {}", list(n, |i| format!("NATURAL JOIN t b{i}"), " ")))),
        ("USING".into(), Box::new(|n| format!("t z {}", list(n, |i| format!("JOIN t b{i} USING (id)"), " ")))),
        ("NATURAL LEFT".into(), Box::new(|n| format!("t z {}", list(n, |i| format!("NATURAL LEFT JOIN t b{i}"), " ")))),
        ("NATURAL RIGHT".into(), Box::new(|n| format!("t z {}", list(n, |i| format!("NATURAL RIGHT JOIN t b{i}"), " ")))),
        ("derived tables".into(), Box::new(|n| format!("t z, {}", list(n, |i| format!("(SELECT {i} AS a) x{i}"), ", ")))),
        ("derived in derived".into(), Box::new(|n| format!("{} z", around("(SELECT * FROM ", "(SELECT 1 AS id) x", ") x", n).trim_end_matches(" x")))),
        ("derived in derived, each a sum".into(), Box::new(|n| format!("{} z", around("(SELECT id + id AS id FROM ", "(SELECT 1 AS id) x", ") x", n).trim_end_matches(" x")))),
        ("derived in derived, grouped".into(), Box::new(|n| format!("{} z", around("(SELECT id FROM ", "(SELECT 1 AS id) x", " x GROUP BY id HAVING id > 0)", n)))),
        ("subqueries of ON".into(), Box::new(|n| (0..n).fold("t z".to_string(), |q, i| format!("t {} JOIN t b{i} ON EXISTS (SELECT 1 FROM {q})", if i + 1 == n { "z".into() } else { format!("a{i}") })))),
        ("LATERAL".into(), Box::new(|n| format!("(SELECT 1 AS a) z {}", list(n, |i| format!("JOIN LATERAL (SELECT {}.a + 1 AS a) x{}", if i == 0 { "z".into() } else { format!("x{i}") }, i + 1), " ")))),
    ]
}

/// Every statement a family is asked in.
fn statements() -> Vec<(String, Made)> {
    let mut all: Vec<(String, Made)> = Vec::new();
    let e = Arc::new(expressions());
    for k in 0..e.len() {
        for (name, form) in [("SELECT", "SELECT @ FROM t"), ("no table", "SELECT @"), ("WHERE", "SELECT id FROM t WHERE @ AND n = @ ORDER BY @"), ("GROUP BY", "SELECT @, COUNT(*) FROM t GROUP BY @ WITH ROLLUP"), ("HAVING", "SELECT @ AS a FROM t HAVING a > 0"), ("UPDATE", "UPDATE t SET n = @ WHERE id = 1"), ("a derived table", "SELECT a FROM (SELECT @ AS a FROM t LIMIT 2) x WHERE a = 1")] {
            let e = e.clone();
            if e[k].0.ends_with(" of id") && name == "no table" {
                continue;
            }
            all.push((format!("{name}: {}", e[k].0), { Box::new(move |n| form.replace('@', &(e[k].1)(n))) }));
        }
    }
    let f = Arc::new(tables());
    for k in 0..f.len() {
        for (name, form) in [("one", "SELECT 1 FROM @ LIMIT 1"), ("all", "SELECT * FROM @ LIMIT 1"), ("WHERE", "SELECT 1 FROM @ WHERE z.id = 1 LIMIT 1"), ("DELETE", "DELETE z FROM @ WHERE z.id = 7")] {
            let f = f.clone();
            all.push((format!("{name}: FROM {}", f[k].0), Box::new(move |n| form.replace('@', &(f[k].1)(n)))));
        }
    }
    // Each query is one group, because the innermost asks for an aggregate of its rows; the innermost query's is met first.
    all.push(("aggregates of the queries around".into(), Box::new(|n| (0..n).fold(list(n, |i| format!("MAX(a{}.id)", n - 1 - i), " + "), |q, i| format!("(SELECT {q} FROM t a{})", n - 1 - i)).replacen("(SELECT", "SELECT (SELECT", 1) + ")")));
    all.push(("parameters without a type".into(), Box::new(|n| format!("PREPARE p FROM 'SELECT {}'", around("COALESCE(", "?", ", ?)", n)))));
    all.push(("parameters without a type, to the right".into(), Box::new(|n| format!("PREPARE p FROM 'SELECT {} = 1'", around("COALESCE(?, ", "?", ")", n)))));
    all.push(("parameters in BETWEEN".into(), Box::new(|n| format!("PREPARE p FROM 'SELECT {}'", around("(", "?", " BETWEEN ? AND ?)", n)))));
    all.push(("parameters in rows".into(), Box::new(|n| format!("PREPARE p FROM 'SELECT {}'", around("((?, ", "?", ") IN ((1, ?), (?, 2)))", n)))));
    all.push(("DELETE of all pairs".into(), Box::new(|n| format!("DELETE z FROM t z {}", list(n, |i| format!("JOIN t a{i}"), " ")))));
    all.push(("DELETE of all pairs, RIGHT".into(), Box::new(|n| format!("DELETE z FROM t z {}", list(n, |i| format!("RIGHT JOIN t a{i} ON 1"), " ")))));
    all.push(("COUNT of all pairs".into(), Box::new(|n| format!("SELECT COUNT(*) FROM t z {}", list(n, |i| format!("JOIN t a{i}"), " ")))));
    all.push(("functions that call functions in WHERE".into(), Box::new(|n| format!("SELECT f{n}() FROM t WHERE f{n}() > 0"))));
    all.push(("functions that call functions in queries".into(), Box::new(|n| format!("SELECT f{n}()"))));
    all.push(("functions that call functions".into(), Box::new(|n| format!("SELECT g{n}()"))));
    all.push(("CTEs, each of the one before".into(), Box::new(|n| format!("WITH c0 AS (SELECT 1 AS a), {} SELECT * FROM c{n}", list(n, |i| format!("c{} AS (SELECT a + 1 AS a FROM c{i})", i + 1), ", ")))));
    all.push(("CTEs, each of the one before twice".into(), Box::new(|n| format!("WITH c0 AS (SELECT 1 AS a), {} SELECT * FROM c{n}", list(n, |i| format!("c{} AS (SELECT x.a FROM c{i} x JOIN c{i} y ON x.a = y.a)", i + 1), ", ")))));
    all
}

async fn prepared(s: &Server) -> support::Client {
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, n INT, s TEXT); INSERT INTO t VALUES (1, 1, 'a'), (2, 2, 'b')").await;
    c
}

/// Nothing of these sizes takes so long by itself.
const SLOW: Duration = Duration::from_millis(250);

/// Those that grow fast: how far they come in half a second, and how much of it is preparing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn look() {
    if std::env::var("DOUBLING").as_deref() != Ok("look") {
        return;
    }
    let (part, parts) = std::env::var("DOUBLING_PART").ok().and_then(|p| p.split_once('/').map(|(a, b)| (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap()))).unwrap_or((0, 1));
    let only = std::env::var("DOUBLING_ONLY").unwrap_or_default();
    // (To see how one goes on: `DOUBLING_SLOW` in milliseconds.)
    let slow = std::env::var("DOUBLING_SLOW").map_or(SLOW, |ms| Duration::from_millis(ms.parse().unwrap()));
    let s = Server::start().await;
    let mut c = prepared(&s).await;
    c.run("CREATE FUNCTION f0() RETURNS INT READS SQL DATA RETURN 1; CREATE FUNCTION g0() RETURNS INT DETERMINISTIC RETURN 1").await;
    for i in 1..=60 {
        c.run(&format!("CREATE FUNCTION f{i}() RETURNS INT READS SQL DATA RETURN (SELECT f{}() FROM t WHERE id = 1); CREATE FUNCTION g{i}() RETURNS INT DETERMINISTIC RETURN g{}() + 1", i - 1, i - 1)).await;
    }
    for (k, (name, made)) in statements().into_iter().enumerate() {
        if k % parts != part || !name.contains(&only) {
            continue;
        }
        let mut before = Duration::ZERO;
        for n in [4, 8, 11, 14, 17, 20, 24, 30, 40, 60] {
            let sql = made(n);
            let took = async |c: &mut support::Client, sql: &str| {
                let killer = c.0.killer();
                let over = Arc::new(AtomicBool::new(false));
                let (o, began) = (over.clone(), Instant::now());
                let k = std::thread::spawn(move || { while began.elapsed() < Duration::from_secs(2) { if o.load(Relaxed) { return } std::thread::sleep(Duration::from_millis(5)); } killer.kill_query() });
                let said = c.run(sql).await;
                let took = began.elapsed();
                over.store(true, Relaxed);
                k.join().unwrap();
                (took, said)
            };
            let (mut t, answer) = took(&mut c, &sql).await;
            for _ in 0..if t > slow && t < Duration::from_secs(2) { 2 } else { 0 } {
                t = t.min(took(&mut c, &sql).await.0);
            }
            let said = answer.chars().take(70).collect::<String>().replace('\n', " / ");
            if t > slow {
                let (p, _) = took(&mut c, &format!("PREPARE s FROM '{}'", sql.replace('\'', "''"))).await;
                let (x, _) = took(&mut c, &format!("EXPLAIN {sql}")).await;
                println!("GROWS {name} | {n} levels {t:.0?} (before {before:.0?}), prepare {p:.0?}, explain {x:.0?} | {said}");
                break;
            }
            before = t;
            if std::env::var_os("DOUBLING_ALL").is_some() {
                println!("{name}: {n} levels {t:.1?}");
            }
        }
    }
    println!("looked");
}

/// The texts themselves, for the real server: `DOUBLING_OUT` is a directory, `DOUBLING_ONLY` a file of names.
#[test]
fn print() {
    if std::env::var("DOUBLING").as_deref() != Ok("print") {
        return;
    }
    let (out, names) = (std::env::var("DOUBLING_OUT").unwrap(), std::fs::read_to_string(std::env::var("DOUBLING_ONLY").unwrap()).unwrap());
    let all = statements();
    for (k, name) in names.lines().enumerate() {
        let made = &all.iter().find(|a| a.0 == name).unwrap_or_else(|| panic!("{name}")).1;
        for n in [8, 11, 14, 17, 24, 60] {
            std::fs::write(format!("{out}/{k:02}-{n:02}.sql"), made(n)).unwrap();
        }
    }
}

/// One that goes on for ever, on the only worker there is: how soon it ends in each way, and how long others wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn stop() {
    if std::env::var("DOUBLING").as_deref() != Ok("stop") {
        return;
    }
    let (only, n) = (std::env::var("DOUBLING_ONLY").unwrap(), std::env::var("DOUBLING_N").map_or(60, |n| n.parse().unwrap()));
    let how = std::env::var("DOUBLING_HOW").unwrap();
    let (name, made) = statements().into_iter().find(|(name, _)| *name == only).expect("a family");
    let sql = made(n);
    let s = Arc::new(Server::start().await);
    let mut c = prepared(&s).await;
    c.run("CREATE FUNCTION f0() RETURNS INT READS SQL DATA RETURN 1").await;
    for i in 1..=if name.contains("functions that call functions in") { n } else { 0 } {
        c.run(&format!("CREATE FUNCTION f{i}() RETURNS INT READS SQL DATA RETURN (SELECT f{}() FROM t WHERE id = 1)", i - 1)).await;
    }
    if how == "time" {
        c.run("SET max_execution_time = 1000").await;
    }
    let (killer, began) = (c.0.killer(), Instant::now());
    let j = tokio::spawn(async move { let said = c.run(&sql).await; (said, Instant::now()) });
    let kind = how.clone();
    let k = std::thread::spawn(move || { std::thread::sleep(Duration::from_secs(1)); match kind.as_str() { "kill" => killer.kill_query(), "gone" => killer.kill_connection(), _ => {} } });
    let (rt, s2, over) = (tokio::runtime::Handle::current(), s.clone(), Arc::new(AtomicBool::new(false)));
    let o = over.clone();
    let other = std::thread::spawn(move || {
        let mut waits = Vec::new();
        while !o.load(Relaxed) {
            let (s, asked) = (s2.clone(), Instant::now());
            let (said, hears) = std::sync::mpsc::channel();
            rt.spawn(async move { let mut c = s.connect(Some("test")).await; c.run("SELECT id FROM t WHERE id = 1").await; drop(said.send(())) });
            drop(hears.recv_timeout(Duration::from_secs(12)));
            waits.push(asked.elapsed());
            std::thread::sleep(Duration::from_millis(3));
        }
        waits.sort();
        (waits[waits.len() / 2], *waits.last().unwrap())
    });
    // A thread of its own looks at the clock: the runtime's may be at work.
    let hears = { let (say, hears) = std::sync::mpsc::channel(); tokio::spawn(async move { drop(say.send(j.await.unwrap())) }); hears };
    let said = tokio::task::block_in_place(|| hears.recv_timeout(Duration::from_secs(12)));
    over.store(true, Relaxed);
    k.join().unwrap();
    let (usual, longest) = other.join().unwrap();
    match said {
        Ok((said, at)) => println!("STOP {how} | {name} | {:.0?} after 1 s | others wait {usual:.1?}, at most {longest:.0?} | {}", (at - began).saturating_sub(Duration::from_secs(1)), said.chars().take(60).collect::<String>().replace('\n', " / ")),
        Err(_) => println!("STOP {how} | {name} | STILL AT WORK after 12 s | others wait {usual:.1?}, at most {longest:.0?}"),
    }
    std::process::exit(0);
}
