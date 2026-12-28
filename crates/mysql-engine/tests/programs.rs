//! Stored programs and views where one server's answers don't say it: what stays when a database is
//! unloaded, what ends an endless program, and what one may not do. Their answers are `compat`'s
//! (`ddl/triggers`, `ddl/routines`, `ddl/handlers`, `ddl/views_write`).

mod support;

use mysql_engine::{Access, Param};
use mysql_types::{Collation, Kind, Type, Value};
use std::time::Duration;
use support::Server;

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

#[tokio::test]
async fn a_program_means_what_it_meant_when_it_was_made() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (a INT, b VARCHAR(20))").await;
    c.run("SET sql_mode = 'ANSI_QUOTES,PIPES_AS_CONCAT'").await;
    assert_eq!(c.run("CREATE TRIGGER g BEFORE INSERT ON t FOR EACH ROW SET NEW.b = NEW.\"a\" || '-x'").await, "ok 0");
    assert_eq!(c.run("CREATE PROCEDURE p() SELECT 1 || 2, @@sql_mode").await, "ok 0");
    assert_eq!(c.run("CREATE FUNCTION f(n INT) RETURNS VARCHAR(9) RETURN n || '!'").await, "ok 0");
    assert_eq!(c.run("CREATE VIEW v AS SELECT \"a\" || '?' AS q FROM t").await, "ok 0");
    c.0.end().await;
    let s = s.restart().await;
    // Another session, with other settings, from another database.
    let mut c = s.connect(None).await;
    c.run("CREATE DATABASE other; USE other; SET sql_mode = ''").await;
    assert_eq!(c.run("INSERT INTO test.t (a) VALUES (7)").await, "ok 1");
    assert_eq!(c.run("SELECT b, test.f(a), (SELECT q FROM test.v) FROM test.t").await, "7-x|7!|7?");
    assert_eq!(c.run("CALL test.p(); SELECT @@sql_mode, DATABASE()").await, "12|PIPES_AS_CONCAT,ANSI_QUOTES\nok 0\n|other");
}

#[tokio::test]
async fn an_endless_program_ends_when_it_is_killed() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    let endless = "BEGIN DECLARE CONTINUE HANDLER FOR SQLEXCEPTION BEGIN END; LOOP SET @n = 1; END LOOP; END";
    c.run(&format!("CREATE PROCEDURE p() {endless}; CREATE FUNCTION f() RETURNS INT {}", endless.replace("LOOP; END", "LOOP; RETURN 1; END"))).await;
    for call in ["CALL p()", "SELECT f()"] {
        let killer = c.0.killer();
        let ends = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            killer.kill_query();
        });
        let out = tokio::time::timeout(Duration::from_secs(20), c.run(call)).await.expect("it ends");
        assert_eq!(out, "1317 Query execution was interrupted", "{call}");
        ends.await.unwrap();
    }
    // The session goes on as if nothing had been.
    assert_eq!(c.run("SELECT DATABASE(), 1").await, "test|1");
}

#[tokio::test]
async fn programs_as_deep_in_each_other_as_they_may_be_have_room() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE PROCEDURE p(n INT, OUT m INT) BEGIN SET m = 0; IF n > 0 THEN CALL p(n - 1, m); SET m = m + 1; END IF; END").await;
    c.run("SET max_sp_recursion_depth = 255").await;
    assert_eq!(c.run("CALL p(255, @m); SELECT @m").await, "ok 0\n255");
    assert_eq!(c.run("CALL p(256, @m)").await, "1456 Recursive limit 255 (as set by the max_sp_recursion_depth variable) was exceeded for routine p");
    // Each table's trigger writes the next one.
    for n in 0..60 {
        c.run(&format!("CREATE TABLE t{n} (a INT)")).await;
    }
    for n in 0..59 {
        assert_eq!(c.run(&format!("CREATE TRIGGER g{n} AFTER INSERT ON t{n} FOR EACH ROW INSERT INTO t{} VALUES (NEW.a + 1)", n + 1)).await, "ok 0");
    }
    assert_eq!(c.run("INSERT INTO t0 VALUES (1); SELECT a FROM t59").await, "ok 1\n60");
}

#[tokio::test]
async fn a_program_is_part_of_the_statement_that_runs_it() {
    let s = Server::start().await;
    let (mut a, mut b) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
    a.run("CREATE TABLE t (a INT); CREATE TABLE l (a INT)").await;
    a.run("CREATE TRIGGER g AFTER INSERT ON t FOR EACH ROW INSERT INTO l VALUES (NEW.a)").await;
    a.run("CREATE FUNCTION f(n INT) RETURNS INT BEGIN INSERT INTO l VALUES (n); RETURN n; END").await;
    a.run("CREATE PROCEDURE ends() COMMIT; CREATE FUNCTION h() RETURNS INT BEGIN CALL ends(); RETURN 1; END").await;
    assert_eq!(a.run("BEGIN; INSERT INTO t VALUES (1), (2); SELECT f(3); SELECT COUNT(*) FROM l").await, "ok 0\nok 2\n3\n3");
    // Nothing of it is anybody else's before the transaction is over, and nothing is left after.
    assert_eq!(b.run("SELECT COUNT(*) FROM l").await, "0");
    assert_eq!(a.run("SELECT h()").await, "1422 Explicit or implicit commit is not allowed in stored function or trigger.");
    assert_eq!(a.run("ROLLBACK; SELECT COUNT(*) FROM l").await, "ok 0\n0");
    assert_eq!(a.run("SELECT f(4); SELECT a FROM l").await, "4\n4");
    // What a user may only read is not written through a program either.
    let mut r = s.connect_as(Some("test"), Access::ReadOnly).await;
    assert!(r.run("SELECT f(5)").await.starts_with("1370 "));
    a.run("CREATE VIEW w AS SELECT f(6) AS x").await;
    assert!(r.run("SELECT x FROM w").await.starts_with("1142 "));
    assert!(r.run("CALL ends()").await.starts_with("1370 "));
    assert_eq!(a.run("SELECT a FROM l").await, "4");
}

#[tokio::test]
async fn what_an_expression_does_beside_a_function_is_done_once() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    for sql in ["CREATE TABLE seen (n INT)", "CREATE FUNCTION add1(n INT) RETURNS INT DETERMINISTIC RETURN n + 1", "CREATE FUNCTION times10(n INT) RETURNS INT DETERMINISTIC RETURN n * 10"] {
        assert_eq!(c.run(sql).await, "ok 0");
    }
    assert_eq!(c.run("CREATE FUNCTION saw(x INT) RETURNS INT DETERMINISTIC BEGIN INSERT INTO seen VALUES (x); RETURN @a; END").await, "ok 0");
    assert_eq!(c.run("SELECT add1(times10(add1(1))), times10(add1(1)) + add1(times10(1))").await, "21|31");
    // Assigned once, and seen by the function that is called after it; read before it, it is as it was.
    assert_eq!(c.run("SET @a = 1").await, "ok 0");
    assert_eq!(c.run("SELECT @a + 0 * (@a := @a + 1) + 100 * saw(@a) + 0 * saw(7)").await, "201");
    assert_eq!(c.run("SELECT @a, (SELECT GROUP_CONCAT(n) FROM seen)").await, "2|2,7");
    assert_eq!(c.run("SELECT @b := add1(@b := times10(2)), @b").await, "21|21");
}

#[tokio::test]
async fn an_enabled_event_is_refused_and_says_why() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    let refused = c.run("CREATE EVENT e ON SCHEDULE EVERY 1 HOUR DO SELECT 1").await;
    assert!(refused.starts_with("1235 ") && refused.contains("sleeps"), "{refused}");
    assert_eq!(c.run("CREATE EVENT e ON SCHEDULE EVERY 1 HOUR DISABLE DO SELECT 1").await, "ok 0");
    assert!(c.run("ALTER EVENT e ENABLE").await.starts_with("1235 "));
    // A dump's, as SHOW CREATE EVENT wrote it: the rest of the dump is to go on.
    assert_eq!(c.run("CREATE DEFINER=`root`@`%` EVENT d ON SCHEDULE EVERY 1 DAY STARTS '2024-01-01 00:00:00' ON COMPLETION NOT PRESERVE ENABLE DO SELECT 1; DROP EVENT d").await, "ok 0\nok 0");
    assert_eq!(c.run("SELECT EVENT_NAME, STATUS, INTERVAL_VALUE, INTERVAL_FIELD FROM information_schema.EVENTS").await, "e|DISABLED|1|HOUR");
}

#[tokio::test]
async fn a_prepared_calls_out_parameters_are_a_row_of_their_own() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    assert_eq!(c.run("CREATE PROCEDURE p(IN a INT, OUT b DECIMAL(5,2), INOUT c VARCHAR(20)) BEGIN SET b = a / 2; SET c = CONCAT(c, 'x'); SELECT a; END").await, "ok 0");
    let p = c.0.prepare(b"CALL p(?, ?, ?)").await.unwrap();
    let int = |n| Param { value: Value::Int(n), ty: Type::int(Kind::BigInt, false) };
    let text = Param { value: Value::str("c"), ty: Type::varchar(1, Collation::DEFAULT) };
    let mut out = support::Text::default();
    c.0.execute_prepared(p.id, vec![int(3), int(0), text], &mut out).await.unwrap();
    assert_eq!(out.lines, ["3", "1.50|cx", "ok 0"]);
}

/// Definitions change while others use them: nobody waits for ever, nobody meets half a definition, and no
/// row is lost.
#[tokio::test(flavor = "multi_thread")]
async fn definitions_change_under_those_who_use_them() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    for sql in [
        "CREATE TABLE t (a INT, b INT)", "CREATE VIEW v AS SELECT a, 0 AS n FROM t", "CREATE FUNCTION f() RETURNS INT DETERMINISTIC RETURN 0",
        "CREATE TABLE p (a INT, b INT, KEY (b)) PARTITION BY RANGE (a) (PARTITION p0 VALUES LESS THAN (1000))",
    ] {
        assert_eq!(c.run(sql).await, "ok 0", "{sql}");
    }
    // What each does in a turn, and the errors that are right for it.
    let work: [(&str, &[&str]); 8] = [
        ("CREATE OR REPLACE VIEW v AS SELECT a, # AS n FROM t", &[]),
        ("DROP TRIGGER IF EXISTS g; CREATE TRIGGER g BEFORE INSERT ON t FOR EACH ROW SET NEW.b = f() + #", &[]),
        ("DROP FUNCTION IF EXISTS f; CREATE FUNCTION f() RETURNS INT DETERMINISTIC RETURN #", &[]),
        ("ALTER TABLE t ADD COLUMN c INT DEFAULT #; ALTER TABLE t DROP COLUMN c", &[]),
        ("INSERT INTO t (a) VALUES (#)", &["1305", "1213"]),
        ("SELECT f(), (SELECT COUNT(*) FROM v)", &["1305", "1213", "1356"]),
        ("ALTER TABLE p ADD PARTITION (PARTITION q VALUES LESS THAN (2000)); ALTER TABLE p DROP PARTITION q", &[]),
        ("INSERT INTO p VALUES (#, 1); SELECT COUNT(*) FROM p WHERE b = 1 AND a < 2000", &["1213"]),
    ];
    let tasks = work.map(|(sql, fine)| {
        let mut c = Box::pin(s.connect(Some("test")));
        async move {
            let mut c = c.as_mut().await;
            let mut done = 0;
            for n in 0..40 {
                let out = c.run(&sql.replace('#', &n.to_string())).await;
                for line in out.lines() {
                    let code = line.split(' ').next().filter(|c| c.len() == 4 && line.contains(' ') && c.parse::<u16>().is_ok());
                    assert!(code.is_none_or(|c| fine.contains(&c)), "{sql}: {out}");
                    done += (line == "ok 1") as u64;
                }
            }
            done
        }
    });
    let done = tokio::time::timeout(Duration::from_secs(60), futures::future::join_all(tasks)).await.expect("they all end");
    assert_eq!(c.run("SELECT COUNT(*) FROM t").await, done[4].to_string());
    assert_eq!(c.run("SELECT COUNT(*) FROM p WHERE b = 1").await, done[7].to_string());
}
