//! Review rv-engine: answers that may be wrong. Each test that fails is a finding.

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use support::*;

async fn all(c: &mut Client, sql: &str) {
    for s in sql.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        let said = c.run(s).await;
        assert!(!said.lines().any(|l| l.split(' ').next().is_some_and(|w| w.len() == 4 && w.parse::<u32>().is_ok())), "{s}: {said}");
    }
}

async fn sorted(c: &mut Client, q: &str) -> Vec<String> {
    let mut l: Vec<String> = c.run(q).await.lines().map(String::from).collect();
    l.sort();
    l
}

/// `first` reads in a transaction; another connection rebuilds `b`; then `b` is read. 1412 is right, its two rows
/// would be too, none is wrong.
async fn rebuilt_after(first: &str) {
    let s = Server::start().await;
    let (mut c, mut other) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
    all(&mut c, "CREATE TABLE a (id INT PRIMARY KEY); CREATE TABLE b (id INT PRIMARY KEY, v INT); CREATE TABLE w (n INT); INSERT INTO a VALUES (1); INSERT INTO b VALUES (1, 1), (2, 2); INSERT INTO w VALUES (0);
        CREATE FUNCTION f() RETURNS INT READS SQL DATA RETURN (SELECT COUNT(*) FROM b)").await;
    all(&mut c, "BEGIN").await;
    let said = c.run(first).await;
    all(&mut other, "ALTER TABLE b MODIFY v BIGINT").await;
    let second = if first.contains("FROM a -- f") { "SELECT f()" } else { "SELECT COUNT(*) FROM b" };
    let found = c.run(second).await;
    assert!(found == "2" || found.starts_with("1412"), "BEGIN; {first} ({said}); [another: ALTER TABLE b MODIFY v BIGINT]; {second}: {found}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a1_rebuilt_after_select() {
    rebuilt_after("SELECT * FROM a").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a1_rebuilt_after_select_into() {
    rebuilt_after("SELECT COUNT(*) INTO @n FROM a").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a1_rebuilt_after_set() {
    rebuilt_after("SET @n = (SELECT COUNT(*) FROM a)").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a1_rebuilt_after_update_with_subquery() {
    rebuilt_after("UPDATE w SET n = (SELECT COUNT(*) FROM a)").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a1_rebuilt_after_insert_select() {
    rebuilt_after("INSERT INTO w SELECT id FROM a").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a1_rebuilt_read_by_a_function() {
    rebuilt_after("SELECT * FROM a -- f").await;
}

/// At READ COMMITTED a function that reads takes a new snapshot under the statement that calls it.
#[tokio::test(flavor = "multi_thread")]
async fn a2_a_function_moves_the_snapshot_of_its_statement() {
    let s = Server::start().await;
    let (mut c, mut other) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
    all(&mut c, "CREATE TABLE t (id INT PRIMARY KEY, k INT, v INT, KEY k (k)); CREATE TABLE u (n INT); INSERT INTO u VALUES (1);
        INSERT INTO t WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 40) SELECT n, n, n FROM q").await;
    let made = c.run("CREATE FUNCTION f(x INT) RETURNS INT DETERMINISTIC READS SQL DATA BEGIN DECLARE a INT; IF x = 1 THEN DO GET_LOCK('begun', 0); END IF; DO SLEEP(0.05); SELECT n INTO a FROM u; RETURN a; END").await;
    assert!(made.starts_with("ok"), "{made}");
    all(&mut c, "SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED").await;
    // Only once the query runs: on a busy machine it may begin late, and then 20 rows are all there are. (The function
    // takes the lock in its first call and keeps it.)
    let late = tokio::spawn(async move {
        while other.run("SELECT IS_USED_LOCK('begun') IS NULL").await != "0" {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        other.run("DELETE FROM t WHERE id > 20").await
    });
    let found = c.run("SELECT id, v FROM t FORCE INDEX (k) WHERE k > 0 AND f(id) = 1").await;
    c.run("DO RELEASE_ALL_LOCKS()").await;
    late.await.unwrap();
    let n = found.lines().count();
    assert!(n == 40, "one statement reads one snapshot, of 40 rows: {n} lines, the last {:?}", found.lines().last());
}

/// At READ UNCOMMITTED an entry's row may be gone when it is fetched.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a3_read_uncommitted_by_an_index() {
    let s = Server::start().await;
    let (mut c, mut other) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
    all(&mut c, "CREATE TABLE t (id INT PRIMARY KEY, k INT, v INT, KEY k (k)); INSERT INTO t VALUES (1, 1, 1); SET SESSION TRANSACTION ISOLATION LEVEL READ UNCOMMITTED").await;
    let over = Arc::new(AtomicBool::new(false));
    let o = over.clone();
    let writer = tokio::spawn(async move {
        while !o.load(Ordering::Relaxed) {
            other.run("BEGIN; INSERT INTO t VALUES (2, 2, 2), (3, 3, 3), (4, 4, 4), (5, 5, 5); ROLLBACK").await;
        }
    });
    let began = std::time::Instant::now();
    let (mut bad, mut n) = (None, 0);
    while bad.is_none() && began.elapsed().as_secs() < 10 {
        n += 1;
        let found = c.run("SELECT id, v FROM t FORCE INDEX (k) WHERE k > 0").await;
        bad = found.lines().any(|l| l.starts_with("1712")).then_some(found);
    }
    over.store(true, Ordering::Relaxed);
    writer.await.unwrap();
    assert_eq!(bad, None, "after {n} reads");
}

/// The same question by an index and by the table. The columns are of all types, the constants of others.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a4_an_index_changes_no_answer() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    let columns: &[(&str, &str, &[&str])] = &[
        ("i", "INT", &["-5", "0", "1", "2", "127", "2147483647", "NULL"]), ("n", "BIGINT UNSIGNED", &["0", "1", "18446744073709551615", "9007199254740993", "NULL"]),
        ("ti", "TINYINT", &["-128", "127", "0", "1", "NULL"]), ("d", "DECIMAL(6,2)", &["1.00", "1.01", "9.99", "-1.01", "0", "9999.99", "NULL"]),
        ("r", "DOUBLE", &["0", "-0.0", "1.5", "0.1", "1e300", "NULL"]), ("fl", "FLOAT", &["0.1", "1.5", "0", "NULL"]),
        ("s", "VARCHAR(20)", &["'a'", "'A'", "'á'", "'ab'", "'10'", "'1.0'", "' 1'", "''", "'2024-01-01'", "NULL"]), ("sb", "VARCHAR(20) COLLATE utf8mb4_bin", &["'a'", "'A'", "'a '", "''", "NULL"]),
        ("sg", "VARCHAR(20) COLLATE utf8mb4_general_ci", &["'a'", "'A '", "'ß'", "'s'", "'a\\t'", "NULL"]), ("ch", "CHAR(5)", &["'a'", "'b '", "''", "NULL"]), ("vb", "VARBINARY(9)", &["'a'", "'a\\0'", "x'ff'", "''", "NULL"]),
        ("da", "DATE", &["'2024-01-01'", "'2024-02-29'", "NULL"]), ("dt", "DATETIME", &["'2024-01-01 00:00:00'", "'2024-01-01 00:00:01'", "'2024-01-01 12:00:00'", "NULL"]),
        ("dt3", "DATETIME(3)", &["'2024-01-01 00:00:00.500'", "'2024-01-01 00:00:00'", "NULL"]), ("ts", "TIMESTAMP NULL", &["'2024-01-01 00:00:00'", "'2024-01-01 00:00:01'", "NULL"]),
        ("tm", "TIME(1)", &["'10:00:00.5'", "'-01:00:00'", "'00:00:00'", "NULL"]), ("y", "YEAR", &["2024", "1999", "0", "NULL"]),
        ("e", "ENUM('b','a','1')", &["'b'", "'a'", "'1'", "NULL"]), ("st", "SET('x','y')", &["'x'", "'x,y'", "''", "NULL"]), ("bi", "BIT(9)", &["b'1'", "b'100000000'", "b'0'", "NULL"]),
        ("tx", "TEXT", &["'abcdef'", "'abcxyz'", "'abc'", "'ab'", "NULL"]),
    ];
    let constants = [
        "0", "1", "-1", "1.005", "'1.005'", "9.994", "'9.994'", "'9.996'", "1.5", "0.1", "127", "128", "300", "-129", "18446744073709551615", "-0.0", "1e0", "'1'", "'1abc'", "'a'", "'A'", "'ab'", "'abcd'", "'a '", "''", "NULL",
        "'2024-01-01'", "'2024-01-01 00:00:00.4'", "'2024-01-01 00:00:00.6'", "'2024-01-01 00:00:00.500'", "20240101", "DATE '2024-01-01'", "TIMESTAMP '2024-01-01 00:00:00.6'", "TIME '10:00:00.5'", "'10:00:00.46'", "'10:00:00.54'",
        "TIME '10:00:00.54'", "2024", "'2024'", "24", "x'61'", "b'1'", "'b'", "2", "'x'", "'x,y'", "TRUE", "'9007199254740993'", "9007199254740993", "9007199254740992.0", "'abc'", "'abcxyz'", "_binary'a'", "'ß'", "'99999999'", "99999999", "'-99999999'",
    ];
    let (mut wrong, mut refused) = (Vec::new(), 0);
    for (name, ty, values) in columns {
        let key = if *ty == "TEXT" { "x(3)" } else { "x" };
        all(&mut c, &format!("CREATE TABLE {name} (id INT AUTO_INCREMENT PRIMARY KEY, x {ty}, pad INT, KEY k ({key}), KEY kd ({key} DESC, pad)); SET sql_mode = ''")).await;
        for v in values.iter().chain(values.iter()) {
            c.run(&format!("INSERT INTO {name} (x, pad) VALUES ({v}, 1)")).await;
        }
        let mut tests: Vec<String> = Vec::new();
        for k in constants {
            for op in ["=", "<", "<=", ">", ">=", "<>", "<=>"] {
                tests.push(format!("x {op} {k}"));
            }
            tests.push(format!("{k} < x"));
            tests.push(format!("x IN ({k}, 1, 'a')"));
            tests.push(format!("x IN ({k}, {k})"));
            tests.push(format!("x BETWEEN {k} AND 'b'"));
            tests.push(format!("x BETWEEN 0 AND {k}"));
            tests.push(format!("x NOT IN ({k})"));
            tests.push(format!("x = {k} OR x IS NULL"));
        }
        for t in tests {
            let ask = |hint: &str| format!("SELECT id FROM {name} {hint} WHERE {t}");
            let whole = sorted(&mut c, &ask("USE INDEX ()")).await;
            for hint in ["FORCE INDEX (k)", "FORCE INDEX (kd)"] {
                let by = sorted(&mut c, &ask(hint)).await;
                if by != whole && (by.iter().chain(&whole)).any(|l| l.starts_with("1525")) {
                    refused += 1;
                } else if by != whole {
                    let shown = c.run(&format!("SELECT GROUP_CONCAT(id, ':', IFNULL(x, 'NULL') SEPARATOR ' ') FROM {name}")).await;
                    wrong.push(format!("{ty}: WHERE {t}: {hint} finds {by:?}, the table {whole:?}   ({shown})"));
                }
            }
        }
        for q in ["MIN(x), MAX(x)", "COUNT(DISTINCT x)"] {
            let (by, whole) = (c.run(&format!("SELECT {q} FROM {name} FORCE INDEX (k)")).await, c.run(&format!("SELECT {q} FROM {name} USE INDEX ()")).await);
            if by.to_lowercase() != whole.to_lowercase() {
                wrong.push(format!("{ty}: {q}: {by} by the index, {whole} by the table"));
            }
        }
    }
    println!("{}\n{refused} questions are an error (1525) in one plan and none in the other", wrong.join("\n"));
    assert!(wrong.is_empty(), "{} answers differ, the first: {}", wrong.len(), wrong[0]);
}

/// Joined with a column of another type: a key is made of each value.
#[tokio::test(flavor = "multi_thread")]
async fn a6_a_join_by_an_index_is_the_join() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "SET sql_mode = ''; CREATE TABLE t (id INT PRIMARY KEY, dt DATETIME, d DECIMAL(10,4), p DECIMAL(6,2), r DOUBLE, KEY dt (dt), KEY d (d), KEY p (p), KEY r (r));
        INSERT INTO t VALUES (1, '2024-01-01 00:00:00', 0.3333, 1.00, 0), (2, '2024-01-01 00:00:01', 0.3334, 1.01, -0.0), (3, '2024-01-01 00:00:02', 1, 9.99, 1);
        CREATE TABLE s (str VARCHAR(30), n INT, w DOUBLE); INSERT INTO s VALUES ('2024-01-01 00:00:00.6', 1, 0), ('1.005', 0, -0.0), ('9.994', 0, 1)").await;
    let mut wrong = Vec::new();
    for (index, on) in [("dt", "t.dt > s.str"), ("dt", "t.dt < s.str"), ("dt", "t.dt = s.str"), ("p", "t.p = s.str"), ("p", "t.p < s.str"), ("p", "t.p >= s.str"), ("r", "t.r = s.w"), ("r", "t.r IN (SELECT w FROM s)")] {
        let ask = |h: &str| format!("SELECT STRAIGHT_JOIN s.str, t.id FROM s JOIN t {h} ON {on} ORDER BY 1, 2");
        let (by, whole) = (c.run(&ask(&format!("FORCE INDEX ({index})"))).await, c.run(&ask("USE INDEX ()")).await);
        if by != whole {
            wrong.push(format!("{on}: by the index {by:?}, without {whole:?}"));
        }
    }
    let avg = |h: &str| format!("SELECT STRAIGHT_JOIN t.id FROM (SELECT AVG(n) AS a FROM s) x JOIN t {h} ON t.d = x.a");
    let (by, whole) = (c.run(&avg("FORCE INDEX (d)")).await, c.run(&avg("USE INDEX ()")).await);
    if by != whole || by != "1" {
        wrong.push(format!("t.d = AVG(n) of 1, 0, 0: by the index {by:?}, without {whole:?}; MySQL's temporary table holds 0.3333, which is row 1's"));
    }
    println!("{}", wrong.join("\n"));
    assert!(wrong.is_empty(), "{} differ, the first: {}", wrong.len(), wrong[0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a7_what_mysql_answers() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    // Prints ours; what 8.4.13 said is in tests/rv_mysql.txt.
    for q in include_str!("rv_mysql.sql").split(";\n").map(str::trim).filter(|s| !s.is_empty()) {
        println!("{q}\n    {}", c.run(q).await.replace('\n', "\n    "));
    }
}

/// Rows of a temporary table that went before COMMIT are nobody's, and stay stored.
#[tokio::test(flavor = "multi_thread")]
async fn a8_a_dropped_temporary_table_leaves_no_rows() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "CREATE TABLE t (id INT PRIMARY KEY); INSERT INTO t VALUES (1)").await;
    let numbers = "WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 500) SELECT n FROM q";
    // One dropped after COMMIT, whose rows go, and one before it.
    all(&mut c, &format!("CREATE TEMPORARY TABLE y (id INT PRIMARY KEY); INSERT INTO y {numbers}; DROP TEMPORARY TABLE y")).await;
    all(&mut c, &format!("BEGIN; CREATE TEMPORARY TABLE x (id INT PRIMARY KEY); INSERT INTO x {numbers}; DROP TEMPORARY TABLE x; COMMIT")).await;
    c.0.end().await;
    // Only now: opening it again takes it from the engine that has it.
    s.engine.close().await.unwrap();
    let db = s.store.open("mysql/my-test").await.unwrap();
    let tx = db.begin(kv_store::TxOptions::default()).unwrap();
    // Rows and entries of tables: their keys begin with 16.
    let mut rows = tx.scan(kv_store::KeyRange::new(vec![16u8], vec![17u8]), kv_store::ScanOptions::default()).unwrap();
    let mut n = 0;
    loop {
        let b = rows.next_batch().await.unwrap();
        if b.is_empty() {
            break;
        }
        n += b.len();
    }
    assert_eq!(n, 1, "keys of rows stored: t has one row, and no other table is left");
}

/// Numbers that are equal are one value of JSON, for DISTINCT, groups and joins.
#[tokio::test(flavor = "multi_thread")]
async fn a11_equal_numbers_in_json_are_one() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "CREATE TABLE a (j JSON); CREATE TABLE b (j JSON); INSERT INTO a VALUES ('1'), ('[2]'); INSERT INTO b VALUES ('1.0'), ('[2.0]')").await;
    let joined = c.run("SELECT COUNT(*) FROM a JOIN b ON a.j = b.j").await;
    let compared = c.run("SELECT SUM(a.j = b.j) FROM a, b").await;
    let distinct = c.run("SELECT COUNT(DISTINCT j) FROM (SELECT j FROM a UNION ALL SELECT j FROM b) x").await;
    println!("joined {joined}, compared {compared}, distinct {distinct}");
    assert!(joined == compared && distinct == "2", "the join finds {joined} pairs, the comparison {compared}; {distinct} distinct values of 2");
}

/// Definitions read without their names' locks (LOCK TABLES, and a parent's ALTER looking at its children) beside
/// ALTERs that give the table another id.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a10_no_old_definition_comes_back() {
    let s = Arc::new(Server::start().await);
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "CREATE TABLE t (id INT PRIMARY KEY, a INT, b INT, d INT, e INT, KEY (a), KEY (b), KEY (d), KEY (e), KEY (a, b), KEY (b, d), KEY (d, e));
        INSERT INTO t WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 900) SELECT n, n, n, n, n FROM q").await;
    let over = Arc::new(AtomicBool::new(false));
    let mut readers = Vec::new();
    for _ in 0..3 {
        let (s, o) = (s.clone(), over.clone());
        readers.push(tokio::spawn(async move {
            let mut c = s.connect(Some("test")).await;
            while !o.load(Ordering::Relaxed) {
                c.run("LOCK TABLES t READ").await;
                c.run("UNLOCK TABLES").await;
            }
        }));
    }
    let began = std::time::Instant::now();
    let (mut n, mut bad) = (0, None);
    while bad.is_none() && began.elapsed().as_secs() < 40 {
        n += 1;
        c.run(if n % 2 == 0 { "ALTER TABLE t MODIFY e INT" } else { "ALTER TABLE t MODIFY e BIGINT" }).await;
        let found = c.run("SELECT COUNT(*) FROM t").await;
        bad = (found != "900").then_some(found);
    }
    over.store(true, Ordering::Relaxed);
    for r in readers {
        r.await.unwrap();
    }
    assert_eq!(bad, None, "rows of 900 after {n} ALTERs");
}

/// The hour that a clock goes through twice.
#[tokio::test(flavor = "multi_thread")]
async fn a5_a_local_time_that_was_twice() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "CREATE TABLE t (id INT PRIMARY KEY, ts TIMESTAMP NULL, KEY ts (ts)); SET time_zone = '+00:00'; INSERT INTO t VALUES (1, '2024-11-03 05:10:00'), (2, '2024-11-03 05:40:00'), (3, '2024-11-03 06:10:00'), (4, '2024-11-03 06:40:00')").await;
    let set = c.run("SET time_zone = 'America/New_York'").await;
    println!("{set}");
    let mut wrong = Vec::new();
    for on in ["ts >= '2024-11-03 01:30:00'", "ts < '2024-11-03 01:30:00'", "ts = '2024-11-03 01:40:00'"] {
        let (by, whole) = (sorted(&mut c, &format!("SELECT id FROM t FORCE INDEX (ts) WHERE {on}")).await, sorted(&mut c, &format!("SELECT id FROM t USE INDEX () WHERE {on}")).await);
        if by != whole {
            wrong.push(format!("{on}: the index finds {by:?}, the table {whole:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// As in rolld: an engine opens only where the allocator counts.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);
