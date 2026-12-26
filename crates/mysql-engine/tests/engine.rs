//! What the engine keeps and how its parts meet: transactions, restarts, sleeping, plans against
//! each other. Whether single answers are the real server's is `compat`'s.

mod support;

use mysql_engine::{Access, Awake};
use support::Server;

#[tokio::test]
async fn rows_are_there_after_the_database_was_unloaded() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    assert_eq!(c.run("CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, n VARCHAR(20) NOT NULL, KEY (n))").await, "ok 0");
    assert_eq!(c.run("INSERT INTO t (n) VALUES ('b'), ('A'), ('c')").await, "ok 3 id 1");
    assert_eq!(c.run("UPDATE t SET n = 'z' WHERE id = 1; DELETE FROM t WHERE n = 'C'").await, "ok 1\nok 1");
    c.0.end().await;
    let s = s.restart().await;
    let mut c = s.connect(Some("test")).await;
    assert_eq!(c.run("SELECT * FROM t ORDER BY n").await, "2|A\n1|z");
    // The counter goes on: 3 was used, and is gone.
    assert_eq!(c.run("INSERT INTO t (n) VALUES ('d')").await, "ok 1 id 4");
}

#[tokio::test]
async fn a_failed_statement_leaves_nothing_and_its_transaction_goes_on() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, u INT, UNIQUE (u))").await;
    c.run("BEGIN; INSERT INTO t VALUES (1, 10)").await;
    assert_eq!(c.run("INSERT INTO t VALUES (2, 20), (3, 10)").await, "1062 Duplicate entry '10' for key 't.u'");
    assert_eq!(c.run("SAVEPOINT a; INSERT INTO t VALUES (4, 40); ROLLBACK TO a; COMMIT").await, "ok 0\nok 1\nok 0\nok 0");
    assert_eq!(c.run("SELECT * FROM t").await, "1|10");
    // The entry of the row that failed is gone from the index too.
    assert_eq!(c.run("INSERT INTO t VALUES (2, 20)").await, "ok 1");
}

#[tokio::test]
async fn sessions_see_commits_as_their_isolation_says() {
    let s = Server::start().await;
    let (mut a, mut b) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
    a.run("CREATE TABLE t (id INT PRIMARY KEY, n INT); INSERT INTO t VALUES (1, 1)").await;
    assert_eq!(a.run("BEGIN; SELECT n FROM t").await, "ok 0\n1");
    b.run("UPDATE t SET n = 2").await;
    assert_eq!(a.run("SELECT n FROM t").await, "1");
    assert_eq!(a.run("SELECT n FROM t FOR UPDATE").await, "2");
    assert_eq!(a.run("COMMIT; SELECT n FROM t").await, "ok 0\n2");
    assert_eq!(a.run("SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED; BEGIN; SELECT n FROM t").await, "ok 0\nok 0\n2");
    b.run("UPDATE t SET n = 3").await;
    assert_eq!(a.run("SELECT n FROM t").await, "3");
}

#[tokio::test]
async fn a_table_in_use_is_not_dropped_under_its_reader() {
    let s = Server::start().await;
    let (mut a, mut b) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
    a.run("CREATE TABLE t (id INT PRIMARY KEY); BEGIN; SELECT * FROM t").await;
    assert_eq!(b.run("SET lock_wait_timeout = 1; DROP TABLE t").await, "ok 0\n1205 Lock wait timeout exceeded; try restarting transaction");
    a.run("COMMIT").await;
    assert_eq!(b.run("DROP TABLE t; SELECT * FROM t").await, "ok 0\n1146 Table 'test.t' doesn't exist");
}

#[tokio::test]
async fn a_session_sleeps_and_wakes_as_it_was() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY); SET @a = 'x', sql_mode = 'ANSI_QUOTES'").await;
    let p = c.0.prepare(b"SELECT id, ? FROM t").await.unwrap();
    c.run("BEGIN").await;
    let (why, session) = *c.0.sleep().err().unwrap();
    assert_eq!(why, Awake::Transaction);
    c.0 = session;
    c.run("COMMIT; INSERT INTO t VALUES (7)").await;
    let asleep = c.0.sleep().ok().unwrap();
    assert!(asleep.size() < 16 << 10);
    let bytes = serde_json::to_vec(&asleep).unwrap();
    let s = s.restart().await;
    let mut c = support::Client(s.engine.wake(serde_json::from_slice(&bytes).unwrap(), Access::Full).await.unwrap());
    assert_eq!(c.run("SELECT @a, DATABASE(), @@sql_mode").await, "x|test|ANSI_QUOTES");
    let mut out = support::Text::default();
    let param = mysql_engine::Param { value: mysql_types::Value::Int(5), ty: mysql_types::Type::int(mysql_types::Kind::BigInt, false) };
    c.0.execute_prepared(p.id, vec![param], &mut out).await.unwrap();
    assert_eq!(out.lines, ["7|5"]);
}

#[tokio::test]
async fn a_reader_only_reads() {
    let s = Server::start().await;
    s.connect(Some("test")).await.run("CREATE TABLE t (id INT PRIMARY KEY); INSERT INTO t VALUES (1)").await;
    let mut c = s.connect_as(Some("test"), Access::ReadOnly).await;
    assert_eq!(c.run("SELECT * FROM t").await, "1");
    for sql in ["INSERT INTO t VALUES (2)", "UPDATE t SET id = 3", "DELETE FROM t", "DROP TABLE t", "CREATE DATABASE x", "SELECT * FROM t FOR UPDATE"] {
        assert!(c.run(sql).await.starts_with("1142 "), "{sql}");
    }
}

/// The same question by every index, by none, joined by loops and by hashing: one answer.
#[tokio::test]
async fn every_plan_gives_the_same_rows() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, a INT, b VARCHAR(10), c TINYINT UNSIGNED, KEY ab (a, b DESC), KEY b (b(2)), KEY ca (c DESC, a))").await;
    c.run("CREATE TABLE p (id INT, a INT, b VARCHAR(10), c TINYINT UNSIGNED)").await;
    // A small linear congruence: the same rows every time.
    let mut x: u64 = 7;
    let mut next = |n: u64| {
        x = (x * 1_103_515_245 + 12_345) % (1 << 31);
        (x >> 8) % n
    };
    let mut rows = Vec::new();
    for id in 0..300 {
        let a = if next(8) == 0 { "NULL".into() } else { next(12).to_string() };
        let b = if next(9) == 0 { "NULL".into() } else { format!("'{}'", ["aa", "AA", "ab", "abc", "b", "ba ", "é", ""][next(8) as usize]) };
        rows.push(format!("({id}, {a}, {b}, {})", next(256)));
    }
    for t in ["t", "p"] {
        assert_eq!(c.run(&format!("INSERT INTO {t} VALUES {}", rows.join(","))).await, "ok 300");
    }
    for on in [
        "a = 3", "a > 3", "a >= 3 AND a < 7", "a IN (1, 1, 5, NULL)", "a IS NULL", "a <=> NULL", "a <=> 4", "a = 3 AND b = 'AB'", "a = 3 AND b > 'aa'",
        "a = 3 AND b <= 'ab'", "b = 'aa'", "b > 'ab'", "b LIKE 'a%'", "b < 'abc'", "c > 250", "c < 300", "c > 300", "c = 300", "c = -1", "c >= -1", "c = 7.5",
        "id = 5", "id IN (5, 6, 6)", "id > 290", "id < 0", "id = '12'", "a = 3 OR b = 'b'", "NOT a = 3", "a BETWEEN 2 AND 4", "a = 2 AND a = 3", "c BETWEEN 10 AND 20 AND a = 1",
        "a > (SELECT AVG(a) FROM p)", "a IN (SELECT a FROM p WHERE c > 240)", "EXISTS (SELECT 1 FROM t x WHERE x.a = t.a AND x.id > t.id + 250)",
    ] {
        let plain = c.run(&format!("SELECT id, a, b, c FROM p t WHERE {on} ORDER BY id")).await;
        assert!(!plain.starts_with("1") || plain.contains('|') || plain.is_empty(), "{on}: {plain}");
        for hint in ["", "IGNORE INDEX (ab, b, ca)", "FORCE INDEX (ab)", "FORCE INDEX (b)", "FORCE INDEX (ca)", "FORCE INDEX (PRIMARY)"] {
            assert_eq!(c.run(&format!("SELECT id, a, b, c FROM t {hint} WHERE {on} ORDER BY id")).await, plain, "{on} {hint}");
        }
    }
    for join in ["x.a = y.a", "x.b = y.b", "x.a <=> y.a AND x.c > y.c", "x.a = y.a AND x.b = y.b", "x.c = y.id"] {
        for kind in ["JOIN", "LEFT JOIN", "RIGHT JOIN"] {
            let q = |l: &str, r: &str| format!("SELECT COUNT(*), SUM(x.id), SUM(y.id), COUNT(x.b) FROM {l} x {kind} {r} y ON {join} AND y.id < 100 WHERE COALESCE(x.id, 0) < 80");
            let plain = c.run(&q("p", "p")).await;
            for (l, r) in [("t", "p"), ("p", "t"), ("t", "t")] {
                assert_eq!(c.run(&q(l, r)).await, plain, "{kind} {join} {l} {r}");
            }
        }
    }
    for by in ["a, b DESC", "a DESC, b", "b", "c DESC, a", "c, a DESC", "id DESC"] {
        let q = |t: &str| format!("SELECT a, b, c FROM {t} ORDER BY {by}, id LIMIT 40");
        assert_eq!(c.run(&q("t")).await, c.run(&q("p")).await, "{by}");
    }
}
