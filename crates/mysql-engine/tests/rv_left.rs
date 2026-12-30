//! Review rv-engine: what a statement kept is given back when it has ended, however it ended, though its connection stays and does nothing.
//!
//! `cargo test --profile fleet -p mysql-engine --test rv_left -- --nocapture`
#![cfg(not(debug_assertions))]

mod support;

use std::time::Duration;
use support::Server;

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_stays_of_a_statement_that_has_ended() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    for q in ["SET cte_max_recursion_depth = 1000000", "CREATE TABLE t (id INT PRIMARY KEY, g INT, s VARCHAR(40), n INT)", "INSERT INTO t WITH RECURSIVE q AS (SELECT 1 n UNION ALL SELECT n + 1 FROM q WHERE n < 60000) SELECT n, n % 20000, CONCAT('some text ', n), n % 7 FROM q",
        "CREATE TABLE into_it (s VARCHAR(40), n INT)", "CREATE FUNCTION f(x INT) RETURNS INT READS SQL DATA RETURN (SELECT COUNT(DISTINCT s) + x FROM t)",
        "CREATE PROCEDURE p() BEGIN DECLARE a VARCHAR(40); DECLARE c CURSOR FOR SELECT DISTINCT s FROM t; OPEN c; FETCH c INTO a; END", "CREATE PROCEDURE e() BEGIN DECLARE a INT; DECLARE EXIT HANDLER FOR SQLEXCEPTION SELECT 'caught'; SELECT DISTINCT s FROM t ORDER BY 1 LIMIT 1; SELECT (SELECT s FROM t) INTO a; END"] {
        let said = c.run(q).await;
        assert!(said.is_empty() || said.starts_with("ok"), "{q}: {said}");
    }
    let mut wrong = Vec::new();
    for q in [
        "SELECT COUNT(*) FROM (SELECT DISTINCT s FROM t) x", "SELECT DISTINCT s FROM t LIMIT 1", "SELECT s, COUNT(*) FROM t GROUP BY s LIMIT 1", "SELECT g, COUNT(DISTINCT s) FROM t GROUP BY g ORDER BY 2 LIMIT 1", "SELECT COUNT(*) FROM t a JOIN t b ON a.s = b.s", "SELECT a.s FROM t a JOIN t b ON a.s = b.s LIMIT 1",
        "SELECT COUNT(*) FROM t WHERE s IN (SELECT s FROM t WHERE n = 1)", "SELECT COUNT(*) FROM (SELECT s FROM t EXCEPT SELECT s FROM t WHERE n = 1) x", "SELECT s FROM t UNION SELECT s FROM t LIMIT 1", "SELECT MAX(r) FROM (SELECT ROW_NUMBER() OVER (ORDER BY s) r FROM t) x", "WITH RECURSIVE q AS (SELECT id n FROM t UNION SELECT n + 100000 FROM q WHERE n < 100000) SELECT COUNT(*) FROM q",
        "CREATE TABLE m SELECT DISTINCT s FROM t", "DROP TABLE m", "CREATE TABLE m SELECT a.s FROM t a JOIN t b ON a.s = b.s LIMIT 5", "DROP TABLE m", "CREATE TABLE m SELECT s, COUNT(*) n FROM t GROUP BY s", "DROP TABLE m", "CREATE TEMPORARY TABLE m SELECT s FROM t UNION SELECT s FROM t", "DROP TEMPORARY TABLE m", "CREATE TABLE m (x INT NOT NULL) SELECT NULLIF(COUNT(*), 1) x FROM t GROUP BY s",
        "CREATE TABLE IF NOT EXISTS m SELECT MAX(r) FROM (SELECT ROW_NUMBER() OVER (ORDER BY s) r FROM t) x", "DROP TABLE IF EXISTS m",
        "INSERT INTO into_it SELECT DISTINCT s, 1 FROM t", "REPLACE INTO into_it SELECT s, COUNT(*) FROM t GROUP BY s LIMIT 1", "UPDATE t SET n = 1 WHERE s IN (SELECT s FROM into_it)", "DELETE FROM into_it WHERE s IN (SELECT DISTINCT s FROM t)", "SET @x = (SELECT COUNT(DISTINCT s) FROM t)", "DO (SELECT COUNT(DISTINCT s) FROM t)", "SELECT COUNT(DISTINCT s) FROM t INTO @x", "SELECT f(1)", "CALL p()", "CALL e()",
        "SELECT (SELECT DISTINCT s FROM t)", "INSERT INTO into_it SELECT s, 'x' FROM t GROUP BY s", "EXPLAIN ANALYZE SELECT COUNT(DISTINCT s) FROM t", "PREPARE k FROM 'CREATE TABLE m SELECT DISTINCT s FROM t'", "EXECUTE k", "DROP TABLE m", "CREATE VIEW v AS SELECT DISTINCT s FROM t", "SELECT COUNT(*) FROM v", "CREATE TABLE m SELECT * FROM v", "SELECT /*+ MAX_EXECUTION_TIME(20) */ COUNT(*) FROM (SELECT DISTINCT s FROM t) x",
    ] {
        let said = c.run(q).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        let (memory, disk) = s.work.used();
        println!("{:>9} bytes, {disk} on disk: {q}: {}", memory, said.lines().next().unwrap_or("").chars().take(60).collect::<String>());
        if memory > 1 << 20 || disk > 0 { wrong.push(format!("{memory} bytes and {disk} on disk stay of: {q}")); }
    }
    // A connection that goes in the middle, and one that goes after a statement that left something.
    for (q, ms) in [("SELECT COUNT(*) FROM (SELECT DISTINCT CONCAT(a.s, b.n) FROM t a JOIN t b ON b.id < 40) x", 700), ("CREATE TABLE gone SELECT DISTINCT CONCAT(a.s, b.n) c FROM t a JOIN t b ON b.id < 40", 700), ("CALL p()", 2_000), ("CREATE TABLE after SELECT DISTINCT s FROM t", 4_000)] {
        let mut other = s.connect(Some("test")).await;
        drop(tokio::time::timeout(Duration::from_millis(ms), other.run(q)).await);
        drop(other);
        tokio::time::sleep(Duration::from_millis(500)).await;
        c.run("SELECT 1").await;
        let used = s.work.used();
        println!("{used:?} after its connection went: {q}");
        if used.0 > 1 << 20 || used.1 > 0 { wrong.push(format!("{used:?} stay of a connection that went: {q}")); }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
