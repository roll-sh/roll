//! What the engine keeps and how its parts meet: transactions, restarts, sleeping, plans against
//! each other. Whether single answers are the real server's is `compat`'s.

mod support;

use mysql_engine::{Access, Awake, Param};
use mysql_types::{Kind, Type, Value};
use support::Server;

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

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

/// Another's commit after the snapshot, and then a change of one's own: the index of the snapshot has an
/// entry for the row as it was, and must not give the row twice.
#[tokio::test]
async fn a_changed_row_is_read_once_by_every_index() {
    let s = Server::start().await;
    let (mut a, mut b) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
    a.run("CREATE TABLE t (id INT PRIMARY KEY, v INT, w INT, KEY (v), KEY (w, v)); INSERT INTO t VALUES (1, 10, 0), (2, 20, 0), (3, 30, 0)").await;
    assert_eq!(a.run("BEGIN; SELECT v FROM t WHERE id = 1").await, "ok 0\n10");
    b.run("UPDATE t SET v = 11 WHERE id = 1; DELETE FROM t WHERE id = 3").await;
    assert_eq!(a.run("UPDATE t SET v = v + 1 WHERE id = 1; DELETE FROM t WHERE id = 2").await, "ok 1\nok 1");
    for index in ["PRIMARY", "v", "w"] {
        assert_eq!(a.run(&format!("SELECT id, v FROM t FORCE INDEX ({index}) ORDER BY id")).await, "1|12\n3|30", "{index}");
        assert_eq!(a.run(&format!("SELECT * FROM t FORCE INDEX ({index}) WHERE v < 25 AND w = 0")).await, "1|12|0", "{index}");
    }
}

#[tokio::test]
async fn temporary_tables_are_one_sessions() {
    let s = Server::start().await;
    let (mut a, mut b) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
    a.run("CREATE TABLE t (id INT PRIMARY KEY, n INT); INSERT INTO t VALUES (1, 1)").await;
    // Within a transaction, whose rows it is made of and which goes on.
    assert_eq!(a.run("BEGIN; INSERT INTO t VALUES (2, 2); CREATE TEMPORARY TABLE t (KEY (n)) SELECT id, n * 10 AS n FROM t").await, "ok 0\nok 1\nok 2");
    assert_eq!(a.run("SELECT * FROM t WHERE n > 0; ROLLBACK").await, "1|10\n2|20\nok 0");
    assert_eq!(a.run("INSERT INTO t VALUES (7, 70); SELECT * FROM t").await, "ok 1\n7|70");
    assert_eq!(b.run("SELECT * FROM t; SHOW TABLES").await, "1|1\nt");
    let (why, session) = *a.0.sleep().err().unwrap();
    assert_eq!(why, Awake::TemporaryTable);
    a.0 = session;
    assert_eq!(a.run("DROP TEMPORARY TABLE t; SELECT * FROM t; DROP TEMPORARY TABLE t").await, "ok 0\n1|1\n1051 Unknown table 'test.t'");
    a.run("CREATE TEMPORARY TABLE x (id INT AUTO_INCREMENT PRIMARY KEY); INSERT INTO x VALUES (), ()").await;
    a.0.reset().await.unwrap();
    assert_eq!(a.run("SELECT * FROM x").await, "1146 Table 'test.x' doesn't exist");
}

#[tokio::test]
async fn a_snapshot_never_sees_a_copied_table_as_empty() {
    let s = Server::start().await;
    let (mut a, mut b) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
    a.run("CREATE TABLE t (id INT PRIMARY KEY, n INT); INSERT INTO t VALUES (1, 1); CREATE TABLE u (id INT PRIMARY KEY)").await;
    assert_eq!(a.run("BEGIN; SELECT * FROM u").await, "ok 0");
    b.run("ALTER TABLE t MODIFY n BIGINT").await;
    assert_eq!(a.run("SELECT * FROM t").await, "1412 Table definition has changed, please retry transaction");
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
    c.run("BEGIN; SELECT * FROM t").await;
    let (why, session) = *c.0.sleep().err().unwrap();
    assert_eq!(why, Awake::Transaction);
    c.0 = session;
    c.run("COMMIT; INSERT INTO t VALUES (7)").await;
    let asleep = c.0.sleep().ok().unwrap();
    assert!(asleep.size() < 16 << 10);
    let bytes = serde_json::to_vec(&asleep).unwrap();
    let s = s.restart().await;
    let mut c = support::Client(s.engine.wake(serde_json::from_slice(&bytes).unwrap(), Access::Full).await.unwrap());
    assert_eq!(c.run("SELECT @a, @@sql_mode").await, "x|ANSI_QUOTES");
    assert_eq!(c.0.database(), Some("test"));
    let mut out = support::Text::default();
    let param = mysql_engine::Param { value: mysql_types::Value::Int(5), ty: mysql_types::Type::int(mysql_types::Kind::BigInt, false) };
    c.0.execute_prepared(p.id, vec![param], &mut out).await.unwrap();
    assert_eq!(out.lines, ["7|5"]);
}

/// What a variable has that a statement gives a value and reads is stored for a few shapes only. Of any other MySQL's own answer hangs on
/// its plan: a DELETE would take other rows.
#[tokio::test]
async fn only_what_numbers_one_table_stores_what_a_variable_has() {
    let s = Server::start().await;
    let mut a = s.connect(Some("test")).await;
    a.run("CREATE TABLE t (id INT PRIMARY KEY, g INT, x INT); INSERT INTO t VALUES (1, 1, 5), (2, 1, 6), (3, 2, 7); CREATE TABLE w (id INT, a INT, b INT); CREATE VIEW v AS SELECT * FROM t; CREATE TABLE k (id INT PRIMARY KEY, g INT, KEY (g)); INSERT INTO k VALUES (1, 2), (2, 1); CREATE TABLE h (id INT PRIMARY KEY) PARTITION BY HASH (id) PARTITIONS 3; SET @n = 0, @l = 0, @p = NULL").await;
    for q in [
        // In conditions, groups, windows, an order, and what is sorted by it.
        "SELECT id, @n := @n + 1, 0 FROM t WHERE @n < 2", "SELECT id, @n, 0 FROM t WHERE (@n := @n + 1) < 3", "SELECT id, @n := @n + 1 AS r, 0 FROM t HAVING r < 3", "SELECT g, @n := @n + SUM(x), 0 FROM t GROUP BY g",
        "SELECT g, SUM(@n := x), @n FROM t GROUP BY g", "SELECT id, @n := SUM(x) OVER (ORDER BY id), @n FROM t", "SELECT id, @n, 0 FROM t ORDER BY (@n := x)", "SELECT id, @n := @n + 1 AS r, 0 FROM t ORDER BY r DESC", "SELECT DISTINCT g, @n := @n + 1, 0 FROM t",
        // Over more than one table, and a query around the one that gives the value.
        "SELECT t.id, @n := @n + 1, 0 FROM t JOIN t u ON u.g = t.g", "SELECT t.id, @n := @n + 1, 0 FROM t LEFT JOIN w ON w.id = t.id", "SELECT id, @n := @n + 1, 0 FROM (SELECT t.id FROM t JOIN t u ON u.g = t.g) v", "SELECT id, @n := @n + 1, 0 FROM v",
        "SELECT id, r, @n FROM (SELECT id, @n := @n + 1 r FROM t) v", "SELECT id, @n := @n + 1, 0 FROM t UNION ALL SELECT id, @n, 1 FROM t", "SELECT id, (SELECT @n := @n + 1), 0 FROM t", "SELECT id, 0, 0 FROM t WHERE (@n := id) AND EXISTS (SELECT 1 FROM w WHERE w.id = @n)",
        "SELECT * FROM (SELECT g, @n := @n + SUM(x) s, 0 FROM t GROUP BY g) v",
        // And where another index could give the rows in another order.
        "SELECT id, @n := @n + 1, 0 FROM k WHERE g > 0", "SELECT id, @n := @n + 1, 0 FROM h", "SELECT id, @n := @n + 1, 0 FROM t WHERE id IN (SELECT g FROM k) ORDER BY id",
        "SELECT id, @n := @n + 1, 0 FROM (SELECT * FROM t WHERE id IN (SELECT g FROM k) ORDER BY id) v",
        // And where it may not be given one, as a NULL stands before it.
        "SELECT id, IF(x > 5 AND (@n := x) > 0, 1, 0), @n FROM t", "SELECT id, x * (@n := x), @n FROM t", "SELECT id, x IN (1, @n := x), @n FROM t", "SELECT id, x BETWEEN 1 AND (@n := x), @n FROM t", "SELECT id, LEAST(@n := @n + 1, 5), @n FROM t",
        // What starts a variable is joined otherwise than row by row, and an order that is none.
        "SELECT id, @n := @n + 1, 0 FROM t LEFT JOIN (SELECT @n := 0) i ON 1 = 1 ORDER BY id DESC", "SELECT id, @n := @n + 1, 0 FROM t STRAIGHT_JOIN (SELECT @n := 0) i ORDER BY id DESC", "SELECT id, @n := @n + 1, 0 FROM k ORDER BY NULL",
    ] {
        for how in ["INSERT INTO w", "REPLACE INTO w", "CREATE TABLE c"] {
            let said = a.run(&format!("{how} {}", if how.starts_with("CREATE") { format!("SELECT * FROM ({q}) q (id, a, b)") } else { q.into() })).await;
            assert!(said.starts_with("1235 ") && said.contains("@n given a value and read"), "{how} {q}: {said}");
        }
        assert!(!a.run(q).await.contains("1235 "), "{q} may be shown");
    }
    for q in [
        "DELETE FROM t WHERE (@n := @n + 1) > 2", "DELETE FROM t WHERE (@n := @n + 1) > 2 ORDER BY id DESC", "DELETE FROM t ORDER BY (@n := @n + 1) DESC LIMIT 1", "DELETE FROM t WHERE (SELECT @n := @n + 1) > 2", "DELETE FROM t WHERE id IN (SELECT id FROM (SELECT id FROM t WHERE (@n := @n + 1) > 2) q)",
        "UPDATE t SET x = (@n := @n + 1) WHERE @n < 2", "UPDATE k SET g = (@n := @n + 1) WHERE g > 0", "UPDATE k SET g = (@n := @n + 1) WHERE g > 0 ORDER BY 1 + 1", "UPDATE k SET g = (@n := @n + 1) ORDER BY NULL", "UPDATE t SET x = @n WHERE (@n := id) > 1", "UPDATE t JOIN t u ON u.g = t.g SET t.x = (@n := @n + 1)", "UPDATE t JOIN (SELECT g, @n := @n + SUM(x) s FROM t GROUP BY g) v USING (g) SET t.x = v.s",
        "INSERT INTO w VALUES (1, (SELECT MAX(s) FROM (SELECT @n := @n + SUM(x) s FROM t GROUP BY g) v), 0)", "INSERT INTO w SELECT id, @n := @n + 1, 0 FROM t ON DUPLICATE KEY UPDATE a = @n",
    ] {
        assert!(a.run(q).await.starts_with("1235 "), "{q}");
    }
    assert_eq!(a.run("SELECT COUNT(*) FROM w; SHOW TABLES LIKE 'c'; SELECT COUNT(*), SUM(x) FROM t").await, "0\n3|18");
    // The shapes, and what only gives a variable a value or only reads it.
    a.run("SET @n = 0, @one = 1").await;
    for (q, left) in [
        ("INSERT INTO w SELECT id, @n := @n + 1, x FROM t ORDER BY x DESC", "1|3|5\n2|2|6\n3|1|7"), ("INSERT INTO w SELECT g, s, @m := @m + s FROM (SELECT g, SUM(x) s FROM t GROUP BY g) v, (SELECT @m := 0) i ORDER BY g", "1|11|11\n2|7|18"),
        ("INSERT INTO w SELECT v.id, v.r, 0 FROM t JOIN (SELECT id, @k := @k + 1 r FROM t, (SELECT @k := 0) i ORDER BY x DESC) v USING (id)", "1|3|0\n2|2|0\n3|1|0"), ("INSERT INTO w WITH v AS (SELECT id, @c := IFNULL(@c, 0) + 1 r FROM t ORDER BY id) SELECT id, r, 0 FROM v", "1|1|0\n2|2|0\n3|3|0"),
        ("INSERT INTO w SELECT id, @o := IFNULL(@o, 0) + 1, 0 FROM k WHERE g > 0 ORDER BY g", "1|2|0\n2|1|0"), ("INSERT INTO w VALUES (1, @q := 5, @q), (2, @q := @q + 1, @q)", "1|5|5\n2|6|6"), ("INSERT INTO w SELECT id, CONCAT('1', LPAD(@r := IFNULL(@r, 0) + 1, 3, '0')), @r FROM t ORDER BY id", "1|1001|1\n2|1002|2\n3|1003|3"), ("INSERT INTO w SELECT g, @l := SUM(x), 0 FROM t GROUP BY g", "1|11|0\n2|7|0"), ("INSERT INTO w SELECT id, 0, 0 FROM t WHERE (@seen := id) > @one", "2|0|0\n3|0|0"),
    ] {
        assert!(a.run(q).await.starts_with("ok"), "{q}");
        assert_eq!(a.run("SELECT * FROM w ORDER BY id").await, left, "{q}");
        a.run("DELETE FROM w").await;
    }
    // A table that is numbered in a condition is numbered once, and not for each row that is asked about.
    a.run("SET @n = 0").await;
    assert_eq!(a.run("DELETE FROM t WHERE id IN (SELECT id FROM (SELECT id, @n := @n + 1 r FROM t ORDER BY id DESC) q WHERE r > 2); SELECT id FROM t ORDER BY id; SELECT @n").await, "ok 1\n2\n3\n3");
    assert_eq!(a.run("SET @n = 10; UPDATE t SET x = (@n := @n + 1) ORDER BY id DESC; SELECT id, x FROM t ORDER BY id").await, "ok 0\nok 2\n2|12\n3|11");
}

/// What a function or a trigger does with a variable counts where it is called, also through another program, and a view isn't changed with `:=`.
#[tokio::test]
async fn what_programs_do_with_a_variable_counts_too() {
    let s = Server::start().await;
    let mut a = s.connect(Some("test")).await;
    a.run("CREATE TABLE t (id INT PRIMARY KEY, x INT); INSERT INTO t VALUES (1, 5), (2, 6), (3, 7); CREATE TABLE w (id INT, a INT, b INT); CREATE TABLE tr (id INT, a INT); CREATE VIEW v AS SELECT * FROM t; SET @n = 0").await;
    a.run("CREATE FUNCTION up(a INT) RETURNS INT NO SQL BEGIN SET @n = IFNULL(@n, 0) + a; RETURN @n; END; CREATE FUNCTION far(a INT) RETURNS INT NO SQL RETURN `up`(a) + 0; CREATE FUNCTION plain(a INT) RETURNS INT NO SQL RETURN a + @one /* @n = 1 */").await;
    a.run("CREATE TRIGGER g BEFORE INSERT ON tr FOR EACH ROW SET @n = @n + 1").await;
    a.run("CREATE PROCEDURE one_more() SET @n = @n + 1; CREATE TABLE tc LIKE tr; CREATE TRIGGER c BEFORE INSERT ON tc FOR EACH ROW CALL /* not seen in the trigger */ `test`.one_more").await;
    a.run("CREATE VIEW numbered AS SELECT up(1) r, id, x FROM t; CREATE VIEW vtr AS SELECT * FROM tr; CREATE TABLE td LIKE tr; CREATE TRIGGER d AFTER INSERT ON td FOR EACH ROW INSERT INTO tr VALUES (NEW.id, 0); CREATE TABLE tv LIKE tr; CREATE TRIGGER e AFTER INSERT ON tv FOR EACH ROW INSERT INTO `vtr` (id, a) VALUES (NEW.id, 0)").await;
    a.run("SET sql_mode = 'ANSI_QUOTES'; CREATE TABLE ta LIKE tr; CREATE TRIGGER h AFTER INSERT ON ta FOR EACH ROW INSERT INTO \"tr\" VALUES (NEW.id, 0); SET sql_mode = DEFAULT").await;
    for q in [
        "DELETE FROM t WHERE up(1) > 2", "DELETE FROM t WHERE far(1) > 2 ORDER BY id DESC", "DELETE FROM t WHERE id IN (SELECT id FROM (SELECT id FROM t WHERE up(1) > 2) q)", "UPDATE t SET x = @n WHERE up(1) > 1", "UPDATE t SET x = up(1) WHERE @n < 2",
        "INSERT INTO w SELECT id, @n, up(1) FROM t WHERE up(0) < 20", "INSERT INTO w SELECT t.id, far(1), 0 FROM t JOIN t u ON u.x >= t.x", "INSERT INTO tr SELECT id, x FROM t WHERE @n < 2", "INSERT INTO tc SELECT id, x FROM t WHERE @n < 2", "INSERT INTO tr SELECT id, @n := @n + 1 FROM t WHERE @n < 9",
        // A view or a derived table may be taken into the query around it, and the function is called then for the rows that stay.
        "INSERT INTO w SELECT id, r, 0 FROM numbered WHERE x > 5", "INSERT INTO w SELECT id, r, 0 FROM (SELECT up(1) r, id, x FROM t ORDER BY x DESC) q WHERE x > 5", "INSERT INTO w WITH q AS (SELECT up(1) r, id FROM t) SELECT id, r, r FROM q",
        "DELETE FROM t WHERE id IN (SELECT id FROM (SELECT id, r FROM numbered) q WHERE r > 1)",
        // What only a program gives is compared once for all rows, if it's NULL before the first.
        "INSERT INTO w SELECT id, up(1), IF(@n = id, 1, 0) FROM t ORDER BY id", "INSERT INTO tr SELECT id, @n > 2 FROM t ORDER BY id",
        // A trigger that sets off another one, also through a view; and a table that is filled from itself.
        "INSERT INTO td SELECT id, a FROM (SELECT id, @n a FROM t ORDER BY id) q", "INSERT INTO tv SELECT id, MAX(@n) FROM t GROUP BY id", "INSERT INTO ta SELECT id, MAX(@n) FROM t GROUP BY id", "INSERT INTO tr SELECT id + 9, @n := @n + 1 FROM tr ORDER BY id",
    ] {
        assert!(a.run(q).await.starts_with("1235 @n given") || a.run(q).await.contains("@n given a value and read"), "{q}");
    }
    for (q, verb) in [("UPDATE v SET x = (@n := @n + 1)", "UPDATE"), ("UPDATE v SET x = 1 WHERE (@last := id) = 1", "UPDATE"), ("DELETE FROM v WHERE (@last := id) = 1", "DELETE")] {
        assert_eq!(a.run(q).await, format!("1288 The target table v of the {verb} is not updatable"), "{q}");
    }
    assert_eq!(a.run("SELECT COUNT(*), SUM(x) FROM t; SELECT COUNT(*) FROM w; SELECT COUNT(*) FROM tr").await, "3|18\n0\n0");
    a.run("SET @n = 0, @one = 1").await;
    assert_eq!(a.run("INSERT INTO w SELECT id, up(1), @n FROM t ORDER BY id DESC; SELECT * FROM w ORDER BY id; UPDATE t SET x = far(1) ORDER BY id; SELECT x FROM t ORDER BY id").await, "ok 3\n1|3|3\n2|2|2\n3|1|1\nok 3\n4\n5\n6");
    assert_eq!(a.run("DELETE FROM t WHERE plain(id) > 3; UPDATE v SET x = 9 WHERE id = @one; INSERT INTO tr SELECT id, @n FROM t; SELECT * FROM tr ORDER BY id").await, "ok 1\nok 1\nok 2\n1|6\n2|7");
}

/// What sleeps doesn't say of which type a variable was when a statement was prepared that takes it so. A NULL has its variable's type still.
#[tokio::test]
async fn a_session_sleeps_when_its_prepared_statements_need_no_more_than_their_text() {
    let s = Server::start().await;
    let mut a = s.connect(Some("test")).await;
    a.run("CREATE TABLE t (id INT PRIMARY KEY, x DECIMAL(5,2)); INSERT INTO t VALUES (1, 2.50), (2, 1.00); SET @l = 0; PREPARE p FROM 'SELECT id, @l, @l := x FROM t ORDER BY id'").await;
    let asleep = a.0.sleep().ok().unwrap();
    let mut a = support::Client(s.engine.wake(asleep, Access::Full).await.unwrap());
    assert_eq!(a.run("EXECUTE p").await, "1|0|2.50\n2|3|1.00");
    let (why, session) = *a.0.sleep().err().unwrap();
    assert_eq!(why, Awake::VariableType);
    a.0 = session;
    a.run("DEALLOCATE PREPARE p; SET @i = 1, @u = CAST(1 AS UNSIGNED), @d = 1.25, @r = 1e0, @s = _latin1'x' COLLATE latin1_bin; SET @i = NULL, @u = NULL, @d = NULL, @r = NULL, @s = NULL, @never = NULL").await;
    let typed = "CREATE TABLE z AS SELECT @i i, @u u, @d d, @r r, @s s, @never n; SELECT COLUMN_TYPE, COLLATION_NAME FROM information_schema.COLUMNS WHERE TABLE_NAME = 'z' ORDER BY ORDINAL_POSITION; SELECT * FROM z; DROP TABLE z";
    let before = a.run(typed).await;
    assert!(before.contains("bigint|NULL\nbigint unsigned|NULL\ndecimal") && before.contains("latin1_bin"), "{before}");
    let asleep = a.0.sleep().ok().unwrap();
    let mut a = support::Client(s.engine.wake(asleep, Access::Full).await.unwrap());
    assert_eq!(a.run(typed).await, before);
}

#[tokio::test]
async fn a_reader_only_reads() {
    let s = Server::start().await;
    s.connect(Some("test")).await.run("CREATE TABLE t (id INT PRIMARY KEY); INSERT INTO t VALUES (1)").await;
    let mut c = s.connect_as(Some("test"), Access::ReadOnly).await;
    assert_eq!(c.run("SELECT * FROM t").await, "1");
    for sql in ["INSERT INTO t VALUES (2)", "UPDATE t SET id = 3", "DELETE FROM t", "DROP TABLE t", "SELECT * FROM t FOR UPDATE"] {
        assert!(c.run(sql).await.starts_with("1142 "), "{sql}");
    }
    assert!(c.run("CREATE DATABASE x").await.starts_with("1044 "));
}

#[tokio::test]
async fn foreign_keys_hold_through_cascades_and_circles() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE a (id INT PRIMARY KEY, k VARCHAR(5) UNIQUE)").await;
    c.run("CREATE TABLE b (id INT PRIMARY KEY, a INT, k VARCHAR(5), FOREIGN KEY (a) REFERENCES a (id) ON DELETE CASCADE ON UPDATE CASCADE, FOREIGN KEY (k) REFERENCES a (k) ON DELETE SET NULL)").await;
    c.run("CREATE TABLE c (id INT PRIMARY KEY, b INT, FOREIGN KEY (b) REFERENCES b (id) ON DELETE CASCADE)").await;
    c.run("CREATE TABLE d (id INT PRIMARY KEY, c INT, CONSTRAINT stop FOREIGN KEY (c) REFERENCES c (id))").await;
    c.run("INSERT INTO a VALUES (1, 'x'), (2, 'y'); INSERT INTO b VALUES (10, 1, 'y'), (20, 2, 'Y'); INSERT INTO c VALUES (100, 10), (200, 20); INSERT INTO d VALUES (1, 200)").await;
    // Two cascades down somebody refuses: nothing at all happened.
    assert!(c.run("DELETE FROM a WHERE id = 2").await.starts_with("1451 "));
    assert_eq!(c.run("SELECT COUNT(*) FROM b; SELECT COUNT(*) FROM c").await, "2\n2");
    assert_eq!(c.run("DELETE FROM d; DELETE FROM a WHERE id = 2").await, "ok 1\nok 1");
    assert_eq!(c.run("SELECT * FROM b; SELECT * FROM c").await, "10|1|NULL\n100|10");
    assert_eq!(c.run("UPDATE a SET id = 5; SELECT a FROM b").await, "ok 1\n5");
    assert!(c.run("INSERT INTO b VALUES (30, 9, NULL)").await.starts_with("1452 "));
    // Two tables that name each other, made with the checks off.
    c.run("SET foreign_key_checks = 0; CREATE TABLE l (id INT PRIMARY KEY, r INT, FOREIGN KEY (r) REFERENCES r (id) ON DELETE CASCADE)").await;
    c.run("CREATE TABLE r (id INT PRIMARY KEY, l INT, FOREIGN KEY (l) REFERENCES l (id) ON DELETE CASCADE)").await;
    c.run("INSERT INTO l VALUES (1, 1); INSERT INTO r VALUES (1, 1); SET foreign_key_checks = 1").await;
    assert_eq!(c.run("DELETE FROM l; SELECT COUNT(*) FROM r").await, "ok 1\n0");
}

/// Changes of the definition alone and those that copy, one after the other on the same rows.
#[tokio::test]
async fn altered_tables_keep_their_rows() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    // The client is told of a negative number it gave, as its bits are.
    assert_eq!(c.run("CREATE TABLE low (id INT AUTO_INCREMENT PRIMARY KEY); INSERT INTO low VALUES (-5)").await.lines().last(), Some("ok 1 id 18446744073709551611"));
    c.run("CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, a INT, b VARCHAR(10)); INSERT INTO t (a, b) VALUES (1, 'x'), (2, NULL)").await;
    for (sql, rows) in [
        ("ADD c INT NOT NULL DEFAULT 7 AFTER id", "1|7|1|x\n2|7|2|NULL"),
        ("ADD KEY (c, b), MODIFY b VARCHAR(20) FIRST", "x|1|7|1\nNULL|2|7|2"),
        ("MODIFY a VARCHAR(5)", "x|1|7|1\nNULL|2|7|2"),
        ("DROP c", "x|1|1\nNULL|2|2"),
        ("ADD g INT AS (id * 10) VIRTUAL, ADD CHECK (id > 0)", "x|1|1|10\nNULL|2|2|20"),
        ("DROP PRIMARY KEY, ADD PRIMARY KEY (g, id), ADD KEY (id), CONVERT TO CHARACTER SET latin1", "x|1|1|10\nNULL|2|2|20"),
        ("RENAME COLUMN b TO bb, ADD d DATETIME(3) NOT NULL DEFAULT '2024-01-02', DROP a", "x|1|10|2024-01-02 00:00:00.000\nNULL|2|20|2024-01-02 00:00:00.000"),
    ] {
        let done = c.run(&format!("ALTER TABLE t {sql}")).await;
        assert!(done.starts_with("ok "), "{sql}: {done}");
        assert_eq!(c.run("SELECT * FROM t ORDER BY id").await, rows, "{sql}");
    }
    assert_eq!(c.run("INSERT INTO t (bb) VALUES ('new')").await, "ok 1 id 3");
    assert!(c.run("INSERT INTO t (id) VALUES (-1)").await.starts_with("3819 "));
    assert_eq!(c.run("ALTER TABLE t MODIFY bb VARCHAR(20) NOT NULL").await, "1138 Invalid use of NULL value");
    let s = s.restart().await;
    let mut c = s.connect(Some("test")).await;
    assert_eq!(c.run("SELECT bb, g FROM t FORCE INDEX (PRIMARY) ORDER BY g DESC").await, "new|30\nNULL|20\nx|10");
}

/// In a task, whose stack is a worker's: overflowing it would end every connection of the node.
#[tokio::test]
async fn nested_queries_do_not_end_the_stack() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, a INT); INSERT INTO t VALUES (1, 1)").await;
    let mut q = "SELECT id, a FROM t".to_string();
    for n in 0..40 {
        q = match n % 4 {
            0 => format!("SELECT MAX(id) AS id, a FROM ({q}) x GROUP BY a"),
            1 => format!("SELECT x.id, x.a FROM ({q}) x LEFT JOIN t y ON y.id = x.id + 1 LIMIT 5"),
            2 => format!("SELECT id, a FROM t WHERE EXISTS (SELECT 1 FROM ({q}) x WHERE x.id = t.id)"),
            _ => format!("SELECT id, (SELECT a FROM ({q}) x LIMIT 1) AS a FROM t"),
        };
    }
    assert_eq!(tokio::spawn(async move { c.run(&q).await }).await.unwrap(), "1|1");
}

#[tokio::test]
async fn deep_and_empty_texts_are_answered() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    assert_eq!(c.run("/* nothing */").await, "ok 0");
    // In a task, whose stack is a worker's.
    let deep = format!("SELECT {}1{}", "-(".repeat(200), ")".repeat(200));
    assert_eq!(tokio::spawn(async move { c.run(&deep).await }).await.unwrap(), "1");
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, a INT); INSERT INTO t VALUES (1, 5)").await;
    c.run("CREATE VIEW v AS SELECT *, a + 1 AS b FROM t; ALTER TABLE t ADD z INT").await;
    assert_eq!(c.run("SELECT * FROM v WHERE b = 6").await, "1|5|6");
}

#[tokio::test]
async fn joins_change_each_row_once() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE a (id INT PRIMARY KEY, n INT); CREATE TABLE b (id INT PRIMARY KEY, a INT, n INT)").await;
    c.run("INSERT INTO a VALUES (1, 0), (2, 0), (3, 0); INSERT INTO b VALUES (1, 1, 5), (2, 1, 6), (3, 2, 7)").await;
    assert_eq!(c.run("UPDATE a JOIN b ON b.a = a.id SET a.n = a.n + 1, b.n = 0 WHERE b.n > 4").await, "ok 5");
    assert_eq!(c.run("SELECT * FROM a; SELECT * FROM b").await, "1|1\n2|1\n3|0\n1|1|0\n2|1|0\n3|2|0");
    assert_eq!(c.run("DELETE a, b FROM a LEFT JOIN b ON b.a = a.id WHERE a.id <> 2").await, "ok 4");
    assert_eq!(c.run("SELECT * FROM a; SELECT * FROM b").await, "2|1\n3|2|0");
    // The values that a subquery is joined by have a place in the rows too.
    assert_eq!(c.run("UPDATE a, b SET a.n = 9 WHERE b.a = a.id AND a.id IN (SELECT y.a FROM b y LEFT JOIN b z ON z.id = y.id); SELECT * FROM a").await, "ok 1\n2|9");
}

#[tokio::test]
async fn applications_can_ask_what_there_is() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, n VARCHAR(20) NOT NULL DEFAULT 'x''y', UNIQUE (n)); INSERT INTO t (n) VALUES ('a')").await;
    let created = "CREATE TABLE `t` (\n  `id` int NOT NULL AUTO_INCREMENT,\n  `n` varchar(20) NOT NULL DEFAULT 'x''y',\n  PRIMARY KEY (`id`),\n  UNIQUE KEY `n` (`n`)\n) ENGINE=InnoDB AUTO_INCREMENT=2 DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci";
    assert_eq!(c.run("SHOW CREATE TABLE t").await, format!("t|{created}"));
    assert_eq!(c.run("SELECT column_name, column_type, column_key FROM information_schema.columns WHERE table_schema = 'test' ORDER BY ordinal_position").await, "id|int|PRI\nn|varchar(20)|UNI");
    assert_eq!(c.run("SHOW FULL TABLES WHERE Table_type = 'BASE TABLE'").await, "t|BASE TABLE");
    assert_eq!(c.run("SELECT user, plugin FROM mysql.user WHERE user <> 'roll'").await, "app|caching_sha2_password");
    assert_eq!(c.run("ANALYZE TABLE t").await, "test.t|analyze|status|OK");
    assert_eq!(c.run("CREATE TABLE u (k INT PRIMARY KEY) SELECT id AS k, n, 1.5 AS d FROM t; SELECT * FROM u").await, "ok 1\n1|a|1.5");
}

#[tokio::test]
async fn windows_and_rollups_see_the_rows_they_should() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, g INT, n INT); INSERT INTO t VALUES (1, 1, 10), (2, 1, 20), (3, 1, 20), (4, 2, 5), (5, NULL, 1)").await;
    assert_eq!(
        c.run("SELECT id, ROW_NUMBER() OVER w, RANK() OVER w, SUM(n) OVER w, SUM(n) OVER (PARTITION BY g ORDER BY id ROWS 1 PRECEDING), LAG(n, 1, -1) OVER w FROM t WINDOW w AS (PARTITION BY g ORDER BY n) ORDER BY id").await,
        "1|1|1|10|10|-1\n2|2|2|50|30|10\n3|3|2|50|40|20\n4|1|1|5|5|-1\n5|1|1|1|1|-1",
    );
    assert_eq!(c.run("SELECT g, SUM(n), RANK() OVER (ORDER BY SUM(n) DESC) FROM t GROUP BY g ORDER BY 2").await, "NULL|1|3\n2|5|2\n1|50|1");
    assert_eq!(c.run("SELECT g, n, COUNT(*) FROM t GROUP BY g, n WITH ROLLUP").await, "NULL|1|1\nNULL|NULL|1\n1|10|1\n1|20|2\n1|NULL|3\n2|5|1\n2|NULL|1\nNULL|NULL|5");
}

#[tokio::test]
async fn locked_tables_and_names_are_waited_for() {
    let s = Server::start().await;
    let (mut a, mut b) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
    a.run("CREATE TABLE t (id INT PRIMARY KEY); CREATE TABLE u (id INT PRIMARY KEY)").await;
    assert_eq!(a.run("LOCK TABLES t READ; SELECT * FROM t; INSERT INTO t VALUES (1)").await, "ok 0\n1099 Table 't' was locked with a READ lock and can't be updated");
    assert_eq!(a.run("SELECT * FROM u").await, "1100 Table 'u' was not locked with LOCK TABLES");
    assert_eq!(b.run("SET lock_wait_timeout = 1; SELECT * FROM t; INSERT INTO t VALUES (1)").await, "ok 0\n1205 Lock wait timeout exceeded; try restarting transaction");
    a.run("UNLOCK TABLES").await;
    // A backup's lock lets rows change, and no definition.
    assert_eq!(a.run("LOCK INSTANCE FOR BACKUP; LOCK TABLES t READ; UNLOCK TABLES").await, "ok 0\nok 0\nok 0");
    assert_eq!(b.run("SET lock_wait_timeout = 1; INSERT INTO t VALUES (77); DELETE FROM t WHERE id = 77").await, "ok 0\nok 1\nok 1");
    assert!(b.run("CREATE TABLE late (a INT)").await.starts_with("1205 "));
    assert_eq!(a.run("UNLOCK INSTANCE").await, "ok 0");
    assert_eq!(b.run("CREATE TABLE late (a INT); DROP TABLE late").await, "ok 0\nok 0");
    assert_eq!(b.run("INSERT INTO t VALUES (1)").await, "ok 1");

    assert_eq!(a.run("SELECT GET_LOCK('x', 0), GET_LOCK('X', 0)").await, "1|1");
    assert_eq!(b.run("SELECT GET_LOCK('x', 0), IS_FREE_LOCK('x'), IS_FREE_LOCK('y'), RELEASE_LOCK('x'), RELEASE_LOCK('y')").await, "0|0|1|0|NULL");
    assert_eq!(a.run("SELECT RELEASE_LOCK('x'), RELEASE_ALL_LOCKS()").await, "1|1");
    assert_eq!(b.run("SELECT GET_LOCK('x', 0)").await, "1");
}

/// What doesn't fit in memory gives the same rows by way of the disk, and leaves nothing behind.
#[tokio::test]
async fn small_memory_changes_no_answer() {
    let (small, large) = (Server::with(|o| o.statement_memory = 32 << 10).await, Server::start().await);
    let (mut a, mut b) = (small.connect(Some("test")).await, large.connect(Some("test")).await);
    let rows: Vec<String> = (0..4000).map(|n| format!("({n}, {}, 'text {}')", n * 7919 % 1500, n * 31 % 2003)).collect();
    for c in [&mut a, &mut b] {
        c.run("CREATE TABLE t (id INT PRIMARY KEY, g INT, s VARCHAR(40))").await;
        assert_eq!(c.run(&format!("INSERT INTO t VALUES {}", rows.join(","))).await, "ok 4000");
    }
    for sql in [
        "SELECT * FROM t ORDER BY s DESC, id",
        "SELECT * FROM t ORDER BY s, id LIMIT 1500, 700",
        "SELECT g, COUNT(*), SUM(id), COUNT(DISTINCT s), GROUP_CONCAT(id ORDER BY id DESC) FROM t GROUP BY g ORDER BY g",
        "SELECT * FROM (SELECT DISTINCT s FROM t) d ORDER BY s",
        "SELECT COUNT(*), SUM(x.id), SUM(y.id), COUNT(DISTINCT x.id, y.id) FROM t x JOIN t y ON x.s = y.s AND x.g <> y.g",
        "SELECT x.id, y.id FROM t x LEFT JOIN t y ON x.s = y.s AND y.id > 3900 ORDER BY x.id, y.id",
        "SELECT * FROM (SELECT s FROM t WHERE id < 3000 UNION SELECT s FROM t WHERE id > 1000) u ORDER BY s",
        "SELECT * FROM (SELECT g FROM t WHERE id < 2000 EXCEPT SELECT g FROM t WHERE id > 2500) u ORDER BY g",
        "SELECT COUNT(*) FROM t WHERE s IN (SELECT s FROM t WHERE id > 3500)",
        "WITH RECURSIVE r (n, s) AS (SELECT 1, 'a' UNION ALL SELECT n + 1, CONCAT('row ', n) FROM r WHERE n < 900) SELECT COUNT(*), SUM(n), MAX(s) FROM r",
        "UPDATE t SET s = CONCAT(s, '!') WHERE g < 700; INSERT INTO t SELECT id + 10000, g, s FROM t; SELECT * FROM t ORDER BY id",
    ] {
        let (x, y) = (a.run(sql).await, b.run(sql).await);
        let failed = |l: &str| l.len() > 5 && l.bytes().take(4).all(|b| b.is_ascii_digit()) && l.as_bytes()[4] == b' ';
        assert!(!y.lines().any(failed), "{sql}: {}", &y[..y.len().min(300)]);
        assert!(x == y, "{sql}\n{}\n---\n{}", &x[..x.len().min(300)], &y[..y.len().min(300)]);
        assert_eq!((small.work.used(), large.work.used()), ((0, 0), (0, 0)), "{sql}");
    }
}

#[tokio::test]
async fn a_statement_that_needs_too_much_fails_alone() {
    let s = Server::with(|o| (o.statement_memory, o.statement_most, o.statement_disk) = (32 << 10, 300 << 10, 100 << 10)).await;
    let mut c = s.connect(Some("test")).await;
    c.run("SET cte_max_recursion_depth = 100000, group_concat_max_len = 10000000").await;
    let rows = "WITH RECURSIVE r AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM r WHERE n < 3000)";
    // One group's text can't go to disk, and there is no disk for so many rows.
    assert!(c.run(&format!("{rows} SELECT GROUP_CONCAT(REPEAT('x', 200)) FROM r")).await.starts_with("1041 "));
    assert!(c.run(&format!("{rows} SELECT x.n FROM r x, r y WHERE x.n < 100 ORDER BY y.n, x.n")).await.starts_with("1114 "));
    assert_eq!(s.work.used(), (0, 0));
    assert_eq!(c.run(&format!("{rows} SELECT COUNT(*) FROM r")).await, "3000");
}

/// What a statement needs no more is let go of in parts, and all of it by its end, however it ends: its connection may say nothing for hours.
#[tokio::test]
async fn nothing_stays_of_a_statement_that_has_ended() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    let rows = "WITH RECURSIVE r AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM r WHERE n < 40000)";
    c.run(&format!("SET cte_max_recursion_depth = 40000; CREATE TABLE t (id INT PRIMARY KEY, s VARCHAR(40)); INSERT INTO t {rows} SELECT n, CONCAT('text ', n) FROM r")).await;
    for (sql, says) in [
        ("SELECT COUNT(DISTINCT s) FROM t", "40000"),
        ("SELECT DISTINCT LEFT(s, 4) FROM (SELECT DISTINCT s FROM t) x LIMIT 1", "text"),
        ("SELECT (SELECT DISTINCT s FROM t)", "1242 "),
        ("CREATE TABLE a SELECT DISTINCT s FROM t", "ok 40000"),
        ("CREATE TABLE b SELECT x.id FROM t x JOIN t y ON x.s = y.s LIMIT 5", "ok 5"),
        ("CREATE TABLE c (n INT NOT NULL) SELECT NULLIF(COUNT(*), 1) AS n FROM t GROUP BY s", "1048 "),
        ("DELETE FROM a WHERE s IN (SELECT s FROM t)", "ok 40000"),
    ] {
        let said = c.run(sql).await;
        assert!(said.starts_with(says), "{sql}: {said}");
        assert_eq!(s.work.used(), (0, 0), "{sql}");
    }
}

/// Ends a statement when it is dropped. A test that fails while a long call goes on would wait for it: the
/// runtime doesn't stop before its threads do.
struct Ends(mysql_engine::Killer);

impl Drop for Ends {
    fn drop(&mut self) {
        self.0.kill_query();
    }
}

/// What functions make counts as their statement's memory, wherever it is evaluated, and goes with it. A
/// call that takes long ends with its statement, and others go on beside it on the same worker thread.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn functions_take_from_their_statement() {
    let s = Server::with(|o| o.statement_most = 8 << 20).await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, j JSON); INSERT INTO t VALUES (1, JSON_ARRAY(1, 2)), (2, JSON_ARRAY(3))").await;
    let list = |one: &str, n: usize| format!("CONCAT('[', REPEAT('{one},', {n}), '{one}]')");
    let numbers = list("1", 1_000_000);
    for sql in [
        format!("SELECT JSON_LENGTH({numbers})"),
        format!("SELECT id FROM t WHERE JSON_LENGTH({}) > 0", list("1", 1_000_000).replace("1000000", "id * 1000000")),
        // Not NULL ON ERROR: it isn't the value that is wrong.
        format!("SELECT JSON_VALUE({numbers}, '$[0]')"),
        "SELECT REPEAT('a', 3000000), REPEAT('b', 3000000), REPEAT('c', 3000000)".into(),
        "SELECT REPEAT(id, 3000000), REPEAT(id + 1, 3000000), REPEAT(id + 2, 3000000) FROM t".into(),
        "WITH RECURSIVE r AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM r WHERE n < 900) SELECT SUM(JSON_LENGTH(a)) FROM (SELECT JSON_ARRAYAGG(n) OVER (ORDER BY n) AS a FROM r) x".into(),
    ] {
        let said = c.run(&sql).await;
        assert!(said.starts_with("1041 "), "{sql}: {}", &said[..said.len().min(200)]);
        assert_eq!(s.work.used(), (0, 0), "{sql}");
    }
    // One after the other they fit, and so do parts of one value.
    assert_eq!(c.run("SELECT LENGTH(REPEAT(id, 3000000)), LENGTH(REPEAT(id + 1, 3000000)), LENGTH(REPEAT(id + 2, 3000000)) FROM t").await, "3000000|3000000|3000000\n3000000|3000000|3000000");

    // Ten thousand million pairs, and more characters than that: long on every machine.
    let s = Server::start().await;
    s.connect(Some("test")).await.run("CREATE TABLE t (id INT PRIMARY KEY); INSERT INTO t VALUES (1)").await;
    let objects = |k: &str| list(&format!("{{\"{k}\":1}}"), 100_000);
    for sql in [
        format!("SELECT JSON_OVERLAPS({}, {})", objects("a"), objects("b")),
        // (Each is the last one there.)
        format!("SELECT COUNT(*) FROM t WHERE JSON_CONTAINS(REPLACE({}, '1}}]', '1}},{{\"b\":1}}]'), {}) + id > 5", objects("a"), objects("b")),
        "SELECT REPEAT('a', 1000000) LIKE CONCAT('%', REPEAT('a', 30000), '_b%')".into(),
    ] {
        let (mut c, asked) = (s.connect(Some("test")).await, sql.clone());
        let killer = Ends(c.0.killer());
        let running = tokio::spawn(async move { c.run(&asked).await });
        let beat = tokio::spawn(async {
            let (mut last, mut longest) = (std::time::Instant::now(), std::time::Duration::ZERO);
            for _ in 0..100 {
                tokio::time::sleep(std::time::Duration::from_millis(3)).await;
                longest = longest.max(last.elapsed());
                last = std::time::Instant::now();
            }
            longest
        });
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(!running.is_finished(), "{sql} is over too soon to say anything");
        // (If it kept its thread, the beat would stand still until the call is over.)
        let longest = tokio::time::timeout(std::time::Duration::from_secs(20), beat).await.expect("the call has the only thread").unwrap();
        assert!(longest.as_millis() < 1000, "{sql} held its thread for {longest:?}");
        let began = std::time::Instant::now();
        drop(killer);
        assert!(running.await.unwrap().starts_with("1317 "), "{sql}");
        assert!(began.elapsed().as_secs() < 2, "{sql} went on for {:?}", began.elapsed());
    }
}

/// With a long call for every worker thread, and more, others are answered, a time limit ends one of them, and
/// so does KILL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn long_calls_leave_the_threads_to_others() {
    let s = Server::start().await;
    let list = |k: &str| format!("CONCAT('[', REPEAT('{{\"{k}\":1}},', 100000), '{{\"{k}\":1}}]')");
    let long = format!("SELECT JSON_OVERLAPS({}, {})", list("a"), list("b"));
    let mut calls = Vec::new();
    for _ in 0..8 {
        let (mut c, sql) = (s.connect(Some("test")).await, long.clone());
        calls.push((Ends(c.0.killer()), tokio::spawn(async move { c.run(&sql).await })));
    }
    let mut other = s.connect(Some("test")).await;
    let mut slowest = std::time::Duration::ZERO;
    for _ in 0..60 {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let began = std::time::Instant::now();
        assert_eq!(other.run("SELECT 1").await, "1");
        slowest = slowest.max(began.elapsed());
    }
    assert!(slowest.as_millis() < 1000, "SELECT 1 took {slowest:?}");
    let began = std::time::Instant::now();
    assert!(other.run(&format!("SET max_execution_time = 200; {long}")).await.contains("3024 "));
    assert!(began.elapsed().as_secs() < 5, "a limit of 0.2 s ended it after {:?}", began.elapsed());
    assert!(calls.iter().all(|c| !c.1.is_finished()), "they are to go on meanwhile");
    let running: Vec<_> = calls.into_iter().map(|(_, c)| c).collect();
    for c in running {
        assert!(c.await.unwrap().starts_with("1317 "));
    }
}

/// What a dump does: everybody waits while it begins its transaction, and it reads what was there then.
#[tokio::test]
async fn a_dump_reads_one_moment_while_others_go_on_writing() {
    let s = Server::start().await;
    let (mut a, mut b) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
    a.run("CREATE TABLE t (id INT PRIMARY KEY); INSERT INTO t VALUES (1)").await;
    b.run("SET lock_wait_timeout = 1").await;
    assert_eq!(a.run("FLUSH TABLES WITH READ LOCK; START TRANSACTION WITH CONSISTENT SNAPSHOT").await, "ok 0\nok 0");
    assert_eq!(b.run("INSERT INTO t VALUES (2)").await, "1205 Lock wait timeout exceeded; try restarting transaction");
    assert_eq!(a.run("INSERT INTO t VALUES (3)").await, "1223 Can't execute the query because you have a conflicting read lock");
    a.run("UNLOCK TABLES").await;
    assert_eq!(b.run("INSERT INTO t VALUES (2)").await, "ok 1");
    assert_eq!(a.run("SELECT * FROM t; COMMIT; SELECT * FROM t").await, "1\nok 0\n1\n2");
}

/// At READ COMMITTED rows that don't fit are let go of, also those found through an index, or a job queue's workers
/// lock each other's jobs. Not those that a subquery of the condition has locked, nor what was locked before.
/// (Which rows are free then was asked of 8.4.13.)
#[tokio::test(flavor = "multi_thread")]
async fn read_committed_locks_only_the_rows_that_fit() {
    let s = Server::start().await;
    let (mut a, mut b, mut c) = (s.connect(Some("test")).await, s.connect(Some("test")).await, s.connect(Some("test")).await);
    a.run("CREATE TABLE j (id INT PRIMARY KEY, state VARCHAR(10), run_at INT, KEY s (state));
        INSERT INTO j WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 200) SELECT n, 'new', n * 7 % 200 FROM q;
        CREATE TABLE t (id INT PRIMARY KEY, k INT, v INT, KEY k (k)); INSERT INTO t VALUES (10, 10, 0), (20, 20, 0), (30, 30, 0);
        SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED").await;
    // Of 200 rows how many are locked.
    let taken = async |c: &mut support::Client| 200 - c.run("SELECT id FROM j FORCE INDEX (PRIMARY) WHERE id > 0 FOR UPDATE SKIP LOCKED").await.lines().count();
    let fits = "FORCE INDEX (s) WHERE state = 'new' AND run_at BETWEEN 40 AND 44";
    for (q, locks) in [(format!("SELECT id FROM j {fits} FOR UPDATE"), 5), (format!("SELECT id FROM j {fits} FOR SHARE SKIP LOCKED"), 5), ("UPDATE j FORCE INDEX (s) SET run_at = 41 WHERE state = 'new' AND run_at BETWEEN 40 AND 44".into(), 5), (format!("SELECT id FROM j {fits} AND id < 0 FOR UPDATE"), 0)] {
        a.run("BEGIN").await;
        let said = a.run(&q).await;
        assert!(!said.contains(' ') || said.starts_with("ok "), "{q}: {said}");
        assert_eq!(taken(&mut b).await, locks, "{q}");
        a.run("ROLLBACK").await;
    }
    let free = "SELECT id FROM t FORCE INDEX (PRIMARY) WHERE id > 0 FOR UPDATE SKIP LOCKED";
    for index in ["PRIMARY", "k"] {
        for (cond, left) in [("v = (SELECT i.v + 5 FROM t i WHERE i.id = 10 FOR UPDATE)", "20\n30"), ("v = (SELECT MAX(i.v) + 5 FROM t i WHERE i.id = o.id AND i.id = 20 FOR UPDATE)", "10\n30"), ("v = 5", "10\n20\n30")] {
            assert_eq!(a.run(&format!("BEGIN; SELECT id FROM t o FORCE INDEX ({index}) WHERE {cond} FOR UPDATE")).await, "ok 0", "{index}: {cond}");
            assert_eq!(b.run(free).await, left, "{index}: {cond}");
            a.run("ROLLBACK").await;
        }
    }
    // KILL while it waits for a row: that one is somebody else's, and what it was given before stays its own.
    b.run("BEGIN; SELECT id FROM t WHERE id = 20 FOR UPDATE").await;
    a.run("BEGIN").await;
    let killer = a.0.killer();
    let waits = tokio::spawn(async move { (a.run("SELECT id FROM t FORCE INDEX (k) WHERE k > 0 AND v = 0 FOR UPDATE").await, a) });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    drop(Ends(killer));
    let (said, mut a) = waits.await.unwrap();
    assert!(said.starts_with("1317 "), "{said}");
    assert_eq!(c.run(free).await, "30");
    b.run("DELETE FROM t WHERE id = 30; COMMIT").await;
    a.run("ROLLBACK").await;
    assert_eq!(c.run(free).await, "10\n20");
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
    // Through a view and a derived table, whose conditions reach the tables inside; and as a join.
    c.run("CREATE VIEW vt AS SELECT id, a, b, c, c + 1 AS d, 1 AS one FROM t WHERE c < 200; CREATE VIEW vp AS SELECT id, a, b, c, c + 1 AS d, 1 AS one FROM p WHERE c < 200").await;
    for q in [
        "SELECT * FROM V WHERE a = 3 AND d > 20 ORDER BY id",
        "SELECT x.id, x.d, y.b FROM V x JOIN V y ON y.id = x.a WHERE x.id < 50 ORDER BY x.id",
        "SELECT x.id, y.id, y.one, y.d FROM T x LEFT JOIN V y ON y.id = x.id + 1 ORDER BY x.id",
        "SELECT x.id, y.b FROM T x LEFT JOIN (SELECT id, b FROM T) y ON y.id = x.a AND y.b > 'aa' ORDER BY x.id",
        "SELECT x.id, y.b FROM T x LEFT JOIN T y ON y.id = x.a WHERE y.b > 'aa' ORDER BY x.id",
        "SELECT x.id FROM T x LEFT JOIN T y ON y.id = x.a WHERE y.b IS NULL OR y.a = 1 ORDER BY x.id",
        "SELECT d, COUNT(*), MAX(one) FROM V WHERE a IN (1, 2) GROUP BY d ORDER BY d DESC",
        "SELECT id, ROW_NUMBER() OVER (PARTITION BY a ORDER BY d, id) FROM V WHERE id IN (SELECT a FROM V) ORDER BY id",
        "SELECT id, (SELECT COUNT(*) FROM T z WHERE z.a = V.a AND z.id < 40) FROM V WHERE b IN (SELECT b FROM T WHERE id < 9) ORDER BY id",
        "SELECT id FROM T WHERE b IN (SELECT b COLLATE utf8mb4_bin FROM T WHERE id < 30) ORDER BY id",
        "SELECT x.id FROM T x WHERE x.a IN (SELECT y.a FROM T y WHERE y.id < 5 AND x.id > 100) ORDER BY x.id",
        "SELECT q.s FROM (SELECT id AS s FROM (SELECT id FROM V WHERE a = 2) i WHERE id > 9) q ORDER BY 1",
        "SELECT x.id FROM T x WHERE x.id NOT IN (SELECT a FROM T WHERE a IS NOT NULL) AND x.a = 4 ORDER BY 1",
    ] {
        let (t, p) = (q.replace("V.", "vt.").replace(" V", " vt").replace(" T", " t"), q.replace("V.", "vp.").replace(" V", " vp").replace(" T", " p"));
        let plain = c.run(&p).await;
        assert!(plain.lines().count() > 1, "{p}: {plain}");
        assert_eq!(c.run(&t).await, plain, "{t}");
    }
    // Only the row asked for is read, not the view.
    assert!(c.run("EXPLAIN SELECT * FROM vt WHERE id = 5").await.contains("|const|PRIMARY|"));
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

#[tokio::test(flavor = "multi_thread")]
async fn foreign_keys_follow_renamed_tables() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE a (id INT PRIMARY KEY, up INT, FOREIGN KEY (up) REFERENCES a (id)); CREATE TABLE b (id INT PRIMARY KEY); CREATE TABLE c (id INT PRIMARY KEY, a INT, b INT, FOREIGN KEY (a) REFERENCES a (id) ON DELETE CASCADE, FOREIGN KEY (b) REFERENCES b (id)); INSERT INTO a VALUES (1, NULL), (2, 1); INSERT INTO b VALUES (7); INSERT INTO c VALUES (1, 2, 7)").await;
    // The two parents change places, through a third name.
    c.run("RENAME TABLE a TO t, b TO a, t TO b").await;
    let shown = c.run("SHOW CREATE TABLE c").await;
    assert!(shown.contains("(`a`) REFERENCES `b`") && shown.contains("(`b`) REFERENCES `a`"), "{shown}");
    assert!(c.run("SHOW CREATE TABLE b").await.contains("CONSTRAINT `b_ibfk_1` FOREIGN KEY (`up`) REFERENCES `b`"));
    assert!(c.run("INSERT INTO c VALUES (2, 7, 7)").await.contains("1452"));
    assert!(c.run("DELETE FROM a").await.contains("1451"));
    c.run("ALTER TABLE b RENAME TO parents").await;
    c.run("DELETE FROM parents WHERE id = 2").await;
    assert_eq!(c.run("SELECT COUNT(*) FROM c").await, "0");
}

#[tokio::test(flavor = "multi_thread")]
async fn changes_read_common_tables_and_their_own_row() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY AUTO_INCREMENT, a INT DEFAULT 5, b INT, c INT AS (b + 1)); INSERT INTO t (id, a, b) VALUES (1, 2, a * 10), (2, DEFAULT, a + 1), (3, DEFAULT(a) + 1, (SELECT a + 100))").await;
    assert_eq!(c.run("SELECT id, a, b FROM t ORDER BY id").await, "1|2|20\n2|5|6\n3|6|106");
    c.run("WITH x AS (SELECT MAX(a) AS m FROM t) UPDATE t, x SET b = m WHERE id = 1").await;
    c.run("WITH RECURSIVE n AS (SELECT 2 AS i UNION ALL SELECT i + 1 FROM n WHERE i < 9) DELETE FROM t WHERE id IN (SELECT i FROM n WHERE i <> 3)").await;
    assert_eq!(c.run("SELECT id, a, b FROM t ORDER BY id").await, "1|2|6\n3|6|106");
    // A table's own rows, read into a table of their own first.
    c.run("DELETE FROM t WHERE id IN (SELECT id FROM (SELECT id FROM t WHERE a > 5) x)").await;
    assert_eq!(c.run("SELECT id FROM t").await, "1");
}

/// What 8.4.13 answers, but for rows of a transaction's own: those it finds only once they're committed.
#[tokio::test(flavor = "multi_thread")]
async fn words_are_found_and_ranked_as_the_real_server_does() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE f (id INT AUTO_INCREMENT PRIMARY KEY, t VARCHAR(200), b TEXT, k INT, FULLTEXT KEY ft (t, b), FULLTEXT (b))").await;
    c.run("INSERT INTO f (t, b, k) VALUES ('MySQL Tutorial', 'DBMS stands for DataBase ...', 1), ('How To Use MySQL Well', 'After you went through a ...', 2), ('Optimizing MySQL', 'In this tutorial we show ...', 3), ('1001 MySQL Tricks', '1. Never run mysqld as root. 2. ...', 4), ('MySQL vs. YourSQL', 'In the following database comparison ...', 5), ('MySQL Security', 'When configured properly, MySQL ... mysql', 6), (NULL, 'Rock''n''roll o''neil ''quoted'' foo''''bar under_score café naïve x-ray wi-fi', 7), ('quick brown fox', 'the quick brown fox jumps over the lazy dog', 8)").await;
    let boolean = " IN BOOLEAN MODE";
    for (query, mode, found) in [
        ("database", "", "1|0.3624762296676636 5|0.3624762296676636"),
        ("mysql tutorial", "", "1|0.3780859112739563 3|0.3780859112739563 6|0.046829063445329666 2|0.015609688125550747 4|0.015609688125550747 5|0.015609688125550747"),
        ("the", "", ""),
        ("cafe", "", "7|0.8155715465545654"),
        ("neil foobar", "", "7|0.8155715465545654"),
        ("database", " WITH QUERY EXPANSION", "5|2.824800491333008 1|2.3717055320739746 3|0.3780859112739563 6|0.046829063445329666 2|0.015609688125550747 4|0.015609688125550747"),
        ("+mysql -yoursql -tutorial", boolean, "6|0.046829063445329666 2|0.015609688125550747 4|0.015609688125550747"),
        ("+mysql +tutorial", boolean, "1|0.3780859112739563 3|0.3780859112739563"),
        ("+mysql +(>tutorial <security)", boolean, "1|1.378085970878601 3|1.378085970878601 6|-0.1375994086265564"),
        ("<tutorial dog", boolean, "8|0.8155715465545654 1|-0.6375237703323364 3|-0.6375237703323364"),
        ("my*", boolean, "6|0.010089198127388954 1|0.0033630658872425556 2|0.0033630658872425556 3|0.0033630658872425556 4|0.0033630658872425556 5|0.0033630658872425556"),
        ("\"quick brown\"", boolean, "8|3.2622861862182617"),
        ("\"over the lazy\" ~dog", boolean, "8|1.6311430931091309"),
        ("\"brown quick\" \"over a lazy\" \"quick lazy\" @6 +the", boolean, ""),
        ("\"quick lazy\" @8", boolean, "8|2.4467146396636963"),
    ] {
        let of = format!("MATCH (t, b) AGAINST ('{query}'{mode})");
        assert_eq!(c.run(&format!("SELECT id, {of} FROM f WHERE {of}")).await, found.replace(' ', "\n"), "{query}");
        // By a row's words and not by the index.
        assert_eq!(c.run(&format!("SELECT id, {of} AS r FROM f WHERE {of} OR id < 0 ORDER BY r DESC, id")).await, found.replace(' ', "\n"), "{query}");
    }
    assert!(c.run("SELECT id FROM f WHERE MATCH (t) AGAINST ('mysql')").await.starts_with("1191"));
    assert_eq!(c.run("SELECT x.id, y.id FROM f x LEFT JOIN f y ON y.id = x.id + 1 AND MATCH (y.t, y.b) AGAINST ('fox') WHERE MATCH (x.b) AGAINST ('mysqld ray') ORDER BY x.id").await, "4|NULL\n7|8");
    c.run("BEGIN; UPDATE f SET t = 'zebra' WHERE MATCH (t, b) AGAINST ('fox'); DELETE FROM f WHERE id = 3; INSERT INTO f (t) VALUES ('zebra crossing')").await;
    let zebras = "SELECT id FROM f WHERE MATCH (t, b) AGAINST ('zebra tutorial') ORDER BY id";
    assert_eq!(c.run(zebras).await, "1\n8\n9");
    c.run("ROLLBACK").await;
    assert_eq!(c.run(zebras).await, "1\n3");
    // Made for rows that are there; two characters at a time.
    c.run("ALTER TABLE f ADD FULLTEXT INDEX n (t) WITH PARSER ngram").await;
    assert_eq!(c.run("SELECT id FROM f WHERE MATCH (t) AGAINST ('yourSQL' IN BOOLEAN MODE)").await, "5");
}

/// Statements that need no nesting run on less than half of the stack a worker has: before they moved to
/// more, a duplicate key inside EXECUTE ended the process.
#[test]
fn ordinary_statements_need_little_stack() {
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_stack_size(900 << 10).enable_all().build().unwrap();
    runtime.block_on(async {
        let s = Server::start().await;
        let mut c = s.connect(Some("test")).await;
        let answers = tokio::spawn(async move {
            c.run("CREATE TABLE t (id INT PRIMARY KEY, a VARCHAR(10), d DECIMAL(5,2)); PREPARE i FROM 'INSERT INTO t VALUES (?, ?, ?)'; SET @a = 1, @b = 'x', @c = 1.5; EXECUTE i USING @a, @b, @c").await;
            let twice = c.run("EXECUTE i USING @a, @b, @c").await;
            // phpMyAdmin's list of databases.
            let list = c.run("SELECT SCHEMA_NAME FROM INFORMATION_SCHEMA.SCHEMATA, (SELECT DB_first_level FROM (SELECT DISTINCT SUBSTRING_INDEX(SCHEMA_NAME, '_', 1) DB_first_level FROM INFORMATION_SCHEMA.SCHEMATA WHERE TRUE) t ORDER BY DB_first_level ASC LIMIT 0, 100) t2 WHERE TRUE AND 1 = LOCATE(CONCAT(DB_first_level, '_'), CONCAT(SCHEMA_NAME, '_')) ORDER BY SCHEMA_NAME ASC").await;
            c.run("CREATE TABLE u (id INT PRIMARY KEY, t INT, FOREIGN KEY (t) REFERENCES t (id) ON DELETE CASCADE); INSERT INTO u VALUES (1, 1); ALTER TABLE u MODIFY t BIGINT, DROP FOREIGN KEY u_ibfk_1; DELETE FROM t").await;
            let left = c.run("SELECT COUNT(*) FROM u").await;
            // As deep as the parser lets anything through, and deeper: an answer or an error, never the end.
            for (open, middle, close) in [
                ("SELECT * FROM (", "SELECT 1 AS a", ") x"), ("SELECT (", "SELECT 1", ") AS a"), ("SELECT 1 FROM t RIGHT JOIN (SELECT 1 AS a) y ON EXISTS (", "SELECT 1", ") OR TRUE"),
                ("SELECT a FROM (SELECT 1 AS a) x WHERE a IN (", "SELECT 1", ")"), ("(", "SELECT 1", ") UNION SELECT 1"), ("WITH x AS (", "SELECT 1 AS a", ") SELECT * FROM x"),
                ("SELECT IF(1, ", "1", ", 0)"), ("SELECT CASE WHEN 1 THEN ", "1", " END"), ("SELECT COALESCE(NULL, ", "1", ")"), ("SELECT NOT NOT ", "1", ""), ("SELECT 1 + (", "0", ")"),
            ] {
                let queries = open.contains("SELECT * FROM") || middle.contains("SELECT");
                for n in [11, 30, 60, 84, 126, 200, 254, 5000] {
                    let inner = if queries { open.to_string() } else { open.trim_start_matches("SELECT ").to_string() };
                    let q = format!("{}{}{middle}{}", if queries { "" } else { "SELECT " }, inner.repeat(n), close.repeat(n));
                    let is = c.run(&q).await;
                    assert!(is == "1" || ["1436 ", "1473 ", "1064 "].iter().any(|e| is.starts_with(e)) || open.contains(" + ") && is == n.to_string(), "{n} {open}: {}", &is[..is.len().min(200)]);
                }
            }
            (twice, list, left)
        }).await.unwrap();
        assert!(answers.0.starts_with("1062 "), "{}", answers.0);
        assert!(answers.1.lines().any(|l| l == "test"), "{}", answers.1);
        assert_eq!(answers.2, "1");
    });
}

/// A table of three rows too: who locks some of them by an index leaves the others alone.
#[tokio::test]
async fn rows_are_locked_by_the_index_that_finds_them() {
    let s = Server::start().await;
    let (mut a, mut b) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
    a.run("CREATE TABLE t (id INT PRIMARY KEY, k INT, n INT, KEY (k)); INSERT INTO t VALUES (10, 10, 0), (20, 20, 0), (30, 30, 0), (40, 40, 0)").await;
    b.run("SET innodb_lock_wait_timeout = 1").await;
    for locks in ["SELECT id FROM t WHERE k = 20 FOR UPDATE", "SELECT id FROM t WHERE k = 20 FOR SHARE", "UPDATE t SET n = 1 WHERE k = 20", "DELETE FROM t WHERE k BETWEEN 15 AND 25",
        "SET SESSION TRANSACTION ISOLATION LEVEL SERIALIZABLE; BEGIN; SELECT id FROM t WHERE k = 20"] {
        a.run(&format!("BEGIN; {locks}")).await;
        assert_eq!(b.run("UPDATE t SET n = n + 1 WHERE k = 40; INSERT INTO t VALUES (50, 50, 0); DELETE FROM t WHERE id = 50").await, "ok 1\nok 1\nok 1", "{locks}");
        assert!(b.run("UPDATE t SET n = 9 WHERE k = 20").await.starts_with("1205 "), "{locks}");
        a.run("ROLLBACK").await;
    }
}

/// A client that leaves its transaction open and goes away for the day.
#[tokio::test]
async fn a_forgotten_transaction_lets_its_database_and_others_go() {
    let forgets = kv_store::StoreOptions { tx_idle: std::time::Duration::from_millis(200), ..Default::default() };
    let s = Server::on(|_| {}, forgets).await;
    let (mut a, mut b) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
    let nap = async |mut c: support::Client| {
        for _ in 0..100 {
            match c.0.sleep() {
                Ok(asleep) => return support::Client(s.engine.wake(asleep, Access::Full).await.unwrap()),
                Err(back) => c.0 = back.1,
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("it never sleeps");
    };
    a.run("CREATE TABLE t (id INT PRIMARY KEY); INSERT INTO t VALUES (1); BEGIN").await;
    // BEGIN alone holds nothing, and is still there afterwards.
    a = nap(a).await;
    assert_eq!(a.run("INSERT INTO t VALUES (2); ROLLBACK; SELECT * FROM t").await, "ok 1\nok 0\n1");
    // One that wrote: its locks go, and it is told once.
    a.run("BEGIN; INSERT INTO t VALUES (3)").await;
    a = nap(a).await;
    b.run("SET lock_wait_timeout = 1").await;
    assert_eq!(b.run("ALTER TABLE t ADD n INT").await, "ok 0");
    assert!(a.run("COMMIT").await.starts_with("4031 "));
    // The connection ends with it: nobody goes on in autocommit, believing to be in their transaction.
    assert!(a.run("SELECT 1").await.starts_with("1927 "));
    a = s.connect(Some("test")).await;
    // A statement that takes longer than that is no idle transaction.
    assert_eq!(a.run("BEGIN; SELECT id, SLEEP(0.9) FROM t; SELECT id FROM t; COMMIT").await, "ok 0\n1|0\n1\nok 0");
    assert_eq!(a.run("SELECT * FROM t").await, "1|NULL");
    // One that only read, in a session without autocommit.
    a.run("SET autocommit = 0; SELECT * FROM t").await;
    a = nap(a).await;
    assert_eq!(a.run("SELECT * FROM t").await, "1|NULL");
}

/// As the server answers them: `1` beside a column of years is 2001, in most places and not in all.
#[tokio::test]
async fn a_constant_beside_a_column_of_years_is_a_year() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (y YEAR, i INT, KEY (y)); INSERT INTO t VALUES (0, 0), (1999, 10), (2001, 1), (2002, 2), (2069, 69)").await;
    for (which, years) in [
        ("y = 1", "2001"),
        ("2 <= y", "2002,2069"),
        ("y > '1.4'", "2002,2069"),
        ("y = 0.5", "2001"),
        ("y = 1.9e0", "2001"),
        ("y > 100", "1999,2001,2002,2069"),
        ("y = 0", "0000"),
        ("y <= '0'", "0000,1999"),
        ("y = i", "0000"),
        ("y = CAST('1' AS CHAR)", "2001"),
        ("y BETWEEN y AND 1", "0000,1999,2001"),
        ("y BETWEEN i AND 3", "0000,1999,2001,2002"),
        ("i BETWEEN 1 AND y", "1999,2001,2002,2069"),
        ("(y, i) = (1, 1)", "2001"),
        ("(y, i) IN ((1, 1), (2, 2))", "-"),
        ("y IN (1)", "2001"),
        ("y IN (1, 2)", "-"),
        ("y IN ('1', '2', NULL)", "2001,2002"),
        ("y IN (1.4, 1.5)", "2001,2002"),
        ("NULLIF(y, 1) IS NULL", "2001"),
        ("i = 1 AND 0.5 = ANY (SELECT y FROM t)", "2001"),
        ("CASE y WHEN 1 THEN 1 END", "-"),
        ("y = (SELECT 1)", "2001"),
        ("(SELECT y) = 1", "2001"),
        ("y IN (SELECT 1)", "2001"),
        ("y <> ALL (SELECT 1)", "0000,1999,2002,2069"),
        ("y IN (SELECT 1 UNION SELECT 5)", "-"),
        ("y = (SELECT 1 LIMIT 0)", "-"),
    ] {
        let got = c.run(&format!("SELECT COALESCE(GROUP_CONCAT(y ORDER BY y), '-') FROM t WHERE {which}")).await;
        assert_eq!(got, years, "{which}");
    }
    // One that was computed is a number.
    assert_eq!(c.run("SELECT MAX(y) = 2001, MAX(y) = 1 FROM t WHERE y < 2002; SELECT y FROM t GROUP BY y HAVING MAX(y) = 1; SELECT y FROM t GROUP BY y HAVING y = 1").await, "1|0\n2001");
    assert_eq!(c.run("PREPARE p FROM 'SELECT y FROM t WHERE y = ?'; SET @a = 1; EXECUTE p USING @a").await.lines().last(), Some("2001"));
    // A change takes one that is sent as the number it is.
    assert_eq!(c.run("PREPARE p FROM 'DELETE FROM t WHERE y = ?'; EXECUTE p USING @a").await.lines().last(), Some("ok 0"));
}

/// What is computed with a quotient has the digits it doesn't show; a row that is kept hasn't.
#[tokio::test]
async fn a_quotient_keeps_its_digits_until_it_is_stored() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT); INSERT INTO t VALUES (1)").await;
    for (e, value) in [
        ("6 * CASE WHEN id = 2 THEN 1 ELSE id / 0.75 END", "8.0000"),
        ("6 * IFNULL(id / 0.75, 1)", "8.0000"),
        ("6 * MAX(id / 0.75)", "8.0000"),
        ("6 * (SELECT id / 0.75)", "8.0000"),
        ("6 * ROUND(id / 0.75, 9)", "7.9998"),
        ("6 * MAX(id / 0.75) OVER ()", "7.9998"),
        ("(SELECT 6 * v FROM (SELECT id / 0.75 v FROM t) d)", "8.0000"),
        ("(SELECT 6 * v FROM (SELECT DISTINCT id / 0.75 v FROM t) d)", "7.9998"),
        ("(SELECT 6 * v FROM (SELECT id / 0.75 v FROM t UNION ALL SELECT 1) d LIMIT 1)", "7.9998"),
    ] {
        assert_eq!(c.run(&format!("SELECT {e} FROM t")).await, value, "{e}");
    }
    // Only a query's own results are: a table's columns that UPDATE reads stay as they are.
    c.run("CREATE TABLE p (id INT, price DECIMAL(10,2), n INT); INSERT INTO p VALUES (1, 1.50, 0); UPDATE p SET n = 1").await;
    assert_eq!(c.run("SELECT price, n FROM p").await, "1.50|1");
}


/// The newest rows of a join and the ends of an index are read, and no more than that.
#[tokio::test]
async fn a_few_rows_in_order_are_read_without_the_others() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE u (id INT PRIMARY KEY, name VARCHAR(20)); CREATE TABLE p (id INT PRIMARY KEY, u INT, at INT, KEY (at), KEY (u))").await;
    let users: Vec<String> = (0..200).map(|n| format!("({n}, 'user {n}')")).collect();
    let posts: Vec<String> = (0..5000).map(|n| format!("({n}, {}, {})", n % 200, if n % 10 == 0 { "NULL".into() } else { (n * 7919 % 5003).to_string() })).collect();
    c.run(&format!("INSERT INTO u VALUES {}; INSERT INTO p VALUES {}; CREATE TABLE q (id INT, u INT, at INT); INSERT INTO q SELECT * FROM p", users.join(","), posts.join(","))).await;
    // With no index the same rows, by reading and sorting everything.
    for (query, reads) in [
        ("SELECT p.id, u.name FROM p JOIN u ON u.id = p.u ORDER BY p.at DESC LIMIT 20", "index|at"),
        ("SELECT p.id, u.name FROM p LEFT JOIN u ON u.id = p.u AND u.id < 100 ORDER BY p.at DESC LIMIT 5, 10", "index|at"),
        ("SELECT p.id, u.name FROM p JOIN u ON u.id = p.u WHERE p.at < 3000 ORDER BY p.at DESC LIMIT 7", "range|at"),
        ("SELECT p.id, y.id FROM p LEFT JOIN u y ON y.id = p.u + 190 ORDER BY y.id DESC, p.id LIMIT 4", ""),
        ("SELECT p.id FROM p WHERE p.id > 100 ORDER BY p.at DESC LIMIT 3", "index|at"),
        ("SELECT MAX(p.at) FROM p", "index|at"),
        ("SELECT MIN(p.at) FROM p WHERE p.at > 10", "range|at"),
        ("SELECT MIN(p.at) FROM p", "index|at"),
        ("SELECT MAX(p.at) + 1 FROM p WHERE p.u = 3 HAVING MAX(p.at) > 0", ""),
        ("SELECT MAX(p.at) FROM p WHERE p.at > 9000", ""),
    ] {
        let plain = query.replace("FROM p", "FROM q AS p");
        assert_eq!(c.run(query).await, c.run(&plain).await, "{query}");
        let plan = c.run(&format!("EXPLAIN {query}")).await;
        let by = plan.lines().next().unwrap().split('|').collect::<Vec<_>>();
        let (access, key) = reads.split_once('|').unwrap_or((by[4], by[6]));
        assert_eq!((by[4], by[6]), (access, key), "{query}\n{plan}");
        assert!(reads.is_empty() || !plan.contains("filesort"), "{query}\n{plan}");
    }
}

/// Nobody has to say ANALYZE TABLE, and an index made later counts too.
#[tokio::test]
async fn the_index_that_finds_fewer_rows_is_taken() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, flag INT, ref INT, day INT, KEY (flag), KEY (ref))").await;
    let rows: Vec<String> = (0..3000).map(|n| format!("({n}, {}, {}, {})", n % 2, n % 700, n % 1500)).collect();
    c.run(&format!("INSERT INTO t VALUES {}", rows.join(","))).await;
    let key = async |c: &mut support::Client, on: &str| c.run(&format!("EXPLAIN SELECT * FROM t WHERE {on}")).await.split('|').nth(6).unwrap().to_string();
    assert_eq!(key(&mut c, "flag = 1 AND ref = 77").await, "ref");
    c.run("ALTER TABLE t ADD KEY (day)").await;
    assert_eq!(key(&mut c, "flag = 1 AND day = 7 AND ref = 7").await, "day");
}

/// Rows of other tables aren't made when a query says which it wants: the same rows as without that.
#[tokio::test]
async fn a_question_about_one_table_has_the_same_answer_as_about_all() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE DATABASE other; CREATE TABLE a (id INT PRIMARY KEY, b INT, KEY (b)); CREATE TABLE B (id INT PRIMARY KEY, a INT, FOREIGN KEY (a) REFERENCES a (id)); CREATE TABLE other.a (x INT PRIMARY KEY); CREATE VIEW v AS SELECT id AS i FROM a; CREATE TABLE one (n INT); INSERT INTO one VALUES (1); CREATE VIEW all_columns AS SELECT TABLE_NAME AS t, COLUMN_NAME AS c FROM information_schema.COLUMNS WHERE TABLE_SCHEMA IN ('test', 'other')").await;
    let mut asked = 0;
    for (q, rows) in [
        ("SELECT TABLE_SCHEMA, TABLE_NAME, COLUMN_NAME FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = 'test' AND TABLE_NAME = 'a'", 2),
        ("SELECT TABLE_SCHEMA, TABLE_NAME, COLUMN_NAME FROM information_schema.COLUMNS c WHERE c.table_name IN ('a', 'A', 'v') AND DATABASE() = TABLE_SCHEMA", 3),
        ("SELECT COUNT(*) FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = 'INFORMATION_SCHEMA' AND TABLE_NAME = 'tables'", 1),
        ("SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA = 'other' OR TABLE_NAME = 'B'", 2),
        ("SELECT t.TABLE_NAME, c.COLUMN_NAME FROM information_schema.TABLES t LEFT JOIN information_schema.COLUMNS c ON c.TABLE_NAME = t.TABLE_NAME AND c.TABLE_SCHEMA = 'other' WHERE t.TABLE_SCHEMA = 'test'", 5),
        ("SELECT t.TABLE_NAME FROM information_schema.TABLES t LEFT JOIN information_schema.COLUMNS c ON c.TABLE_NAME = t.TABLE_NAME WHERE t.TABLE_SCHEMA = 'other' AND c.TABLE_SCHEMA IS NULL", 0),
        ("SELECT a.INDEX_NAME, b.INDEX_NAME AS other FROM information_schema.STATISTICS a JOIN information_schema.STATISTICS b ON a.TABLE_NAME = b.TABLE_NAME WHERE a.TABLE_SCHEMA = 'test' AND b.TABLE_SCHEMA = 'other'", 2),
        ("SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_SCHEMA = 'test' AND EXISTS (SELECT 1 FROM information_schema.TABLES x WHERE x.TABLE_SCHEMA = 'other' AND x.TABLE_NAME = TABLES.TABLE_NAME)", 1),
        ("SELECT TABLE_NAME FROM information_schema.KEY_COLUMN_USAGE WHERE TABLE_SCHEMA = 'test' AND TABLE_NAME = 'B' UNION SELECT TABLE_NAME FROM information_schema.TABLES WHERE TABLE_NAME = 'one'", 2),
    ] {
        let sorted = |text: String| {
            let mut l: Vec<String> = text.lines().map(str::to_string).collect();
            l.sort();
            l
        };
        let is = sorted(c.run(q).await);
        // A table that isn't information_schema's: then nothing is left out beforehand.
        assert_eq!(is, sorted(c.run(&format!("SELECT q.* FROM ({q}) q JOIN one")).await), "{q}");
        assert_eq!(is.len(), rows, "{q}: {is:?}");
        asked += 1;
    }
    assert_eq!(asked, 9);
    assert_eq!(c.run("SELECT x.c, COUNT(y.COLUMN_NAME) FROM all_columns x JOIN information_schema.COLUMNS y ON y.COLUMN_NAME = x.c WHERE x.t = 'v' AND y.TABLE_SCHEMA = 'test' GROUP BY x.c").await, "i|1");
}

/// What 8.4.13 answers: an aggregate of an outer query's columns alone is that query's.
#[tokio::test]
async fn aggregates_belong_to_the_query_of_their_columns() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE o (id INT PRIMARY KEY, a INT, g INT); CREATE TABLE i (id INT PRIMARY KEY, b INT); INSERT INTO o VALUES (1,10,1),(2,20,1),(3,30,2),(4,NULL,2); INSERT INTO i VALUES (1,1),(2,2)").await;
    for (q, is) in [
        ("SELECT (SELECT SUM(o.a)) FROM o", "60"),
        ("SELECT (SELECT SUM(o.a) FROM i LIMIT 1) FROM o", "60"),
        ("SELECT g, (SELECT SUM(o.a) FROM i LIMIT 1) s FROM o GROUP BY g", "1|30\n2|30"),
        ("SELECT g, (SELECT MAX(o.a) + COUNT(*) FROM i) s FROM o GROUP BY g", "1|22\n2|32"),
        ("SELECT id FROM o WHERE a IN (SELECT MIN(o.a) FROM i)", "1\n2\n3"),
        ("SELECT id FROM o WHERE EXISTS (SELECT 1 FROM i HAVING MAX(o.a) > 15)", "2\n3"),
        ("SELECT g FROM o GROUP BY g HAVING (SELECT SUM(o.a) FROM i LIMIT 1) > 25", "1\n2"),
        ("SELECT (SELECT (SELECT SUM(o.a) FROM i LIMIT 1) FROM i LIMIT 1) FROM o", "60"),
        ("SELECT (SELECT GROUP_CONCAT(o.id ORDER BY o.id DESC)) FROM o", "4,3,2,1"),
        ("SELECT (SELECT i.b FROM i WHERE i.id = COUNT(o.g) - 2) x FROM o", "2"),
        ("SELECT (SELECT SUM(o.a) + o.g) FROM o GROUP BY o.g", "31\n32"),
        ("SELECT o.id FROM o JOIN i ON i.id = (SELECT MIN(o.id))", "1\n2"),
    ] {
        assert_eq!(c.run(q).await, is, "{q}");
    }
    assert!(c.run("SELECT id, (SELECT SUM(o.a)) FROM o").await.starts_with("1140 "));
    assert!(c.run("SELECT o.id FROM o ORDER BY (SELECT SUM(o.a))").await.starts_with("3029 "));
}

/// What 8.4.13 answers. MariaDB's JDBC driver joins `@@sql_mode` and a literal whatever collation it speaks.
#[tokio::test]
async fn variables_and_literals_join_in_every_collation() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (d VARCHAR(9)); INSERT INTO t VALUES ('abc'),('É')").await;
    for collation in ["utf8mb4_unicode_ci", "utf8mb4_general_ci", "utf8mb4_bin", "utf8mb4_0900_ai_ci"] {
        for (q, is) in [
            (&*format!("SET NAMES utf8mb4 COLLATE {collation}"), "ok 0"),
            ("SET sql_mode = ''", "ok 0"),
            ("SET autocommit = 1, sql_mode = CONCAT(@@sql_mode, ',STRICT_TRANS_TABLES')", "ok 0"),
            ("SELECT @@sql_mode, @@sql_mode = 'strict_trans_tables'", "STRICT_TRANS_TABLES|1"),
            ("SELECT COLLATION(@@sql_mode), COERCIBILITY(@@version), COERCIBILITY(@@autocommit), COERCIBILITY(UUID())", "utf8mb3_general_ci|3|5|4"),
            ("SELECT d FROM t UNION SELECT 'x' ORDER BY 1", "abc\nÉ\nx"),
        ] {
            assert_eq!(c.run(q).await, is, "{q} in {collation}");
        }
    }
    let made = c.run("CREATE TABLE m AS SELECT CONCAT('a', 1) a, 'x' b, IFNULL('a', 'b') c, 1 / 2 d; SHOW CREATE TABLE m").await;
    for line in ["`a` varchar(3) DEFAULT NULL", "`b` varchar(1) NOT NULL DEFAULT ''", "`c` varchar(1) NOT NULL DEFAULT ''", "`d` decimal(5,4) DEFAULT NULL"] {
        assert!(made.contains(line), "{line} in {made}");
    }
    // A number has all its digits as a text, and they fit the column that is made for them.
    c.run("CREATE TABLE f (id INT PRIMARY KEY, d DOUBLE, g FLOAT); INSERT INTO f VALUES (1, -1.7976931348623157e308, -3.40282e38), (2, -2.2250738585072014e-308, -1.17549e-38), (3, -1.2345678901234568e-15, -1.23457e-15), (4, -0.00012345678901234567, -0.0000123457)").await;
    let texts = "CAST(d AS CHAR) a, CAST(d + 0 AS CHAR) b, CAST(d AS BINARY) c, CAST(g AS CHAR) d, CAST(g + 0 AS BINARY) e FROM f";
    assert_eq!(c.run(&format!("CREATE TABLE ft SELECT id, {texts}")).await, "ok 4");
    assert_eq!(c.run("SELECT a, b, c, d, e FROM ft ORDER BY id").await, c.run(&format!("SELECT {texts} ORDER BY id")).await);
}

/// What 8.4.13 answers: an index of expressions is found where a query says them, and nobody sees its columns.
#[tokio::test]
async fn indexes_of_expressions_are_used_and_seen_as_written() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE f (id INT PRIMARY KEY, a INT, b VARCHAR(20), d DATETIME, j JSON, KEY f1 ((a + 1)), UNIQUE f2 ((lower(b))), KEY f3 (a, (a * 2) DESC), KEY f4 ((DATE(d))), KEY f5 ((CAST(j->>'$.k' AS CHAR(9)))))").await;
    assert_eq!(
        c.run("SHOW CREATE TABLE f").await,
        "f|CREATE TABLE `f` (\n  `id` int NOT NULL,\n  `a` int DEFAULT NULL,\n  `b` varchar(20) DEFAULT NULL,\n  `d` datetime DEFAULT NULL,\n  `j` json DEFAULT NULL,\n  PRIMARY KEY (`id`),\n  UNIQUE KEY `f2` ((lower(`b`))),\n  KEY `f1` (((`a` + 1))),\n  KEY `f3` (`a`,((`a` * 2)) DESC),\n  KEY `f4` ((cast(`d` as date))),\n  KEY `f5` ((cast(json_unquote(json_extract(`j`,_utf8mb4'$.k')) as char(9) charset utf8mb4)))\n) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_0900_ai_ci"
    );
    assert_eq!(c.run("INSERT INTO f VALUES (1, 5, 'Ab', '2024-05-05 10:00', '{\"k\": \"x\"}'), (2, 7, 'q', '2024-06-05 10:00', NULL), (3, NULL, NULL, NULL, NULL)").await, "ok 3");
    for n in 4..200 {
        c.run(&format!("INSERT INTO f (id, a, b) VALUES ({n}, {n}, 'r{n}')")).await;
    }
    for (q, is) in [
        ("SELECT * FROM f WHERE id = 1", "1|5|Ab|2024-05-05 10:00:00|{\"k\": \"x\"}"),
        ("SELECT id FROM f WHERE a + 1 = 6 ORDER BY id", "1\n5"),
        ("SELECT id FROM f WHERE lower(b) = 'ab'", "1"),
        ("SELECT id FROM f WHERE DATE(d) BETWEEN '2024-06-01' AND '2024-06-30'", "2"),
        ("SELECT id FROM f WHERE CAST(j->>'$.k' AS CHAR(9)) = 'x'", "1"),
        ("SELECT a + 1 FROM f WHERE a + 1 > 198 ORDER BY a + 1 DESC", "200\n199"),
        ("SELECT x.id FROM f x JOIN f y ON x.a + 1 = y.id WHERE y.id = 8 ORDER BY 1", "2\n7"),
        ("INSERT INTO f (id, b) VALUES (900, 'AB')", "1062 Duplicate entry 'ab' for key 'f.f2'"),
        ("UPDATE f SET a = 9000 WHERE a + 1 = 6", "ok 2"),
        ("SELECT COUNT(*) FROM f WHERE a + 1 = 9001", "2"),
        ("DELETE FROM f WHERE a + 1 = 9001 AND id > 1", "ok 1"),
        ("SELECT COLUMN_NAME, EXPRESSION, INDEX_NAME FROM information_schema.STATISTICS WHERE TABLE_NAME = 'f' AND INDEX_NAME = 'f3'", "a|NULL|f3\nNULL|(`a` * 2)|f3"),
        ("SELECT COUNT(*) FROM information_schema.COLUMNS WHERE TABLE_NAME = 'f'", "5"),
        ("ALTER TABLE f DROP COLUMN a", "3837 Column 'a' has a functional index dependency and cannot be dropped or renamed."),
        ("ALTER TABLE f CHANGE a aa INT", "3837 Column 'a' has a functional index dependency and cannot be dropped or renamed."),
        ("ALTER TABLE f ADD KEY ((a))", "3762 Functional index on a column is not supported. Consider using a regular index instead."),
        ("ALTER TABLE f ADD PRIMARY KEY ((a + 1))", "1068 Multiple primary key defined"),
        ("ALTER TABLE f ADD KEY ((rand()))", "3758 Expression of functional index 'functional_index' contains a disallowed function."),
        ("ALTER TABLE f ADD KEY ((j->'$.k'))", "3753 Cannot create a functional index on a function that returns a JSON or GEOMETRY value."),
        ("ALTER TABLE f ADD KEY ((j->>'$.k'))", "3757 Cannot create a functional index on an expression that returns a BLOB or TEXT. Please consider using CAST."),
        ("ALTER TABLE f ADD KEY ((zz + 1))", "1054 Unknown column 'zz' in 'functional index'"),
        ("ALTER TABLE f ADD COLUMN g INT AS (rand())", "3763 Expression of generated column 'g' contains a disallowed function: rand."),
        ("ALTER TABLE f ADD CHECK (a > rand())", "3814 An expression of a check constraint 'f_chk_1' contains disallowed function: rand."),
        ("ALTER TABLE f MODIFY a BIGINT", "ok 198"),
        ("SELECT id FROM f WHERE a + 1 = 9001", "1"),
        ("ALTER TABLE f ADD e INT DEFAULT 4, ADD KEY ((e + a), id)", "ok 0"),
        ("SELECT id FROM f WHERE e + a = 11 ORDER BY id", "2\n7"),
        ("SELECT e, id FROM f WHERE id = 2", "4|2"),
        ("ALTER TABLE f DROP KEY f1, DROP KEY f3, DROP KEY functional_index, DROP COLUMN a", "ok 0"),
        ("SELECT * FROM f WHERE id = 2", "2|q|2024-06-05 10:00:00|NULL|4"),
    ] {
        assert_eq!(c.run(q).await, is, "{q}");
    }
    c.run("CREATE TABLE g LIKE f").await;
    assert!(c.run("SHOW CREATE TABLE g").await.contains("UNIQUE KEY `f2` ((lower(`b`)))"));
    // By the index: the key is in the plan.
    for (q, key) in [("lower(b) = 'r50'", "f2"), ("DATE(d) = '2024-05-05'", "f4"), ("CAST(j->>'$.k' AS CHAR(9)) = 'x'", "f5")] {
        let plan = c.run(&format!("EXPLAIN SELECT * FROM f FORCE INDEX ({key}) WHERE {q}")).await;
        assert!(plan.contains(&format!("|{key}|")) && plan.contains("const"), "{q}: {plan}");
    }
}

/// What 8.4.13 answers.
#[tokio::test]
async fn texts_that_do_not_mix_are_refused() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE m (n INT, l VARCHAR(9) CHARACTER SET latin1, u VARCHAR(9), g VARCHAR(9) COLLATE utf8mb4_general_ci); INSERT INTO m VALUES (1, 'a', 'b', 'c')").await;
    let latin = "Illegal mix of collations (latin1_swedish_ci,IMPLICIT) and (utf8mb4_0900_ai_ci,COERCIBLE) for operation";
    for (q, is) in [
        ("SELECT CASE WHEN n THEN l ELSE 'abc' END FROM m", "a".to_string()),
        ("SELECT CASE WHEN n THEN l ELSE 'é' END FROM m", "a".into()),
        ("SELECT CASE WHEN n THEN l ELSE '漢' END FROM m", format!("1267 {latin} 'case'")),
        ("SELECT l = '漢' FROM m", format!("1267 {latin} '='")),
        ("SELECT l = CONCAT(n, 'x') FROM m", "0".into()),
        ("SELECT CONCAT(u, g) x FROM m UNION SELECT 1", "1271 Illegal mix of collations for operation 'UNION'".into()),
        ("SELECT COUNT(*) FROM m ORDER BY u", "1".into()),
        ("SELECT COUNT(*) FROM m ORDER BY zz", "1054 Unknown column 'zz' in 'order clause'".into()),
    ] {
        assert_eq!(c.run(q).await, is, "{q}");
    }
}

/// A long list is looked up: with NULL in it, with texts of a collation, and with values that aren't alike.
#[tokio::test]
async fn long_lists_find_what_short_ones_do() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE l (id INT PRIMARY KEY, n INT, s VARCHAR(9), d DATE); INSERT INTO l VALUES (1, 5, 'Ab', '2024-01-02'), (2, 6, 'x', '2024-01-03'), (3, NULL, NULL, NULL), (4, 70, 'y', '2024-02-01')").await;
    let many = (100..120).map(|n| n.to_string()).collect::<Vec<_>>().join(", ");
    for (on, is) in [
        (format!("n IN (5, {many})"), "1"),
        (format!("n IN (5, NULL, {many})"), "1"),
        (format!("n NOT IN (5, {many})"), "2\n4"),
        (format!("n NOT IN (5, NULL, {many})"), ""),
        (format!("n IN ('5', 6.0, {many})"), "1\n2"),
        (format!("s IN ('ab', 'X', '{}')", many.replace(", ", "', '")), "1\n2"),
        (format!("d IN ('2024-01-03', '2024-02-01', '{}')", (10..28).map(|d| format!("2023-01-{d}")).collect::<Vec<_>>().join("', '")), "2\n4"),
        (format!("n + 1 IN (6, {many})"), "1"),
    ] {
        assert_eq!(c.run(&format!("SELECT id FROM l WHERE {on} ORDER BY id")).await, is, "{on}");
    }
}

/// The values of a DISTINCT and the rows of a window that are more than a statement may keep in memory: the answers are those of
/// one that may keep them all.
#[tokio::test]
async fn distinct_values_and_windows_need_no_more_memory_than_there_is() {
    let (small, large) = (Server::with(|o| (o.statement_memory, o.statement_most) = (64 << 10, 1 << 20)).await, Server::start().await);
    let (mut a, mut b) = (small.connect(Some("test")).await, large.connect(Some("test")).await);
    for c in [&mut a, &mut b] {
        c.run("CREATE TABLE t (id INT PRIMARY KEY, g INT, n INT, r DOUBLE, s VARCHAR(60) COLLATE utf8mb4_0900_ai_ci, at TIMESTAMP)").await;
        c.run("SET cte_max_recursion_depth = 20000, time_zone = '+00:00', group_concat_max_len = 15000").await;
        // (The hours in which the clocks of Berlin go back are in it.)
        let rows = "WITH RECURSIVE q AS (SELECT 0 n UNION ALL SELECT n + 1 FROM q WHERE n < 5999) SELECT n, n % 5, IF(n % 40 = 0, NULL, n * 7919 % 4500), n * 7919 % 4501 / 7, \
                    CONCAT(IF(n % 3, 'someone.', 'SomeOne.'), n * 31 % 4999, '@example.com'), TIMESTAMP '2024-10-26 00:00:00' + INTERVAL n * 20 SECOND FROM q";
        assert_eq!(c.run(&format!("INSERT INTO t {rows}")).await, "ok 6000");
        c.run("SET time_zone = 'Europe/Berlin'").await;
    }
    let windows = |over: &str, of: &str| format!("SELECT COUNT(*), BIT_XOR(CRC32(CONCAT_WS(',', id, {}))), MAX(a), MAX(b) FROM (SELECT id, {of} FROM t WINDOW w AS ({over})) x", if of.contains(" c") { "a, b, c" } else { "a, b" });
    let mut asked: Vec<String> = [
        "SELECT COUNT(DISTINCT s), COUNT(DISTINCT id), COUNT(DISTINCT n, g), SUM(DISTINCT n), AVG(DISTINCT n), SUM(DISTINCT r), COUNT(*) FROM t",
        "SELECT g, COUNT(DISTINCT s), SUM(DISTINCT n), COUNT(n), MAX(DISTINCT s) FROM t GROUP BY g ORDER BY g",
        "SELECT g, id % 3 k, COUNT(DISTINCT s), COUNT(DISTINCT n) FROM t GROUP BY g, k WITH ROLLUP",
        "SELECT id % 2000 k, COUNT(DISTINCT s), COUNT(DISTINCT n) FROM t GROUP BY k ORDER BY k",
        "SELECT MD5(GROUP_CONCAT(DISTINCT s)), MD5(GROUP_CONCAT(DISTINCT s, g ORDER BY n DESC, id SEPARATOR '')), MD5(GROUP_CONCAT(s ORDER BY n, id)), MD5(GROUP_CONCAT(DISTINCT n)) FROM t",
        "SELECT g, MD5(GROUP_CONCAT(DISTINCT LEFT(s, 12))) FROM t GROUP BY g ORDER BY g; SHOW WARNINGS",
        // (Each group has fewer rows than it looks at by itself.)
        "SET group_concat_max_len = 200; SELECT id % 20 k, MD5(GROUP_CONCAT(s ORDER BY n DESC, id)), MD5(GROUP_CONCAT(DISTINCT s, n ORDER BY s, id)), COUNT(*) FROM t GROUP BY k ORDER BY k",
    ].map(str::to_string).into();
    for (over, of) in [
        ("ORDER BY id", "SUM(n) OVER w a, AVG(r) OVER w b, MIN(s) OVER w c"),
        ("ORDER BY n", "SUM(id) OVER w a, COUNT(n) OVER w b, LAST_VALUE(n) OVER w c"),
        ("ORDER BY n DESC", "RANK() OVER w a, DENSE_RANK() OVER w b, CUME_DIST() OVER w c"),
        ("ORDER BY id", "ROW_NUMBER() OVER w a, NTILE(7) OVER w b, PERCENT_RANK() OVER w c"),
        ("ORDER BY id", "LAG(s, 3, 'none') OVER w a, LEAD(n, 2500) OVER w b, NTH_VALUE(s, 9) OVER w c"),
        ("", "SUM(n) OVER w a, COUNT(*) OVER w b, MAX(s) OVER w c"),
        ("PARTITION BY id < 4500", "SUM(n) OVER w a, COUNT(*) OVER w b, FIRST_VALUE(g) OVER w c"),
        ("ORDER BY id ROWS BETWEEN 3 PRECEDING AND 2 FOLLOWING", "SUM(n) OVER w a, MIN(s) OVER w b, FIRST_VALUE(n) OVER w c"),
        ("ORDER BY id ROWS BETWEEN 5 FOLLOWING AND 7 FOLLOWING", "SUM(n) OVER w a, COUNT(*) OVER w b, LAST_VALUE(s) OVER w c"),
        ("ORDER BY id ROWS BETWEEN UNBOUNDED PRECEDING AND 4 PRECEDING", "SUM(n) OVER w a, COUNT(*) OVER w b"),
        ("ORDER BY n RANGE BETWEEN 9 PRECEDING AND 5 FOLLOWING", "SUM(id) OVER w a, COUNT(*) OVER w b, FIRST_VALUE(n) OVER w c"),
        ("ORDER BY n DESC RANGE BETWEEN 9 PRECEDING AND 5 PRECEDING", "SUM(id) OVER w a, COUNT(*) OVER w b, NTH_VALUE(n, 2) OVER w c"),
        ("ORDER BY at RANGE BETWEEN INTERVAL 10 MINUTE PRECEDING AND INTERVAL 1 MINUTE FOLLOWING", "SUM(id) OVER w a, COUNT(*) OVER w b, FIRST_VALUE(id) OVER w c"),
        ("ORDER BY n RANGE BETWEEN UNBOUNDED PRECEDING AND 100 FOLLOWING", "SUM(id) OVER w a, COUNT(*) OVER w b"),
    ] {
        asked.push(windows(over, of));
    }
    let mut wrong = Vec::new();
    for sql in asked {
        let (x, y) = (a.run(&sql).await, b.run(&sql).await);
        if x != y || y.contains(" SQL syntax") || y.starts_with("1235 ") {
            wrong.push(format!("{sql}\n{}\n---\n{}", x.chars().take(300).collect::<String>(), y.chars().take(300).collect::<String>()));
        }
        assert_eq!((small.work.used(), large.work.used()), ((0, 0), (0, 0)), "{sql}");
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
    // A long frame that moves is much work for each row. It ends when its time is over.
    let began = std::time::Instant::now();
    let moves = "SELECT MAX(a) FROM (SELECT MIN(s) OVER (ORDER BY id ROWS 3000 PRECEDING) a FROM t) x";
    assert!(a.run(&format!("SET max_execution_time = 200; {moves}")).await.starts_with("ok 0\n3024 "));
    assert!(began.elapsed() < std::time::Duration::from_secs(5) && small.work.used() == (0, 0));
}

/// Sums, counts and averages of frames that move are those that a subquery makes of the same rows, in memory and on disk.
#[tokio::test]
async fn a_frame_that_moves_has_the_sum_of_its_rows() {
    let (small, large) = (Server::with(|o| (o.statement_memory, o.statement_most) = (32 << 10, 1 << 20)).await, Server::start().await);
    let (mut a, mut b) = (small.connect(Some("test")).await, large.connect(Some("test")).await);
    for c in [&mut a, &mut b] {
        c.run("CREATE TABLE t (id INT PRIMARY KEY, g INT, n INT, u BIGINT UNSIGNED, d DECIMAL(40,9), KEY (g))").await;
        // (Runs of NULLs, so that a frame has nothing else.)
        let rows = "WITH RECURSIVE q AS (SELECT 0 k UNION ALL SELECT k + 1 FROM q WHERE k < 799) SELECT k, k DIV 3 * 2, IF(k DIV 20 % 4 = 0, NULL, k * 7919 % 1000 - 500), 18446744073709551615 - k, \
                    IF(k % 2, 1, -1) * (k * 104729 % 1000003) * 1000000007 / 1024 FROM q";
        assert_eq!(c.run(&format!("INSERT INTO t {rows}")).await, "ok 800");
    }
    let edge = |n: i32| match n {
        0 => "CURRENT ROW".to_string(),
        n if n < 0 => format!("{} PRECEDING", -n),
        n => format!("{n} FOLLOWING"),
    };
    let what = |over: &str| ["COUNT(*)", "COUNT(n)", "SUM(n)", "AVG(n)", "SUM(u)", "SUM(d)", "AVG(d)"].map(|f| format!("{f} {over}")).join(", ");
    for (from, to) in [(-3, 0), (-1, 1), (0, 5), (2, 4), (-9, -7), (3, 1), (-1, -4), (-300, 200), (0, 100_000)] {
        for (unit, by) in [("ROWS", "id"), ("RANGE", "g")] {
            if unit == "RANGE" && from > to {
                continue;
            }
            let windows = format!("SELECT id, {} FROM t WINDOW w AS (ORDER BY {by} {unit} BETWEEN {} AND {}) ORDER BY id", what("OVER w"), edge(from), edge(to));
            let sums = format!("SELECT t.id, s.* FROM t, LATERAL (SELECT {} FROM t x WHERE x.{by} BETWEEN t.{by} + {from} AND t.{by} + {to}) s ORDER BY t.id", what(""));
            let is = b.run(&sums).await;
            assert_eq!(is.lines().count(), 800, "{sums}: {is}");
            for c in [&mut a, &mut b] {
                let said = c.run(&windows).await;
                let other = said.lines().zip(is.lines()).find(|(x, y)| x != y);
                assert!(said.lines().count() == 800 && other.is_none(), "{windows}: {other:?}");
            }
        }
    }
}

/// A function whose value is known as the rows go by has the value it has from the whole partition, which LEAD asks for beside it: in
/// memory and on disk, where many rows are equal in the order and where none are.
#[tokio::test]
async fn functions_say_the_same_of_rows_that_go_by() {
    let (small, large) = (Server::with(|o| (o.statement_memory, o.statement_most) = (16 << 10, 1 << 20)).await, Server::start().await);
    let (mut a, mut b) = (small.connect(Some("test")).await, large.connect(Some("test")).await);
    for c in [&mut a, &mut b] {
        c.run("CREATE TABLE t (id INT PRIMARY KEY, g INT, n INT, r DOUBLE, f FLOAT, s VARCHAR(60), d DECIMAL(20,4), x INT)").await;
        let rows = "WITH RECURSIVE q AS (SELECT 0 n UNION ALL SELECT n + 1 FROM q WHERE n < 399) SELECT n, IF(n < 250, 1, n % 7), IF(n % 20 = 0, NULL, n * 7919 % 450), n * 7919 % 451 / 7, n / 3, \
                    REPEAT(CONCAT('someone.', n * 31 % 499), 3), n * 31 % 997 / 16, n DIV 150 FROM q";
        assert_eq!(c.run(&format!("INSERT INTO t {rows}")).await, "ok 400");
    }
    let of = [
        "SUM(n) OVER w, AVG(d) OVER w, COUNT(n) OVER w, COUNT(*) OVER w", "SUM(r) OVER w, MIN(s) OVER w, MAX(f) OVER w, STDDEV(n) OVER w", "MD5(JSON_ARRAYAGG(id) OVER w)", "ROW_NUMBER() OVER w, RANK() OVER w, DENSE_RANK() OVER w",
        "LAG(s) OVER w, LAG(n, 3, -1) OVER w, LAG(d, 0) OVER w, LAG(id, 200, id) OVER w, LAG(f, 7, r) OVER w", "FIRST_VALUE(s) OVER w, FIRST_VALUE(n) OVER w, SUM(id) OVER w, RANK() OVER w, LAG(id, 2) OVER w",
    ];
    // (Where the order leaves rows equal, which of them comes first is the same each time.)
    for over in ["ORDER BY id", "ORDER BY x", "ORDER BY n DESC, id", "", "PARTITION BY g", "PARTITION BY g ORDER BY n", "PARTITION BY x, g ORDER BY r DESC, s", "PARTITION BY id", "ORDER BY n ROWS UNBOUNDED PRECEDING",
        "PARTITION BY g ORDER BY id ROWS UNBOUNDED PRECEDING", "PARTITION BY x ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING", "ORDER BY g RANGE BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING"]
    {
        for of in of {
            let sql = |more: &str| format!("SELECT id, {of}{more} FROM t WINDOW w AS ({over}) ORDER BY id");
            let whole = sql(", LEAD(id) OVER w");
            let is: Vec<String> = b.run(&whole).await.lines().map(|l| l.rsplit_once('|').map_or(l, |(l, _)| l).to_string()).collect();
            assert_eq!(is.len(), 400, "{whole}: {is:?}");
            for c in [&mut a, &mut b] {
                let said = c.run(&sql("")).await;
                let other = said.lines().zip(&is).find(|(x, y)| x != y);
                assert!(said.lines().count() == 400 && other.is_none(), "{}: {other:?}", sql(""));
            }
            assert_eq!((small.work.used(), large.work.used()), ((0, 0), (0, 0)), "{}", sql(""));
        }
    }
}

/// Many rows in many partitions, and many in one: what doesn't fit in memory is on disk.
#[tokio::test]
async fn windows_over_more_rows_than_fit_in_memory() {
    let s = Server::with(|o| o.statement_memory = 64 << 10).await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE w (id INT PRIMARY KEY, g INT, v INT)").await;
    c.run("INSERT INTO w WITH RECURSIVE r AS (SELECT 1 n UNION ALL SELECT n + 1 FROM r WHERE n < 900) SELECT n, n % 7, 1000 - n FROM r").await;
    c.run("INSERT INTO w SELECT id + 900, g, v FROM w; INSERT INTO w SELECT id + 1800, g, v FROM w").await;
    for (q, is) in [
        ("SELECT SUM(r), MAX(r), SUM(s) FROM (SELECT ROW_NUMBER() OVER (PARTITION BY g ORDER BY v, id) r, SUM(1) OVER (PARTITION BY g ORDER BY id) s FROM w) q", "927528|516|927528"),
        ("SELECT id, r, l FROM (SELECT id, ROW_NUMBER() OVER (ORDER BY v DESC, id DESC) r, LAG(id) OVER (ORDER BY id) l FROM w) q WHERE r < 4 ORDER BY r", "2701|1|2700\n1801|2|1800\n901|3|900"),
    ] {
        assert_eq!(c.run(q).await, is, "{q}");
    }
}

/// `max_execution_time` ends a SELECT, wherever it is at work, and nothing else.
#[tokio::test]
async fn a_query_ends_when_its_time_is_over() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY); INSERT INTO t WITH RECURSIVE q AS (SELECT 1 n UNION ALL SELECT n + 1 FROM q WHERE n < 900) SELECT n FROM q").await;
    let late = "3024 Query execution was interrupted, maximum statement execution time exceeded";
    let long = "SELECT COUNT(*) FROM t a, t b, t c WHERE a.id + b.id + c.id = 1";
    let began = std::time::Instant::now();
    assert_eq!(c.run(&format!("SET max_execution_time = 50; {long}")).await, format!("ok 0\n{late}"));
    assert_eq!(c.run(&format!("SET max_execution_time = 0; {}", long.replace("SELECT", "SELECT /*+ MAX_EXECUTION_TIME(50) */"))).await, format!("ok 0\n{late}"));
    assert!(began.elapsed() < std::time::Duration::from_secs(5));
    assert_eq!(c.run("SET max_execution_time = 400; DO SLEEP(0.5); SELECT 1").await, "ok 0\nok 0\n1");
}

/// What 8.4.13 answers. Reads of a statement that sets or changes something lock the rows and take no snapshot.
#[tokio::test]
async fn reads_for_a_change_lock_and_take_no_snapshot() {
    let s = Server::start().await;
    let (mut c, mut other) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
    c.run("CREATE TABLE a (id INT PRIMARY KEY, v INT); CREATE TABLE b (id INT PRIMARY KEY, v INT); CREATE TABLE z (n INT); INSERT INTO a VALUES (1, 1), (2, 2); INSERT INTO b VALUES (1, 1)").await;
    other.run("SET innodb_lock_wait_timeout = 1").await;
    let waits = "1205 Lock wait timeout exceeded; try restarting transaction";
    for (level, first, locks) in [
        ("REPEATABLE READ", "SET @n = (SELECT v FROM a WHERE id = 1)", true),
        ("REPEATABLE READ", "DO (SELECT v FROM a WHERE id = 1)", true),
        ("REPEATABLE READ", "INSERT INTO z SELECT v FROM a WHERE id = 1", true),
        ("REPEATABLE READ", "UPDATE b SET v = 5 WHERE id = (SELECT v FROM a WHERE id = 1)", true),
        ("REPEATABLE READ", "SELECT v FROM a WHERE id = 1 INTO @n", false),
        ("READ COMMITTED", "SET @n = (SELECT v FROM a WHERE id = 1)", true),
        ("READ COMMITTED", "INSERT INTO z SELECT v FROM a WHERE id = 1", false),
        ("READ COMMITTED", "DELETE FROM b WHERE id = (SELECT v FROM a WHERE id = 1)", true),
    ] {
        let what = format!("{first} at {level}");
        c.run(&format!("SET SESSION TRANSACTION ISOLATION LEVEL {level}; BEGIN")).await;
        assert!(c.run(first).await.starts_with("ok"), "{what}");
        assert_eq!(other.run("UPDATE a SET v = v WHERE id = 1").await, if locks { waits } else { "ok 0" }, "{what}");
        other.run("INSERT INTO a VALUES (3, 3)").await;
        // Seen by the first plain read, unless that was there already.
        let seen = if first.starts_with("SELECT") { "2" } else { "3" };
        assert_eq!(c.run("SELECT COUNT(*) FROM a").await, seen, "{what}");
        c.run("ROLLBACK").await;
        other.run("DELETE FROM a WHERE id = 3").await;
    }
    for (sql, is) in [
        ("CREATE TABLE p (id INT PRIMARY KEY, up INT, d DATE, KEY d (d)); INSERT INTO p (id, d) VALUES (1, '2024-01-01')", "ok 0\nok 1"),
        ("UPDATE p x JOIN p y ON y.up = x.id SET x.id = x.id + 1, y.up = 3", "1706 Primary key/partition key update is not allowed since the table is updated both as 'x' and 'y'."),
        ("UPDATE p x JOIN p y ON y.up = x.id SET x.id = x.id + 1", "ok 0"),
        ("SELECT id FROM p WHERE d IN ('x', '2024-01-01')", "1"),
    ] {
        assert_eq!(c.run(sql).await, is, "{sql}");
    }
}

/// What 8.4.13 says of constants beside dates and numbers.
#[tokio::test]
async fn constants_beside_columns() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, d DATE, dt DATETIME, i INT, c VARCHAR(20)); CREATE TABLE e LIKE t; CREATE TABLE z (n INT)").await;
    c.run("INSERT INTO t VALUES (1, '2024-02-01', '2024-02-01', 1, 'a'), (2, '2024-02-29', '2024-02-29 12:00:00', 2, 'b'), (3, '2024-03-01', '2024-03-01', 3, 'c'), (4, NULL, NULL, NULL, NULL)").await;
    let (day, garbage) = ("1525 Incorrect DATE value: '2024-02-30'", "1525 Incorrect DATE value: 'garbage'");
    for key in ["", "ALTER TABLE t ADD KEY (d), ADD KEY (dt), ADD KEY (i)"] {
        if !key.is_empty() {
            c.run(key).await;
        }
        for (filter, is) in [
            // A number loses what the column doesn't keep.
            ("d = 20240229120000", "2"), ("d <=> 20240229120000", "2"), ("d < 20240229120000", "1"), ("d >= 20240229120000", "2,3"),
            ("d = 20240229235959.9", "3"), ("(d, id) = (20240229120000, 2)", "2"), ("DATE(d) = 20240229120000", "NULL"), ("d = '20240229120000'", "NULL"),
            ("d IN (20240229120000)", "2"), ("d IN (20240229120000, 1)", "NULL"), ("d IN (20240201, 20240229120000)", "1,2"),
            ("d BETWEEN 20240229120000 AND 20240301", "2,3"), ("d BETWEEN 20240229120000 AND 99999999", "NULL"), ("d BETWEEN 20240229120000 AND '2024-03-01'", "2,3"),
            ("dt = 20240229120000.4", "2"), ("dt = 20240229120000.5", "NULL"), ("dt = '2024-02-29 12:00:00.4'", "NULL"),
            // A text that is no date.
            ("d < '2024-02-30'", day), ("0 AND d = 'garbage'", garbage), ("DATE(d) = 'garbage'", garbage), ("d IN ('garbage')", garbage), ("(d, id) = ('garbage', 1)", garbage),
            ("NULLIF(d, 'garbage') IS NULL", garbage), ("d IN ('2024-02-30', '2024-02-29')", "2"), ("d NOT IN ('garbage', '2024-02-29')", "1,3"),
            ("(d, id) IN (('garbage', 1), ('2024-02-29', 2))", "2"), ("CASE d WHEN 'garbage' THEN 1 ELSE 0 END", "NULL"),
            ("d BETWEEN '2024-02-01' AND '2024-02-30'", "NULL"), ("d NOT BETWEEN '2024-02-30' AND '2024-03-01'", "NULL"), ("d BETWEEN 'garbage' AND '2024-03-01'", "1,2,3"),
        ] {
            assert_eq!(c.run(&format!("SELECT GROUP_CONCAT(id ORDER BY id) FROM t WHERE {filter}")).await, is, "{filter} {key}");
        }
    }
    assert_eq!(c.run("SELECT COUNT(*) FROM e WHERE d = 'garbage'").await, garbage);
    assert_eq!(c.run("PREPARE p FROM 'SELECT 1 FROM e WHERE d = ''garbage'''").await, garbage);
    assert_eq!(c.run("PREPARE p FROM 'SELECT COUNT(*) FROM t WHERE d = ?'; SET @g = 'garbage', @n = 20240229120000; EXECUTE p USING @g; EXECUTE p USING @n").await, "ok 0\nok 0\n0\n0");
    // Where something changes it is another error, also when there is no row to look at.
    let date = "1292 Incorrect date value: 'garbage' for column 'd' at row 1";
    let number = "1292 Truncated incorrect DOUBLE value: 'x'";
    for (filter, is) in [
        ("d = 'garbage'", date), ("d IN ('garbage', '2024-02-29')", date), ("dt = '2024-02-30'", "1292 Incorrect datetime value: '2024-02-30' for column 'dt' at row 1"),
        ("d = '2024-02-29x'", "1292 Incorrect date value: '2024-02-29x' for column 'd' at row 1"), ("DATE(d) = 'garbage'", "1292 Truncated incorrect date value: 'garbage'"),
        ("d = 20240229120000", "ok 0"), ("i = 'x'", number), ("i > 'x'", number), ("id = 77 AND i = 'x'", number), ("i NOT IN ('x', '1')", number),
        ("i = ''", "ok 0"), ("i = ' 1 '", "ok 0"), ("i = '1.5'", "ok 0"), ("i BETWEEN 'x' AND '2'", "ok 0"), ("i + 0 = 'x'", "ok 0"),
    ] {
        for sql in ["UPDATE e SET c = c WHERE", "DELETE FROM e WHERE", "INSERT INTO z SELECT id FROM e WHERE"] {
            assert_eq!(c.run(&format!("{sql} {filter}")).await, is, "{sql} {filter}");
        }
    }
    assert_eq!(c.run("UPDATE t SET c = c WHERE d BETWEEN '2024-02-01' AND 'garbage'").await, date);
    assert_eq!(c.run("UPDATE IGNORE t SET c = c WHERE d = 'garbage'").await, garbage);
    assert_eq!(c.run("UPDATE IGNORE e SET c = c WHERE i = 'x'").await, "ok 0");
    // An aggregate of constants gives way to a column's collation as they do.
    c.run("CREATE TABLE u (c VARCHAR(10) COLLATE utf8mb4_unicode_ci); INSERT INTO u VALUES ('a')").await;
    for made in ["MAX('b')", "GROUP_CONCAT('b')", "FIRST_VALUE('b') OVER ()", "MAX('b') OVER ()"] {
        assert_eq!(c.run(&format!("SELECT c FROM u UNION SELECT {made}")).await, "a\nb", "{made}");
    }
}

/// An index of an expression changes no answer: not of a row that isn't there, nor of a moment in another time
/// zone, nor of what is computed further.
#[tokio::test]
async fn an_index_of_an_expression_changes_no_answer() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("SET time_zone = '+00:00'; CREATE TABLE p (id INT PRIMARY KEY, nick VARCHAR(20), t TIMESTAMP NULL, d DECIMAL(10, 2), n INT); CREATE TABLE q (id INT PRIMARY KEY); INSERT INTO q VALUES (1), (2), (3)").await;
    c.run("INSERT INTO p VALUES (1, 'ann', '2024-03-01 23:30:00', 10, 3), (2, NULL, '2024-03-02 10:00:00', 20, 3), (4, 'x', '2024-03-03 01:00:00', 100, 3)").await;
    for keys in ["", "ALTER TABLE p ADD KEY ((IFNULL(nick, 'nobody'))), ADD KEY ((d / n)), ADD g VARCHAR(20) AS (IFNULL(nick, 'nobody')), ADD KEY (g)", "CREATE INDEX kd ON p ((DATE(t))); CREATE INDEX kh ON p ((HOUR(t)))"] {
        c.run("SET time_zone = '+00:00'").await;
        c.run(keys).await;
        c.run("SET time_zone = '+09:00'").await;
        for (q, is) in [
            ("SELECT q.id, IFNULL(p.nick, 'nobody') FROM q LEFT JOIN p ON p.id = q.id ORDER BY q.id", "1|ann\n2|nobody\n3|nobody"),
            ("SELECT q.id FROM q LEFT JOIN p ON p.id = q.id WHERE IFNULL(p.nick, 'nobody') = 'nobody' ORDER BY q.id", "2\n3"),
            ("SELECT q.id, IFNULL(p.nick, 'nobody') FROM q LEFT JOIN p ON p.id = q.id ORDER BY IFNULL(p.nick, 'nobody'), q.id", "1|ann\n2|nobody\n3|nobody"),
            ("SELECT id FROM p WHERE IFNULL(nick, 'nobody') = 'nobody'", "2"),
            ("SELECT IFNULL(nick, 'nobody') FROM p ORDER BY IFNULL(nick, 'nobody')", "ann\nnobody\nx"),
            ("SELECT SUM(d / n * n) FROM p", "130.000000"),
            ("SELECT id, DATE(t), HOUR(t) FROM p ORDER BY id", "1|2024-03-02|8\n2|2024-03-02|19\n4|2024-03-03|10"),
            ("SELECT id FROM p WHERE DATE(t) = '2024-03-02' ORDER BY id", "1\n2"),
            ("SELECT id FROM p WHERE HOUR(t) = 8", "1"),
        ] {
            assert_eq!(c.run(q).await, is, "{q} after {keys:?}");
        }
    }
}

/// What 8.4.13 answers. A program's SELECT never locks; what else it computes reads as the statement around it does.
#[tokio::test]
async fn reads_of_programs_lock_as_the_statement_around_them() {
    let s = Server::start().await;
    let (mut c, mut other) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
    c.run("CREATE TABLE a (id INT PRIMARY KEY, v INT); INSERT INTO a VALUES (1, 1), (2, 2); CREATE TABLE g (id INT, w INT); CREATE TABLE h (id INT PRIMARY KEY, w INT); INSERT INTO h VALUES (1, 1); CREATE TABLE tt (id INT, w INT)").await;
    for made in [
        "CREATE FUNCTION f() RETURNS INT READS SQL DATA RETURN (SELECT COUNT(*) FROM a)",
        "CREATE FUNCTION fi() RETURNS INT READS SQL DATA BEGIN DECLARE n INT; SELECT COUNT(*) INTO n FROM a; RETURN n; END",
        "CREATE FUNCTION fif() RETURNS INT READS SQL DATA BEGIN IF (SELECT COUNT(*) FROM a) > 1 THEN RETURN 1; END IF; RETURN 0; END",
        "CREATE PROCEDURE pi() BEGIN DECLARE n INT; SELECT COUNT(*) INTO n FROM a; END",
        "CREATE PROCEDURE ps() BEGIN DECLARE n INT; SET n = (SELECT COUNT(*) FROM a); END",
        "CREATE PROCEDURE pd() BEGIN DECLARE n INT DEFAULT (SELECT COUNT(*) FROM a); END",
        "CREATE PROCEDURE pself() BEGIN SELECT f(); END",
        "CREATE TRIGGER t1 BEFORE INSERT ON tt FOR EACH ROW SET NEW.w = (SELECT COUNT(*) FROM a)",
    ] {
        assert_eq!(c.run(made).await, "ok 0", "{made}");
    }
    // At REPEATABLE READ, and below it.
    for (sql, whole, below) in [
        ("SET @n = f()", true, true), ("SET @n = fi()", false, false), ("DO fif()", true, true), ("SELECT f()", false, false), ("SELECT fif()", false, false),
        ("INSERT INTO g VALUES (f(), 1)", true, true), ("INSERT INTO g VALUES (fi(), 1)", false, false), ("INSERT INTO g VALUES ((SELECT COUNT(*) FROM a), 1)", true, true),
        ("INSERT INTO g SELECT f(), 1", true, false), ("INSERT INTO g SELECT id, v FROM a", true, false), ("INSERT INTO tt VALUES (1, 1)", true, true),
        ("UPDATE h SET w = f()", true, false), ("UPDATE h SET w = (SELECT COUNT(*) FROM a)", true, false), ("UPDATE h, a SET h.w = a.v WHERE h.id = a.id", true, true),
        ("DELETE FROM h WHERE w = f()", true, true), ("CALL pi()", false, false), ("CALL ps()", true, true), ("CALL pd()", true, true), ("CALL pself()", false, false),
    ] {
        for level in ["REPEATABLE READ", "READ COMMITTED", "READ UNCOMMITTED"] {
            c.run(&format!("SET SESSION TRANSACTION ISOLATION LEVEL {level}; BEGIN; {sql}")).await;
            let free = other.run("SELECT id FROM a WHERE id = 1 FOR UPDATE NOWAIT").await == "1";
            assert_eq!(!free, if level.starts_with("REP") { whole } else { below }, "{sql} at {level}");
            c.run("ROLLBACK").await;
        }
    }
}

/// What 8.4.13 does. Back at a savepoint from before anything was read, locked or written, the transaction begins
/// anew; from any other it goes on with its snapshot.
#[tokio::test]
async fn a_savepoint_from_before_the_first_read() {
    let s = Server::start().await;
    let (mut c, mut other) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
    c.run("CREATE TABLE u (id INT PRIMARY KEY, v INT); INSERT INTO u VALUES (1, 1); CREATE TABLE w (id INT PRIMARY KEY)").await;
    let read = "SELECT COUNT(*) FROM u";
    for (n, (before, back, sees)) in [
        (format!("BEGIN; SAVEPOINT s; {read}"), "ROLLBACK TO s", "1"),
        (format!("BEGIN; SAVEPOINT s; INSERT INTO w VALUES (1); {read}"), "ROLLBACK TO s", "1"),
        (format!("BEGIN; SAVEPOINT s; SAVEPOINT t; {read}"), "ROLLBACK TO t; ROLLBACK TO s", "1"),
        (format!("BEGIN; {read}; SAVEPOINT s; INSERT INTO w VALUES (1)"), "ROLLBACK TO s", "0"),
        (format!("BEGIN; INSERT INTO w VALUES (1); SAVEPOINT s; {read}"), "ROLLBACK TO s", "0"),
        (format!("BEGIN; SELECT * FROM w FOR UPDATE; SAVEPOINT s; {read}"), "ROLLBACK TO s", "0"),
        (format!("BEGIN; SAVEPOINT s; {read}; SAVEPOINT t"), "ROLLBACK TO t", "0"),
        (format!("BEGIN; SAVEPOINT s; {read}"), "RELEASE SAVEPOINT s", "0"),
        ("START TRANSACTION WITH CONSISTENT SNAPSHOT; SAVEPOINT s; INSERT INTO w VALUES (1)".into(), "ROLLBACK TO s", "0"),
    ].into_iter().enumerate() {
        c.run(&before).await;
        let id = 100 + n;
        assert_eq!(other.run(&format!("INSERT INTO u VALUES ({id}, 1)")).await, "ok 1");
        c.run(back).await;
        assert_eq!(c.run(&format!("SELECT COUNT(*) FROM u WHERE id = {id}")).await, sees, "{before}; {back}");
        c.run("ROLLBACK").await;
        assert_eq!(c.run("SELECT COUNT(*) FROM w").await, "0", "{before}; {back}");
    }
    // The locks go too.
    c.run("BEGIN; SAVEPOINT s; UPDATE u SET v = 2 WHERE id = 1; ROLLBACK TO s").await;
    assert_eq!(other.run("SELECT v FROM u WHERE id = 1 FOR UPDATE NOWAIT").await, "1");
}
/// Rows of a megabyte go from a query into a table a few at a time, however many there are.
#[tokio::test]
async fn large_rows_are_inserted_from_a_query() {
    // A sixth of what one may have, as on the fleet, and then a list goes to disk.
    let s = Server::with(|o| (o.statement_most, o.statement_memory) = (32 << 20, 5 << 20)).await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, b LONGTEXT)").await;
    let rows = "WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 100)";
    assert_eq!(c.run(&format!("INSERT INTO t {rows} SELECT n, REPEAT(CHAR(65 + n % 26), 1000000) FROM q")).await, "ok 100");
    assert_eq!(c.run("SELECT COUNT(*), SUM(LENGTH(b)) FROM t").await, "100|100000000");
}

/// Somebody changes an indexed column of a row after a transaction's snapshot, and the transaction another one of
/// it: it has the row as it is now, by every index, and no row twice.
#[tokio::test]
async fn a_row_changed_by_two_is_found_by_every_index() {
    let s = Server::start().await;
    let (mut a, mut b) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
    a.run("CREATE TABLE t (id INT PRIMARY KEY, v INT, x INT, KEY v (v), UNIQUE KEY vx (id, v), KEY x (x))").await;
    let mine = ["UPDATE t SET x = 9 WHERE id = 1", "UPDATE t SET x = x + 5", "INSERT INTO t VALUES (1, 0, 0) ON DUPLICATE KEY UPDATE x = 9", "UPDATE t SET x = 9 WHERE id = 1; UPDATE t SET x = 8 WHERE id = 1", "UPDATE t SET v = v + 1, x = 9 WHERE id = 1"];
    for theirs in ["UPDATE t SET v = 2 WHERE id = 1", "UPDATE t SET v = v + 1", "DELETE FROM t WHERE id = 1; INSERT INTO t VALUES (1, 3, 1)", "UPDATE t SET v = 2 WHERE id = 1; UPDATE t SET v = 1 WHERE id = 1", "INSERT INTO t VALUES (3, 7, 7)", "DELETE FROM t WHERE id = 2"] {
        for mine in mine {
            b.run("DELETE FROM t; INSERT INTO t VALUES (1, 1, 1), (2, 5, 5)").await;
            a.run("BEGIN; SELECT * FROM t").await;
            b.run(theirs).await;
            a.run(mine).await;
            let by = |index: &str| format!("SELECT * FROM t FORCE INDEX ({index}) WHERE id > 0 ORDER BY id");
            let rows = a.run(&by("PRIMARY")).await;
            for index in ["v", "vx", "x"] {
                let column = &index[..1];
                let sql = by(index).replace("id > 0", &format!("id > 0 AND {column} > -1"));
                assert_eq!(a.run(&sql).await, rows, "{theirs} | {mine} | by {index}");
            }
            assert_eq!(a.run("SELECT COUNT(*) FROM t").await, rows.lines().count().to_string(), "{theirs} | {mine}");
            a.run("COMMIT").await;
        }
    }
}

/// As in MySQL: in a circle with LOCK TABLES or an ALTER it is the transaction that loses.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lock_tables_comes_through_beside_writers() {
    let s = std::sync::Arc::new(Server::start().await);
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, v INT); CREATE TABLE s (id INT PRIMARY KEY, v INT); INSERT INTO t VALUES (1, 1), (2, 2), (3, 3), (4, 4); INSERT INTO s SELECT * FROM t").await;
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writers: Vec<_> = (1..=4).map(|id| {
        let (s, stop) = (s.clone(), stop.clone());
        tokio::spawn(async move {
            let mut w = s.connect(Some("test")).await;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let said = w.run(&format!("BEGIN; UPDATE t SET v = v + 1 WHERE id = {id}; UPDATE s SET v = v + 1 WHERE id = {id}")).await;
                w.run(if said.contains("1213") { "ROLLBACK" } else { "COMMIT" }).await;
            }
        })
    }).collect();
    for n in 0..30 {
        let sql = ["LOCK TABLES t READ, s READ", "LOCK TABLES s WRITE, t WRITE", "LOCK TABLES s READ, t WRITE"][n % 3];
        assert_eq!(c.run(sql).await, "ok 0", "{sql}");
        assert_eq!(c.run("SELECT SUM(v) FROM t").await, c.run("SELECT SUM(v) FROM s").await);
        c.run("UNLOCK TABLES").await;
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    for w in writers {
        w.await.unwrap();
    }
}

/// Rows of a table without a key are kept under numbers. Wherever rows go to a table of another id, its next number
/// comes after theirs, and so does AUTO_INCREMENT's: or a new row would be one that is there.
#[tokio::test]
async fn numbers_of_rows_go_on_after_a_copy() {
    let mut s = Server::start().await;
    let part = "PARTITION BY RANGE (v) (PARTITION p0 VALUES LESS THAN (100), PARTITION p1 VALUES LESS THAN (200))";
    for (make, move_rows) in [
        ("CREATE TABLE t (v INT, w INT)", "ALTER TABLE t MODIFY w BIGINT"),
        ("CREATE TABLE t (v INT, w INT)", "ALTER TABLE t MODIFY w BIGINT, LOCK=EXCLUSIVE; ALTER TABLE t ENGINE=InnoDB, ALGORITHM=COPY"),
        ("CREATE TABLE t (v INT, w INT, id INT AUTO_INCREMENT, KEY (id))", "ALTER TABLE t MODIFY w BIGINT"),
        ("CREATE TABLE t (v INT, w INT, id INT PRIMARY KEY AUTO_INCREMENT)", "ALTER TABLE t DROP PRIMARY KEY, ADD KEY (id); ALTER TABLE t MODIFY w BIGINT"),
        ("CREATE TABLE t (v INT, w INT)", &*format!("ALTER TABLE t {part}; ALTER TABLE t MODIFY w BIGINT; ALTER TABLE t REMOVE PARTITIONING")),
        ("CREATE TABLE t (v INT, w INT)", "CREATE TABLE u SELECT * FROM t; DROP TABLE t; RENAME TABLE u TO t"),
    ] {
        let mut c = s.connect(Some("test")).await;
        for sql in ["DROP TABLE IF EXISTS t", make, "INSERT INTO t (v, w) VALUES (1, 1), (2, 2), (3, 3)", "DELETE FROM t WHERE v = 3"] {
            assert!(!c.run(sql).await.contains("doesn't"), "{sql}");
        }
        let moved = c.run(move_rows).await;
        assert!(moved.lines().all(|l| l.starts_with("ok")), "{move_rows}: {moved}");
        c.0.end().await;
        s = s.restart().await;
        let mut c = s.connect(Some("test")).await;
        for sql in ["INSERT INTO t (v, w) VALUES (4, 4)", "INSERT IGNORE INTO t (v, w) VALUES (5, 5)", "REPLACE INTO t (v, w) VALUES (6, 6)"] {
            let said = c.run(sql).await;
            assert!(said.starts_with("ok 1"), "{move_rows} | {sql}: {said}");
        }
        assert_eq!(c.run("SELECT v FROM t ORDER BY v").await, "1\n2\n4\n5\n6", "{move_rows}");
        if make.contains("AUTO") {
            assert_eq!(c.run("SELECT MIN(id) FROM t WHERE v > 3").await, "4", "{move_rows}: a deleted row's number is given again");
        }
        c.0.end().await;
    }
    // Two tables that change places, and a temporary one.
    let mut c = s.connect(Some("test")).await;
    c.run(&format!("DROP TABLE t; CREATE TABLE t (v INT, w INT) {part}; CREATE TABLE o (v INT, w INT); INSERT INTO t VALUES (1, 1), (2, 2), (150, 3); INSERT INTO o VALUES (10, 1), (11, 2), (12, 3), (13, 4), (14, 5)")).await;
    assert_eq!(c.run("ALTER TABLE t EXCHANGE PARTITION p0 WITH TABLE o").await, "ok 0");
    for sql in ["INSERT INTO t VALUES (20, 0), (21, 0), (22, 0)", "INSERT INTO o VALUES (30, 0), (31, 0), (32, 0)"] {
        assert_eq!(c.run(sql).await, "ok 3", "{sql}");
    }
    assert_eq!(c.run("SELECT COUNT(*) FROM t; SELECT COUNT(*) FROM o").await, "9\n5");
    c.run("CREATE TEMPORARY TABLE x (v INT, w INT); INSERT INTO x VALUES (1, 1), (2, 2); ALTER TABLE x MODIFY w BIGINT").await;
    assert_eq!(c.run("REPLACE INTO x VALUES (3, 3); SELECT v FROM x ORDER BY v").await, "ok 1\n1\n2\n3");
}

/// What 8.4.13 answers. A row that is its own parent holds itself.
#[tokio::test]
async fn a_row_that_refers_to_itself() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    for (rule, sql, left) in [
        ("", "DELETE FROM s WHERE id = 1", "1451"), ("", "DELETE FROM s", "1451"), ("", "DELETE FROM s ORDER BY id DESC", "1451"), ("ON DELETE NO ACTION", "DELETE FROM s WHERE id = 1", "1451"),
        ("", "UPDATE s SET id = 9 WHERE id = 1", "1451"), ("", "UPDATE s SET id = 9, up = 9 WHERE id = 1", "1451"), ("ON UPDATE CASCADE", "UPDATE s SET id = 9, up = 9 WHERE id = 1", "1451"),
        ("", "REPLACE INTO s VALUES (1, NULL)", "1451"), ("", "UPDATE s SET up = NULL WHERE id = 1", "1:-,2:-,3:2"),
        ("ON DELETE CASCADE", "DELETE FROM s WHERE id = 1", "2:-,3:2"), ("ON DELETE SET NULL", "DELETE FROM s WHERE id = 1", "2:-,3:2"), ("ON DELETE CASCADE", "DELETE FROM s", "NULL"),
        ("ON DELETE CASCADE", "UPDATE s SET id = 9 WHERE id = 1", "1451"), ("ON DELETE SET NULL", "REPLACE INTO s VALUES (1, 1)", "1:1,2:-,3:2"),
    ] {
        c.run(&format!("DROP TABLE IF EXISTS s; CREATE TABLE s (id INT PRIMARY KEY, up INT, FOREIGN KEY (up) REFERENCES s (id) {rule}); INSERT INTO s VALUES (1, 1), (2, NULL), (3, 2)")).await;
        let said = c.run(sql).await;
        let now = c.run("SELECT GROUP_CONCAT(id, ':', IFNULL(up, '-') ORDER BY id) FROM s").await;
        if left == "1451" {
            assert!(said.starts_with("1451 ") && now == "1:1,2:-,3:2", "{rule} {sql}: {said}, {now}");
        } else {
            assert_eq!(now, left, "{rule} {sql}: {said}");
        }
    }
    // By a cascade from elsewhere.
    c.run("CREATE TABLE p (id INT PRIMARY KEY); CREATE TABLE c (id INT PRIMARY KEY, p INT, up INT, FOREIGN KEY (p) REFERENCES p (id) ON DELETE CASCADE, FOREIGN KEY (up) REFERENCES c (id)); INSERT INTO p VALUES (1); INSERT INTO c VALUES (1, 1, 1), (2, 1, NULL)").await;
    assert!(c.run("DELETE FROM p").await.starts_with("1451 "));
}

/// What 8.4.13 answers: days that aren't there, lists of several types, and one collation for all of a list.
#[tokio::test]
async fn numbers_and_lists_beside_dates_and_texts() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, d DATE, t DATETIME, ts TIMESTAMP NULL); INSERT INTO t VALUES (1, '1999-12-31', '1999-12-31', '1999-12-31'), (2, '2024-02-29', '2024-02-29', '2024-02-29'), (3, '2024-02-29', '2024-02-29 12:00', '2024-02-29 12:00'), (4, '2024-03-01', '2024-03-01', '2024-03-01'), (5, '2036-12-31', '2036-12-31 23:59:59', '2036-12-31 23:59:59'), (6, NULL, NULL, NULL)").await;
    c.run("CREATE TABLE b (id INT, b VARCHAR(5) COLLATE utf8mb4_bin, c VARCHAR(5)); INSERT INTO b VALUES (1, 'b', 'b'), (2, 'B', 'B'), (3, 'x', 'x')").await;
    for key in ["", "ALTER TABLE t ADD KEY (d), ADD KEY (t)"] {
        c.run(key).await;
        for (filter, is) in [
            ("d < 20240230", "1,2,3"), ("t < 20240230", "1,2,3"), ("ts < 20240230", "NULL"), ("d < 20240230000000", "1,2,3"), ("ts < 20240230000000", "1,2,3"), ("d < 20240229250000", "1,2,3,4,5"), ("t < 240230", "1,2,3"),
            ("t < 20241301", "NULL"), ("d < 20241301", "1,2,3,4"), ("20240230 > t", "1,2,3"), ("20240230 <= t", "4,5"), ("t >= 20240230", "4,5"), ("t > 20240230", "4,5"), ("t <= 20240230", "1,2,3"), ("t <> 20240230", "1,2,3,4,5"), ("t = 20240230", "NULL"),
            ("t BETWEEN 20240230 AND 20250101", "4"), ("t BETWEEN 20240101 AND 20240230", "2,3"), ("d BETWEEN 20240230000000 AND 20250101", "4"), ("t NOT BETWEEN 20240101 AND 20240230", "1,4,5"),
            ("t IN ('2023-12-31', 20240301)", "NULL"), ("t IN (20240301, TIMESTAMP'2023-12-31 00:00:00')", "NULL"), ("t IN (20240301000000, 'x')", "4"), ("d IN ('2023-12-31', 20240229120000)", "NULL"), ("d IN ('2023-12-31', 20240229)", "2,3"),
            ("t IN (20240301, 20240230)", "4"), ("t IN (20240301, 5)", "NULL"), ("t IN (20240301, NULL)", "NULL"), ("t IN (20240301, 20240229120000)", "3,4"), ("t IN (20240301, '2024-02-29 12:00:00')", "3"), ("t NOT IN ('2023-12-31', 20240301)", "1,2,3,4,5"),
            ("CASE t WHEN 20240301 THEN 1 WHEN '2024-02-29' THEN 1 END", "2"), ("CASE d WHEN 20240301 THEN 1 WHEN '2024-02-29' THEN 1 END", "2,3,4"),
        ] {
            assert_eq!(c.run(&format!("SELECT GROUP_CONCAT(id ORDER BY id) FROM t WHERE {filter}")).await, is, "{filter} {key}");
        }
    }
    for (filter, is) in [
        ("'b' IN ('zz', 'B', b)", "1"), ("'b' IN ('B', c)", "1,2,3"), ("'b' NOT IN ('B', b)", "2,3"), ("c IN ('B', 'b')", "1,2"), ("'b' IN ('B', b, 3)", "1"), ("('b', 1) IN (('B', 1), (b, 1))", "1,2,3"),
        ("CASE 'b' WHEN 'B' THEN 1 WHEN b THEN 1 END", "1"), ("CASE 'b' WHEN 'B' THEN 1 ELSE 0 END", "1,2,3"), ("CASE c WHEN 'B' THEN 1 WHEN b THEN 1 END", "1,2,3"),
    ] {
        assert_eq!(c.run(&format!("SELECT GROUP_CONCAT(id ORDER BY id) FROM b WHERE {filter}")).await, is, "{filter}");
    }
    c.run("CREATE TABLE e (i INT, c INT); CREATE TABLE f LIKE e; INSERT INTO f VALUES (1, 0)").await;
    assert_eq!(c.run("UPDATE e SET c = 1 WHERE i IN (9, 'x')").await, "ok 0");
    for sql in ["UPDATE e SET c = 1 WHERE i IN ('x', '9')", "UPDATE f SET c = 1 WHERE i IN (9, 'x')"] {
        assert_eq!(c.run(sql).await, "1292 Truncated incorrect DOUBLE value: 'x'", "{sql}");
    }
}

/// What 8.4.13 does: an argument that nothing hangs on isn't evaluated, so nothing of it fails or is written.
#[tokio::test]
async fn calls_stop_where_the_answer_is_known() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE two (a INT); INSERT INTO two VALUES (1), (2); CREATE TABLE one (a INT); INSERT INTO one VALUES (5); CREATE TABLE seen (n INT)").await;
    c.run("CREATE FUNCTION w(x INT) RETURNS INT MODIFIES SQL DATA BEGIN INSERT INTO seen VALUES (x); RETURN x; END").await;
    let (one, two, null) = ("(SELECT a FROM one)", "(SELECT a FROM two)", "(SELECT NULL FROM one)");
    let many = "1242 Subquery returns more than 1 row";
    for (call, is) in [
        (format!("COALESCE({one}, {two})"), "5"), (format!("COALESCE({null}, {one}, {two})"), "5"), (format!("IFNULL({one}, {two})"), "5"), (format!("IF({one}, {one}, {two})"), "5"), (format!("IF({null}, {two}, {one})"), "5"),
        (format!("CASE WHEN {one} THEN 1 WHEN {two} THEN 2 END"), "1"), (format!("{null} AND {two}"), many), (format!("0 AND {two}"), "0"), (format!("{one} OR {two}"), "1"), (format!("ELT({one} - 4, {one}, {two})"), "5"), (format!("ELT(9, {one}, {two})"), "NULL"),
        (format!("CONCAT({null}, {two})"), "NULL"), (format!("{null} + {two}"), many), (format!("{null} = {two}"), "NULL"), (format!("GREATEST({null}, {two})"), "NULL"), (format!("REPLACE({null}, {two}, 'a')"), "NULL"), (format!("{null} LIKE {two}"), "NULL"),
        (format!("{null} XOR {two}"), "NULL"), (format!("JSON_ARRAY({null}, {two})"), many), (format!("COALESCE({null}, {two}, {one})"), many), (format!("IF('x', {two}, 7)"), "7"),
        (format!("NULLIF({null}, {two})"), "NULL"), (format!("NULLIF({one}, {two})"), many), (format!("NULLIF({one}, {null})"), "5"), (format!("FIELD(5, {one}, {two})"), "1"), (format!("FIELD({null}, {two})"), "0"), (format!("FIELD(1, {one}, {two})"), many),
        (format!("INTERVAL({one}, 9, {two})"), "0"), (format!("INTERVAL({one}, 1, {null}, 9, {two})"), "2"), (format!("INTERVAL({null}, {two})"), "-1"), (format!("INTERVAL({one}, {two})"), many),
        (format!("MAKE_SET(1, {one}, {two})"), "5"), (format!("MAKE_SET({null}, {two})"), "NULL"), (format!("MAKE_SET(3, {one}, {two})"), many), (format!("MAKE_SET(5, {null}, {two}, {one})"), "5"),
    ] {
        assert_eq!(c.run(&format!("SELECT {call}")).await, is, "{call}");
    }
    for (call, wrote) in [
        ("COALESCE((SELECT w(1)), (SELECT w(2)))", "1"), ("COALESCE(w(1), w(2))", "1"), ("COALESCE((SELECT NULL FROM one), (SELECT w(2)), (SELECT w(3)))", "2"), ("IF(1, (SELECT w(1)), (SELECT w(2)))", "1"), ("ELT(1, w(1), w(2))", "1"),
        ("CONCAT((SELECT NULL FROM one), (SELECT w(2)))", "NULL"), ("(SELECT NULL FROM one) + (SELECT w(2))", "2"), ("(SELECT w(0)) AND (SELECT w(2))", "0"), ("(SELECT w(1)) + (SELECT w(2)) + (SELECT w(3))", "1,2,3"),
        ("FIELD(w(5), w(1), w(5), w(2))", "1,5,5"), ("FIELD('a', w(1), w(2))", "1,2"), ("INTERVAL(w(5), w(1), w(2), w(9), w(10))", "1,2,5,9"), ("INTERVAL(5, 1, 2, 3, 4, 5, 6, 7, 8, w(9))", "NULL"), ("INTERVAL(w(5), w(6))", "5,6"),
        ("MAKE_SET(w(2), w(1), w(2), w(3))", "2,2"), ("MAKE_SET(5, w(1), w(2), w(3))", "1,3"), ("MAKE_SET(0, w(1))", "NULL"), ("NULLIF(NULL, w(2))", "NULL"),
    ] {
        c.run(&format!("TRUNCATE seen; SELECT {call}")).await;
        assert_eq!(c.run("SELECT GROUP_CONCAT(n ORDER BY n) FROM seen").await, wrote, "{call}");
    }
    assert_eq!(c.run("SELECT IF('x', 1, 2)").await, "2");
    assert_eq!(c.run("SHOW WARNINGS").await, "Warning|1292|Truncated incorrect DOUBLE value: 'x'");
    // Seen once, however often it was looked at.
    assert_eq!(c.run("SELECT FIELD('x', 1, w(2), w(3)); SHOW COUNT(*) WARNINGS").await, "0\n1");
}

/// Storage that an account may not have more of: what would take more says so, and all that reads or makes room
/// goes on, in a transaction from before too.
#[tokio::test]
async fn a_full_database_reads_and_makes_room() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, v INT); INSERT INTO t VALUES (1, 1), (2, 2), (3, 3); CREATE TABLE u LIKE t; CREATE TABLE r (id INT) PARTITION BY HASH (id) PARTITIONS 2; INSERT INTO r VALUES (1), (2)").await;
    assert_eq!(c.run("BEGIN; INSERT INTO t VALUES (4, 4)").await, "ok 0\nok 1");
    s.engine.may_grow(Some(0));
    for (sql, table) in [
        ("INSERT INTO t VALUES (5, 5)", "t"), ("REPLACE INTO t VALUES (1, 5)", "t"), ("INSERT INTO u SELECT * FROM t", "u"), ("UPDATE t SET v = 0", "t"), ("INSERT INTO t VALUES (1, 1) ON DUPLICATE KEY UPDATE v = 9", "t"),
    ] {
        assert_eq!(c.run(sql).await, format!("1114 The table '{table}' is full"), "{sql}");
    }
    assert_eq!(c.run("DELETE FROM t WHERE id = 3; COMMIT; SELECT SUM(id) FROM t").await, "ok 1\nok 0\n7");
    for (sql, table) in [
        ("CREATE TABLE w SELECT * FROM t", "w"), ("ALTER TABLE t ADD KEY (v)", "t"), ("CREATE INDEX v ON t (v)", "t"), ("ALTER TABLE t MODIFY v BIGINT", "t"), ("ALTER TABLE r COALESCE PARTITION 1", "r"),
    ] {
        // (And why what was deleted makes no room yet.)
        let said = c.run(sql).await;
        assert!(said.starts_with(&format!("1114 The table '{table}' is full")), "{sql}: {said}");
    }
    for sql in ["CREATE TABLE fresh (id INT)", "ALTER TABLE t ADD n INT", "ALTER TABLE t DROP n", "ALTER TABLE t RENAME TO t9", "TRUNCATE t9", "ALTER TABLE r TRUNCATE PARTITION p0", "DROP TABLE t9, u", "CREATE USER x", "SELECT COUNT(*) FROM r"] {
        let said = c.run(sql).await;
        assert!(!said.starts_with("1114"), "{sql}: {said}");
    }
    s.engine.may_grow(None);
    assert_eq!(c.run("INSERT INTO fresh VALUES (1); CREATE INDEX i ON fresh (id)").await, "ok 1\nok 0");
}

/// What is left of an account's storage is an end that a statement comes to in the middle: nothing of it stays, and its transaction goes on.
#[tokio::test]
async fn a_database_grows_by_what_is_left() {
    let s = Server::start().await;
    let (mut c, mut d) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
    for c in [&mut c, &mut d] {
        c.run("SET cte_max_recursion_depth = 5000").await;
    }
    // (Without the number that its first row got.)
    let plain = |said: String| said.lines().map(|l| l.split(" id ").next().unwrap()).collect::<Vec<_>>().join("\n");
    let rows = |n: u32| format!("WITH RECURSIVE r AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM r WHERE n < {n}) SELECT RANDOM_BYTES(1000) FROM r");
    c.run("CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, b BLOB); CREATE TABLE child (id INT PRIMARY KEY, t INT, FOREIGN KEY (t) REFERENCES t (id) ON DELETE SET NULL)").await;
    assert_eq!(plain(c.run(&format!("INSERT INTO t (b) {}; INSERT INTO child VALUES (1, 1), (2, 2)", rows(200))).await), "ok 200\nok 2");
    s.engine.may_grow(Some(1 << 20));
    let full = "1114 The table 't' is full";
    // Alone it's too large, and with what others have open.
    assert_eq!(c.run(&format!("INSERT INTO t (b) {}", rows(2000))).await, full);
    assert_eq!(plain(c.run(&format!("BEGIN; INSERT INTO t (b) {}", rows(600))).await), "ok 0\nok 600");
    assert_eq!(d.run(&format!("INSERT INTO t (b) {}", rows(600))).await, full);
    assert_eq!(c.run(&format!("INSERT INTO t (b) {}", rows(600))).await, full);
    assert_eq!(c.run("SELECT COUNT(*) FROM t; ROLLBACK").await, "800\nok 0");
    // What was undone is there again for others.
    assert_eq!(plain(d.run(&format!("INSERT INTO t (b) {}", rows(600))).await), "ok 600");
    for (sql, table) in [(format!("CREATE TABLE w {}", rows(600)), "w"), ("ALTER TABLE t ADD KEY (b(700))".into(), "t"), ("ALTER TABLE t MODIFY b LONGBLOB".into(), "t"), ("UPDATE t SET b = RANDOM_BYTES(1000)".into(), "t")] {
        assert_eq!(c.run(&sql).await, format!("1114 The table '{table}' is full"), "{sql}");
    }
    assert_eq!(c.run("SHOW TABLES LIKE 'w'; SELECT COUNT(*) FROM t").await, "800");
    // It makes room, whatever it changes on its way.
    s.engine.may_grow(Some(1));
    assert_eq!(c.run("DELETE FROM t WHERE id = 1; SELECT t FROM child WHERE id = 1; CREATE TABLE fresh (id INT)").await, "ok 1\nNULL\nok 0");
    s.engine.may_grow(None);
    assert_eq!(plain(c.run(&format!("INSERT INTO t (b) {}", rows(2000))).await), "ok 2000");
}

/// What a program's variable, a parameter or a function's answer is given is as strict as a column; what is only
/// looked at isn't. LIMIT looks at no row behind its last. As 8.4.13 answers.
#[tokio::test(flavor = "multi_thread")]
async fn what_warns_and_what_fails() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE w (id INT PRIMARY KEY, s VARCHAR(20)); INSERT INTO w VALUES (1,'a'),(2,'b'),(3,'0'),(4,'0x'),(5,'c')").await;
    for q in [
        "CREATE FUNCTION f1() RETURNS INT DETERMINISTIC RETURN CAST('x' AS SIGNED)", "CREATE FUNCTION f2() RETURNS INT DETERMINISTIC BEGIN DECLARE a INT DEFAULT CAST('x' AS SIGNED); RETURN 3; END",
        "CREATE FUNCTION g1() RETURNS INT DETERMINISTIC BEGIN IF CAST('x' AS SIGNED) = 0 THEN RETURN 5; END IF; RETURN 6; END", "CREATE PROCEDURE p1() BEGIN SELECT CAST('x' AS SIGNED), CAST('y' AS SIGNED); END",
        "CREATE PROCEDURE p4() BEGIN DECLARE a INT; SELECT CAST('x' AS SIGNED); IF 1 THEN SET a = 2; END IF; DROP TABLE IF EXISTS nothere; END", "CREATE PROCEDURE p5() BEGIN SELECT CAST('x' AS SIGNED); SELECT 1; END",
        "CREATE PROCEDURE p7() BEGIN DECLARE a INT; SET a = CAST('x' AS SIGNED); END", "CREATE PROCEDURE p9() BEGIN DECLARE a INT; SELECT CAST('x' AS SIGNED) INTO a; END", "CREATE PROCEDURE a3() BEGIN SET @u = 'x' + 1; END",
        "CREATE PROCEDURE a10(x INT) BEGIN END", "CREATE TABLE d (m DECIMAL(5,2), i INT)", "INSERT INTO d VALUES (1.5, 1)", "CREATE TABLE r (id INT PRIMARY KEY, p INT, FOREIGN KEY (p) REFERENCES r (id))", "INSERT INTO r VALUES (1, 1), (2, 1)",
        "CREATE TABLE h (id INT, d DATETIME) PARTITION BY HASH (YEAR(d)) PARTITIONS 3",
    ] {
        assert!(c.run(q).await.starts_with("ok"), "{q}");
    }
    let bad = "1292 Truncated incorrect INTEGER value: 'x'";
    for (sql, is) in [
        ("SELECT f1()", bad), ("SELECT f2()", bad), ("SELECT g1()", "5"), ("CALL p7()", bad), ("CALL p9()", bad), ("CALL a3()", "ok 0"), ("CALL a10('x' + 1)", "1292 Truncated incorrect DOUBLE value: 'x'"),
        ("CALL p1(); SELECT @@warning_count", "0|0\nok 0\n2"), ("CALL p4(); SELECT @@warning_count", "0\nok 0\n1"), ("CALL p5(); SELECT @@warning_count", "0\n1\nok 0\n0"),
        ("SELECT id FROM w WHERE s = 0 LIMIT 1; SELECT @@warning_count", "1\n1"), ("SELECT id FROM w WHERE s = 0 LIMIT 1, 2; SELECT @@warning_count", "2\n3\n2"),
        ("SELECT id, s + 0 FROM w LIMIT 1; SELECT @@warning_count", "1|0\n1"), ("SELECT id FROM w WHERE s = 0 ORDER BY id DESC LIMIT 2; SELECT @@warning_count", "5\n4\n2"),
        ("DELETE IGNORE FROM w WHERE s < 10", "ok 5"),
        ("SELECT m IN ('', 5) FROM d; SELECT @@warning_count", "0\n0"), ("DELETE FROM d WHERE m IN ('7.5', '')", "ok 0"), ("DELETE FROM d WHERE m IN ('7.5', 'x')", "1292 Truncated incorrect DOUBLE value: 'x'"),
        ("SELECT CONCAT_WS(NULL, CAST('x' AS SIGNED)); SELECT @@warning_count", "NULL\n0"),
        ("REPLACE INTO r VALUES (2, 1)", "ok 2"), ("REPLACE INTO r VALUES (2, 2)", "ok 2"),
        ("ALTER TABLE h MODIFY d DATE", "ok 0"),
    ] {
        assert_eq!(c.run(sql).await, is, "{sql}");
    }
    for (sql, code) in [
        ("REPLACE INTO r VALUES (1, 1)", "1451"), ("REPLACE INTO r VALUES (2, 1)", "1451"),
        ("ALTER TABLE h MODIFY d TIMESTAMP", "1486"), ("ALTER TABLE h MODIFY d VARCHAR(20)", "1486"), ("ALTER TABLE h MODIFY d INT", "1486"),
        ("CREATE TABLE u (id INT) PARTITION BY KEY (id) SUBPARTITION BY HASH (id) SUBPARTITIONS 2", "1500"),
    ] {
        let said = c.run(sql).await;
        assert!(said.starts_with(code), "{sql}: {said}");
    }
}

/// A language's order is an index's too: with it the same rows are found, in the same order, as without. (That
/// the order is MySQL's is mysql-types' to know: `tests/orders.rs`.)
#[tokio::test]
async fn an_index_has_its_languages_order() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    let words = ["a", "ä", "ae", "az", "å", "æ", "b", "i", "I", "ı", "İ", "in", "ıs", "l", "ł", "lz", "n", "ñ", "nz", "ña", "o", "ö", "oe", "ø", "s", "ß", "ss", "š", "ü", "ue", "y", "z", "ž", "ż", "za", "zz", "ơ", "ô", "ố", "á", "c", "ch", "cH", "cz", "h", "ccs", "cs", "dz", "dzs", "ж", "я"];
    let rows: Vec<String> = words.iter().enumerate().map(|(n, w)| format!("({n}, '{w}'), ({}, '{w}x')", n + 100)).collect();
    for collation in ["utf8mb4_german2_ci", "utf8mb4_spanish_ci", "utf8mb4_swedish_ci", "utf8mb4_turkish_ci", "utf8mb4_polish_ci", "utf8mb3_estonian_ci", "utf8mb4_de_pb_0900_ai_ci", "utf8mb4_tr_0900_as_cs", "utf8mb4_sv_0900_as_cs", "utf8mb4_vi_0900_ai_ci", "utf8mb4_lt_0900_as_cs", "utf8mb4_czech_ci", "utf8mb4_hu_0900_as_cs", "utf8mb4_ru_0900_ai_ci"] {
        c.run(&format!("DROP TABLE IF EXISTS t; CREATE TABLE t (id INT PRIMARY KEY, w VARCHAR(9) COLLATE {collation}, KEY w (w)); INSERT INTO t VALUES {}", rows.join(", "))).await;
        let mut asked = vec!["SELECT id FROM t {} ORDER BY w, id".to_string(), "SELECT MIN(id), COUNT(*) FROM t {} GROUP BY w ORDER BY MIN(id)".to_string(), "SELECT COUNT(DISTINCT w) FROM t {}".to_string()];
        for w in words {
            for of in ["= '{w}'", "LIKE '{w}%'", "> '{w}'", "BETWEEN '{w}' AND 'öx'", "IN ('{w}', 'zx')"] {
                asked.push(format!("SELECT GROUP_CONCAT(id ORDER BY id) FROM t {{}} WHERE w {}", of.replace("{w}", w)));
            }
        }
        for q in asked {
            let (with, without) = (c.run(&q.replace("{}", "FORCE INDEX (w)")).await, c.run(&q.replace("{}", "IGNORE INDEX (w)")).await);
            assert_eq!(with, without, "{collation}: {q}");
        }
    }
    c.run("CREATE TABLE u (w VARCHAR(9) COLLATE utf8mb4_german2_ci UNIQUE); INSERT INTO u VALUES ('ä')").await;
    assert_eq!(c.run("INSERT INTO u VALUES ('AE')").await, "1062 Duplicate entry 'AE' for key 'u.w'");
    assert_eq!(c.run("INSERT INTO u VALUES ('a')").await, "ok 1");
}

/// A search by the beginning of a text reads that part of an index, in every collation's order, and finds what
/// reading the whole table does.
#[tokio::test(flavor = "multi_thread")]
async fn like_reads_the_range_its_pattern_begins_with() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    let texts = ["", "a", "A", "ab", "aB", "áb", "abc", "abc ", "abd", "ab%", "ab_c", "b", "ba", "straße", "strasse", "Strand", "c", "ch", "cz", "č", "d", "日本", "日本語", " x", "x", "z\u{10ffff}", "\u{1}q", "ab\u{301}", "ab c"];
    for (n, (ty, key)) in [
        ("VARCHAR(20) COLLATE utf8mb4_0900_ai_ci", "v"), ("VARCHAR(20) COLLATE utf8mb4_0900_as_cs", "v DESC"), ("VARCHAR(20) COLLATE utf8mb4_bin", "v"), ("VARCHAR(20) COLLATE utf8mb4_general_ci", "v (2)"),
        ("VARCHAR(20) COLLATE utf8mb4_unicode_ci", "n, v"), ("VARCHAR(20) COLLATE utf8mb4_cs_0900_ai_ci", "v"), ("TEXT COLLATE utf8mb4_0900_bin", "v (3) DESC"), ("VARBINARY(60)", "v"),
        // Of the first characters, where whole texts compare otherwise than those do.
        ("VARCHAR(20) COLLATE utf8mb4_0900_ai_ci", "v (5)"), ("VARCHAR(20) COLLATE utf8mb4_0900_as_cs", "v (1) DESC"), ("VARCHAR(20) COLLATE utf8mb4_unicode_ci", "v (3), n"),
        ("VARCHAR(20) COLLATE utf8mb4_cs_0900_as_cs", "v (1)"), ("TEXT COLLATE utf8mb4_ja_0900_as_cs_ks", "v (2)"),
    ].into_iter().enumerate() {
        c.run(&format!("CREATE TABLE t{n} (id INT PRIMARY KEY, n INT NOT NULL, v {ty}, w INT, KEY k ({key}))")).await;
        let rows: Vec<String> = texts.iter().enumerate().map(|(id, t)| format!("({id}, 1, '{t}', 0)")).collect();
        assert_eq!(c.run(&format!("INSERT INTO t{n} VALUES {}, (100, 1, NULL, 0)", rows.join(", "))).await, "ok 30");
        for pattern in ["a%", "ab%", "AB%", "ab", "ab_", "ab\\\\%%", "stras%", "straß%", "c%", "ch%", "č%", "日%", "日本", " %", "x %", "abc %", "%b", "", "\u{1}%", "z%", "áb%"] {
            let ask = |index: &str| format!("SELECT id FROM t{n} FORCE INDEX ({index}) WHERE n = 1 AND v LIKE '{pattern}' ORDER BY id");
            assert_eq!(c.run(&ask("k")).await, c.run(&ask("PRIMARY")).await, "{ty} ({key}): {pattern}");
        }
        for text in ["", "a", "áb", "ab ", "Strasse", "straße", "ch", "č", "日本", "z"] {
            for condition in [format!("v = '{text}'"), format!("v > '{text}'"), format!("v < '{text}'"), format!("v BETWEEN 'áa' AND '{text}'"), format!("v IN ('{text}', 'stra')")] {
                let ask = |index: &str| format!("SELECT id FROM t{n} FORCE INDEX ({index}) WHERE n = 1 AND {condition} ORDER BY id");
                assert_eq!(c.run(&ask("k")).await, c.run(&ask("PRIMARY")).await, "{ty} ({key}): {condition}");
            }
        }
    }
    // A unique one allows its characters once, and is no way to a range of whole texts.
    c.run("CREATE TABLE once (id INT PRIMARY KEY, v VARCHAR(20) COLLATE utf8mb4_0900_as_cs, w INT, UNIQUE KEY k (v (1)))").await;
    assert_eq!(c.run("INSERT INTO once VALUES (1, 'az', 0), (2, 'á', 0), (3, 'b', 0), (4, 'ß', 0), (5, 's', 0)").await, "ok 5");
    assert_eq!(c.run("INSERT INTO once VALUES (6, 'ab', 0)").await, "1062 Duplicate entry 'a' for key 'once.k'");
    for (condition, ids) in [("v > 'áb'", "1\n3\n4\n5"), ("v LIKE 's%'", "5"), ("v = 'az'", "1")] {
        assert_eq!(c.run(&format!("SELECT id FROM once FORCE INDEX (k) WHERE {condition} ORDER BY id")).await, ids, "{condition}");
    }
    c.run("CREATE TABLE names (id INT PRIMARY KEY AUTO_INCREMENT, name VARCHAR(100), more INT, KEY name (name)); SET cte_max_recursion_depth = 10000; INSERT INTO names (name, more) WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 5000) SELECT CONCAT(CHAR(97 + n % 26), CHAR(97 + n % 25), n), n FROM q; ANALYZE TABLE names").await;
    let plan = c.run("EXPLAIN SELECT * FROM names WHERE name LIKE 'ab1%'").await;
    assert!(plan.contains("|range|name|name|403|"), "{plan}");
    let plan = c.run("EXPLAIN SELECT * FROM names WHERE name LIKE '%ab1%'").await;
    assert!(plan.contains("|ALL|"), "{plan}");
}

/// An index of an expression has a column nobody made: what is wrong with a value there is told of the index, as
/// 8.4.13 does, and the column's own name isn't said anywhere.
#[tokio::test(flavor = "multi_thread")]
async fn an_index_of_an_expression_is_told_of_by_its_name() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE e (id INT PRIMARY KEY, s VARCHAR(20), d VARCHAR(20), KEY k1 ((CAST(s AS SIGNED))), KEY k2 ((CAST(d AS DATE)))); INSERT INTO e VALUES (1, '5', '2024-01-02'), (2, '6', '2024-01-03'); CREATE TABLE g (id INT, s VARCHAR(20)); INSERT INTO g VALUES (1, 'zz')").await;
    let (k1, k2) = ("Warning|3751|Data truncated for functional index 'k1' at row 1", "Warning|3751|Data truncated for functional index 'k2' at row 1");
    for (sql, is) in [
        ("INSERT INTO e VALUES (7, 'abc', '2024-01-01')", "3751 Data truncated for functional index 'k1' at row 1".to_string()),
        ("INSERT IGNORE INTO e VALUES (8, 'abc', 'xyz'); SHOW WARNINGS", format!("ok 1\n{k1}\n{k2}")),
        ("UPDATE IGNORE e SET s = 'q' WHERE id = 1; SHOW WARNINGS", format!("ok 1\n{k1}")),
        ("SET sql_mode = ''; INSERT INTO e VALUES (9, 'abc', 'xyz'); SHOW WARNINGS; SET sql_mode = DEFAULT", format!("ok 0\nok 1\n{k1}\n{k2}\nok 0")),
        ("ALTER TABLE g ADD KEY gk ((CAST(s AS SIGNED)))", "3751 Data truncated for functional index 'gk' at row 1".into()),
    ] {
        assert_eq!(c.run(sql).await, is, "{sql}");
    }
    for sql in [
        "SELECT id FROM e WHERE CAST(s AS SIGNED) = 'x'", "SELECT id FROM e WHERE CAST(d AS DATE) = 'x'", "SELECT id FROM e WHERE CAST(d AS DATE) = '2024-01-02x'", "SELECT id FROM e WHERE CAST(d AS DATE) IN ('x', '2024-01-02')",
        "SELECT id FROM e WHERE CAST(d AS DATE) BETWEEN 'x' AND 'y'", "DELETE FROM e WHERE CAST(d AS DATE) = 'x'", "UPDATE e SET id = id + 10 WHERE CAST(s AS SIGNED) = 'x'", "ALTER TABLE e ADD UNIQUE KEY u ((CAST(d AS DATE)))",
        "CREATE UNIQUE INDEX gu ON g ((UPPER(s))); INSERT INTO g VALUES (2, 'ZZ')", "EXPLAIN SELECT id FROM e WHERE CAST(s AS SIGNED) = 5",
    ] {
        let said = format!("{}\n{}", c.run(sql).await, c.run("SHOW WARNINGS").await);
        assert!(!said.contains('\0'), "{sql}: {said:?}");
    }
}

/// BETWEEN of a column of days and constants that say no date, or say it as a number: what 8.4.13 finds.
#[tokio::test(flavor = "multi_thread")]
async fn between_bounds_that_are_no_dates() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE a (id INT PRIMARY KEY, d DATE, t DATETIME, KEY d (d), KEY t (t)); INSERT INTO a VALUES (1,'2023-12-31','2023-12-31 23:59:59'),(2,'2024-02-29','2024-02-29 12:00:00'),(3,'2024-03-01','2024-03-01 00:00:00')").await;
    let highs = ["20240229", "20240229120000", "99999999", "5", "0", "'garbage'", "20240230", "'2024-02-29'", "'2024-02-29 12:00:00'", "20240229.5"];
    let mut wrong = String::new();
    for (column, low, found) in [
        ("d", "0", "1,2 1,2 1,2,3 - - - 1,2 1,2 1,2 1,2"),
        ("d", "5", "1,2,3 1,2,3 1,2,3 - - - 1,2,3 1,2,3 1,2,3 1,2,3"),
        ("d", "20240230", "- - - - - - - - - -"),
        ("d", "20241301", "- - - - - - - - - -"),
        ("d", "''", "1,2,3 1,2,3 1,2,3 - - - 1,2,3 1,2 1,2 1,2,3"),
        ("d", "'2024-02-29x'", "1,2,3 1,2,3 1,2,3 - - - 1,2,3 2 2 1,2,3"),
        ("d", "20240229", "2 2 - - - - 2 2 2 2"),
        ("d", "20240229120000", "2 2 - - - - 2 2 2 2"),
        ("d", "1.5", "1,2,3 1,2,3 1,2,3 - - - 1,2,3 1,2,3 1,2,3 1,2,3"),
        ("d", "'0'", "1,2,3 1,2,3 1,2,3 - - - 1,2,3 1,2 1,2 1,2,3"),
        ("d", "0.0", "1,2 1,2 1,2,3 - - - 1,2 1,2 1,2 1,2"),
        ("d", "CAST(0 AS SIGNED)", "1,2 1,2 1,2,3 - - - 1,2 1,2 1,2 1,2"),
        ("d", "991231", "1,2 1,2 - - - - 1,2 1,2 1,2 1,2"),
        ("t", "0", "1 1,2 - - - - 1,2 1 1,2 1"),
        ("t", "5", "1,2,3 1,2,3 - - - - 1,2,3 1,2,3 1,2,3 1,2,3"),
        ("t", "20240230", "- - - - - - - - - -"),
        ("t", "20241301", "1,2,3 1,2,3 - - - - 1,2,3 1,2,3 1,2,3 1,2,3"),
        ("t", "''", "1,2,3 1,2,3 - - - - 1,2,3 1 1,2 1,2,3"),
        ("t", "'2024-02-29x'", "1,2,3 1,2,3 - - - - 1,2,3 - 2 1,2,3"),
        ("t", "20240229", "- 2 - - - - 2 - 2 -"),
        ("t", "20240229120000", "- 2 - - - - 2 - 2 -"),
        ("t", "1.5", "1,2,3 1,2,3 - - - - 1,2,3 1,2,3 1,2,3 1,2,3"),
        ("t", "'0'", "1,2,3 1,2,3 - - - - 1,2,3 1 1,2 1,2,3"),
        ("t", "0.0", "1 1,2 - - - - 1,2 1 1,2 1"),
        ("t", "CAST(0 AS SIGNED)", "1 1,2 - - - - 1,2 1 1,2 1"),
        ("t", "991231", "1 1,2 - - - - 1,2 1 1,2 1"),
    ] {
        for (high, is) in highs.iter().zip(found.split(' ')) {
            for hint in ["", "USE INDEX ()"] {
                let said = c.run(&format!("SELECT IFNULL(GROUP_CONCAT(id ORDER BY id), '-') FROM a {hint} WHERE {column} BETWEEN {low} AND {high}")).await;
                if said != is {
                    wrong += &format!("{column} BETWEEN {low} AND {high} {hint}: {said}, not {is}\n");
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// A change that both a child refuses and another row's key: InnoDB goes from index to index, and in each asks the
/// children first. As 8.4.13 answers.
#[tokio::test(flavor = "multi_thread")]
async fn children_refuse_before_another_row_does() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    for q in [
        "CREATE TABLE o (id INT PRIMARY KEY, u INT UNIQUE, r INT, FOREIGN KEY (r) REFERENCES o (id))", "INSERT INTO o VALUES (1, 10, NULL), (2, 20, 1), (3, 30, NULL), (8, 80, 8)",
        "CREATE TABLE p (id INT PRIMARY KEY, u INT UNIQUE)", "CREATE TABLE c (id INT PRIMARY KEY, p INT, FOREIGN KEY (p) REFERENCES p (id) ON UPDATE CASCADE)", "INSERT INTO p VALUES (1, 10), (2, 20)", "INSERT INTO c VALUES (1, 1)",
        "CREATE TABLE q (id INT PRIMARY KEY, u INT, UNIQUE KEY u (u))", "CREATE TABLE cq (id INT PRIMARY KEY, u INT, FOREIGN KEY (u) REFERENCES q (u))", "INSERT INTO q VALUES (1, 10), (2, 20)", "INSERT INTO cq VALUES (1, 10)",
    ] {
        assert!(c.run(q).await.starts_with("ok"), "{q}");
    }
    for (sql, code) in [
        ("UPDATE o SET id = 3 WHERE id = 1", "1451"), ("UPDATE o SET id = 3 WHERE id = 2", "1062"), ("UPDATE o SET u = 20 WHERE id = 1", "1062"), ("UPDATE o SET id = 9, u = 20 WHERE id = 1", "1451"), ("UPDATE o SET id = 3 WHERE id = 8", "1451"),
        ("UPDATE p SET id = 2 WHERE id = 1", "1062"), ("UPDATE q SET u = 20 WHERE id = 1", "1451"), ("UPDATE q SET id = 2 WHERE id = 1", "1062"), ("UPDATE q SET id = 2, u = 30 WHERE id = 1", "1062"),
        ("INSERT INTO o VALUES (1, 77, NULL) ON DUPLICATE KEY UPDATE id = 3", "1451"), ("UPDATE o SET r = 99, u = 10 WHERE id = 3", "1062"), ("INSERT INTO o VALUES (3, 40, 99)", "1062"),
    ] {
        let said = c.run(sql).await;
        assert!(said.starts_with(code), "{sql}: {said}");
    }
    let said = c.run("UPDATE IGNORE o SET id = 3 WHERE id = 1; SHOW WARNINGS").await;
    assert!(said.starts_with("ok 0\nWarning|1451|"), "{said}");
    assert_eq!(c.run("SELECT id, u, r FROM o; SELECT * FROM c").await, "1|10|NULL\n2|20|1\n3|30|NULL\n8|80|8\n1|1");
}

/// While nothing may be written, whatever would is refused, and so is a transaction that has only read. One that had
/// written comes to its end, reading goes on, and so does all of it when it may be again.
#[tokio::test(flavor = "multi_thread")]
async fn a_database_that_takes_no_writes() {
    let s = Server::start().await;
    let (mut c, mut had, mut read) = (s.connect(Some("test")).await, s.connect(Some("test")).await, s.connect(Some("test")).await);
    c.run("CREATE TABLE t (id INT PRIMARY KEY, v INT); INSERT INTO t VALUES (1, 1), (2, 2), (3, 3); CREATE TABLE p (id INT) PARTITION BY HASH (id) PARTITIONS 2; CREATE VIEW w AS SELECT * FROM t; CREATE FUNCTION f() RETURNS INT DETERMINISTIC BEGIN INSERT INTO t VALUES (50, 0); RETURN 1; END").await;
    assert_eq!(had.run("BEGIN; INSERT INTO t VALUES (4, 4)").await, "ok 0\nok 1");
    assert_eq!(read.run("BEGIN; SELECT COUNT(*) FROM t").await, "ok 0\n3");
    c.run("CREATE TEMPORARY TABLE own (id INT)").await;
    let mut none = s.connect(Some("test")).await;
    assert_eq!(none.run("BEGIN; UPDATE t SET v = 9 WHERE id = 99").await, "ok 0\nok 0");
    s.engine.may_grow(Some(0));
    s.engine.may_write(false);
    assert!(none.run("UPDATE t SET v = 9 WHERE id = 1").await.starts_with("1290 "));
    assert_eq!(none.run("ROLLBACK").await, "ok 0");
    for sql in [
        "INSERT INTO t VALUES (5, 5)", "REPLACE INTO t VALUES (1, 5)", "UPDATE t SET v = 0", "DELETE FROM t WHERE id = 1", "INSERT INTO w VALUES (6, 6)", "SELECT f()", "CREATE TABLE x (id INT)", "CREATE TABLE x SELECT * FROM t", "ALTER TABLE t ADD n INT", "TRUNCATE t",
        "DROP TABLE t", "RENAME TABLE t TO u", "CREATE INDEX v ON t (v)", "ALTER TABLE p TRUNCATE PARTITION p0", "DROP VIEW w", "CREATE DATABASE d", "DROP DATABASE test", "CREATE USER x", "GRANT SELECT ON test.* TO app", "CREATE TRIGGER g BEFORE INSERT ON t FOR EACH ROW SET NEW.v = 1", "DROP FUNCTION f",
    ] {
        let said = c.run(sql).await;
        assert!(said.starts_with("1290 This account's databases store too much with their history, so nothing can be written for now: "), "{sql}: {said}");
    }
    assert!(read.run("INSERT INTO t VALUES (7, 7)").await.starts_with("1290 "));
    assert_eq!(c.run("SELECT COUNT(*) FROM w; SET @a = 1; BEGIN; SELECT id FROM t WHERE id = 1 FOR UPDATE; COMMIT; USE test").await, "3\nok 0\nok 0\n1\nok 0\nok 0");
    assert!(!c.run("SHOW TABLES").await.starts_with("1290"));
    s.engine.may_grow(None);
    assert_eq!(had.run("UPDATE t SET v = 40 WHERE id = 4; COMMIT; SELECT v FROM t WHERE id = 4").await, "ok 1\nok 0\n40");
    assert!(had.run("DELETE FROM t WHERE id = 4").await.starts_with("1290 "));
    assert_eq!(c.run("INSERT INTO own VALUES (1), (2); SELECT COUNT(*) FROM own").await, "ok 2\n2");
    // What it wrote to a temporary table, or meant to write and didn't, is no beginning.
    for begins in ["INSERT INTO own VALUES (3)", "DELETE FROM own"] {
        let said = c.run(&format!("BEGIN; {begins}; UPDATE t SET v = 9 WHERE id = 1")).await;
        assert!(said.lines().last().unwrap().starts_with("1290 "), "{begins}: {said}");
        assert_eq!(c.run("INSERT INTO own VALUES (4); COMMIT; SELECT v FROM t WHERE id = 1").await, "ok 1\nok 0\n1");
    }
    s.engine.may_write(true);
    // (Its transaction would keep the table as it is.)
    assert_eq!(read.run("ROLLBACK").await, "ok 0");
    assert_eq!(c.run("INSERT INTO t VALUES (5, 5); ALTER TABLE t ADD n INT; DROP TABLE t; CREATE USER x").await, "ok 1\nok 0\nok 0\nok 0");
}

/// An index is asked for numbers of another type than its column's, and finds what a look at every row finds: at bounds
/// between two values, beyond the type's ends, and past 2^53, where several integers are one double.
#[tokio::test(flavor = "multi_thread")]
async fn an_index_finds_numbers_of_every_type() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    // Those that are looked for in ways of their own; and the others too where that takes seconds, not minutes.
    let mut types = vec!["TINYINT", "BIGINT", "BIGINT UNSIGNED", "DECIMAL(8,1)", "DECIMAL(30,10)", "FLOAT"];
    if cfg!(not(debug_assertions)) {
        types.extend(["TINYINT UNSIGNED", "SMALLINT", "MEDIUMINT", "INT", "INT UNSIGNED", "DECIMAL(20,0)", "DOUBLE", "YEAR"]);
    }
    let values = ["0", "1", "2", "3", "4", "-1", "-3", "126", "127", "-128", "255", "2.5", "0.1", "0.3", "2147483647", "4294967295", "9007199254740991", "9007199254740992", "9007199254740993", "9007199254740994", "-9007199254740993", "9223372036854775807", "9223372036854775806", "-9223372036854775808", "18446744073709551615", "99999999999"];
    let constants = [
        "3e0", "2.5e0", "-0e0", "0e0", "1e30", "-1e30", "1e-300", "-1e-300", "1e300", "126.5e0", "127.5e0", "-128.4e0", "-128.6e0", "0.1e0", "0.3e0", "0.30000000000000004e0", "-0.4e0", "255.4e0", "4294967295e0",
        "9007199254740991e0", "9007199254740992e0", "9007199254740994e0", "-9007199254740992e0", "9223372036854775807e0", "-9223372036854775808e0", "18446744073709551615e0", "3.0", "2.5", "-0.4", "9007199254740993.0", "9007199254740992.5", "99999999999", "99999999999.5", "1e40",
        "18446744073709551616", "'3'", "'3.0'", "'2.5'", "'3e0'", "'3x'", "'9007199254740993'", "'9007199254740993.0'", "TRUE", "NULL",
    ];
    let mut wrong = String::new();
    for ty in types {
        // Each value by itself, and the column first and second in an index.
        c.run(&format!("DROP TABLE IF EXISTS t; CREATE TABLE t (id INT PRIMARY KEY, a {ty}, one INT, KEY a (a), KEY d (a DESC), KEY b (one, a)); SET sql_mode = ''; INSERT INTO t VALUES {}; INSERT INTO t VALUES (99, NULL, 1); SET sql_mode = DEFAULT",
            values.iter().enumerate().map(|(n, v)| format!("({n}, {v}, 1)")).collect::<Vec<_>>().join(", "))).await;
        for v in constants {
            c.run(&format!("SET @v = {v}")).await;
            let ops = ["=", "<=>", "<", "<=", ">", ">="].map(|op| format!("a {op} #"));
            for cond in ops.into_iter().chain(["NOT a > #", "NOT a = #", "a IN (#, 1)", "a IN (3e0, #, 3)", "a BETWEEN # AND 126.5e0", "a BETWEEN 0.5 AND #", "a > # AND a < 9007199254740993"].map(String::from)) {
                for v in [v, "@v"].into_iter().take(if cond == "a = #" || cond == "a > #" { 2 } else { 1 }) {
                    let cond = cond.replace('#', v);
                    let mut found = Vec::new();
                    for (hint, first) in [("IGNORE INDEX (a, d, b)", ""), ("FORCE INDEX (a)", ""), ("FORCE INDEX (d)", ""), ("FORCE INDEX (b)", "one = 1e0 AND ")] {
                        found.push(c.run(&format!("SELECT id FROM t {hint} WHERE {first}{cond} ORDER BY id")).await);
                    }
                    if found.iter().any(|f| *f != found[0]) {
                        wrong += &format!("{ty}: {cond} ({v}): {found:?}\n");
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.lines().count(), wrong.lines().take(40).collect::<Vec<_>>().join("\n"));
}

/// And it keeps no other row from others. As many as 8.4.13 locks, or one more at a bound.
#[tokio::test(flavor = "multi_thread")]
async fn numbers_of_another_type_lock_their_rows() {
    let s = Server::start().await;
    let (mut c, mut other) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
    c.run("CREATE TABLE i (id INT PRIMARY KEY, o INT, u INT UNSIGNED, b BIGINT, m DECIMAL(8,1), w DECIMAL(30,10), f FLOAT, a INT, c INT, KEY (o), KEY (u), KEY (b), KEY (m), KEY (w), KEY (f), KEY (a, c)); INSERT INTO i SELECT n, n % 100, n % 100, n % 100, n % 100 + 0.5, n % 100 + 0.5, n % 100 + 0.5, n % 10, n % 100 FROM (WITH RECURSIVE x AS (SELECT 1 n UNION ALL SELECT n + 1 FROM x WHERE n < 1000) SELECT n FROM x) d; ANALYZE TABLE i; SET @i = 3, @t = '3', @d = 3e0, @m = 3.0").await;
    let mut wrong = String::new();
    for (cond, most) in [
        ("id = 3e0", 1), ("id <=> 3e0", 1), ("id IN (3e0, 7)", 2), ("id > 995.5e0", 5), ("id < 3e0", 3), ("id BETWEEN 2.5e0 AND 5.5e0", 4), ("id = 3.5e0", 0), ("id = 1e30", 0), ("o = 3e0", 10), ("o = 3.0", 10), ("o = 3.5", 0), ("o IN (3.0, 4)", 20), ("o > 97.5", 20), ("u = 3e0", 10), ("u = -1e0", 0),
        ("b = 3e0", 10), ("b IN (3e0, 7)", 20), ("b = 9007199254740993e0", 0), ("b > 97.5e0", 20), ("m = 3.5e0", 10), ("m IN (3.5e0, 4.5)", 20), ("w = 3.5e0", 10), ("w > 98.4e0", 20), ("f = 3.5e0", 10), ("f = 3.5", 10), ("a = 3e0 AND c = 13e0", 10), ("a = 3 AND c > 80.5e0", 21), ("a = 3e0 AND c IN (13e0, 23)", 20),
        ("o = @i", 10), ("o = @t", 10), ("o = @d", 10), ("o = @m", 10), ("id = @i", 1), ("b = @t", 10), ("o = '3.0'", 10), ("o = SQRT(9)", 10), ("NOT o > 1e0", 21), ("NOT (o <> 3)", 10), ("NOT id >= 3", 3),
    ] {
        for q in [format!("SELECT id FROM i WHERE {cond} FOR UPDATE"), format!("UPDATE i SET c = c + 1 WHERE {cond}"), format!("DELETE FROM i WHERE {cond}")] {
            let said = c.run(&format!("BEGIN; {q}")).await;
            let locked = 1000 - other.run("SELECT id FROM i FOR UPDATE SKIP LOCKED").await.lines().count();
            c.run("ROLLBACK").await;
            if locked > most {
                wrong += &format!("{q}: {locked} locked, not {most} ({})\n", said.lines().next().unwrap_or(""));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
    // One that the statement gives a value is another at each row.
    assert_eq!(c.run("SET @n = 0").await, "ok 0");
    assert_eq!(c.run("SELECT id FROM i WHERE id = @n + 1 AND (@n := @n + 1) < 4 ORDER BY id").await, "1\n2\n3");
}

/// A user variable is what it is at each row, where a trigger or a function changes it meanwhile. (As 8.4.13.)
#[tokio::test]
async fn a_trigger_changes_the_variable_a_statement_reads() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, n INT, d INT); CREATE VIEW v AS SELECT * FROM t; CREATE TABLE plain (id INT PRIMARY KEY, d INT)").await;
    c.run("CREATE FUNCTION bump() RETURNS INT NO SQL BEGIN SET @a = @a + 1; RETURN @a; END").await;
    c.run("CREATE TRIGGER u BEFORE UPDATE ON t FOR EACH ROW SET @a = @a + 1").await;
    c.run("CREATE TRIGGER i BEFORE INSERT ON t FOR EACH ROW BEGIN DECLARE x INT; SET x = bump(); END").await;
    let rows = "INSERT INTO t VALUES (1, 1, 0), (2, 2, 0), (3, 3, 0)";
    for (q, left) in [
        ("UPDATE t SET d = @a ORDER BY id", "1|1\n2|2\n3|3"), ("UPDATE v SET d = @a ORDER BY id", "1|1\n2|2\n3|3"), ("INSERT INTO t VALUES (4, 4, @a), (5, 5, @a)", "1|0\n2|0\n3|0\n4|1\n5|2"),
        ("REPLACE INTO t VALUES (1, 1, @a), (2, 2, @a)", "1|1\n2|2\n3|0"),
    ] {
        c.run(&format!("DELETE FROM t; {rows}")).await;
        c.run("SET @a = 1").await;
        c.run(q).await;
        assert_eq!(c.run("SELECT id, d FROM t ORDER BY id").await, left, "{q}");
    }
    c.run("SET @a = 0; INSERT INTO plain VALUES (1, 0), (2, 0)").await;
    assert_eq!(c.run("SELECT id, @a, bump(), @a FROM plain ORDER BY id").await, "1|0|1|1\n2|1|2|2");
}

/// Every statement that takes parameters gets their values, also one that plans a query of its own. (As 8.4.13.)
#[tokio::test]
async fn no_statement_loses_its_parameters() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, a VARCHAR(5)); INSERT INTO t VALUES (1, 'x'), (2, 'y'); SET @v = 2, @w = 'abc', @n = 10").await;
    c.run("CREATE PROCEDURE p(IN x INT) SELECT x + 1 AS px").await;
    for (q, using, ask, left) in [
        ("CREATE TABLE m1 SELECT id FROM t WHERE id = ?", "@v", "SELECT * FROM m1", "2"), ("CREATE TEMPORARY TABLE m2 (z INT) SELECT ? w, id FROM t", "@w", "SELECT * FROM m2", "NULL|abc|1\nNULL|abc|2"),
        ("CREATE TABLE IF NOT EXISTS m3 AS SELECT id + ? s FROM t LIMIT ?", "@n, @v", "SELECT * FROM m3", "11\n12"), ("CREATE TABLE m4 SELECT ? n FROM t", "@n", "SELECT * FROM m4", "10\n10"),
        ("CREATE TABLE m5 SELECT * FROM (SELECT id FROM t WHERE a = ? UNION SELECT ?) x", "@w, @n", "SELECT * FROM m5", "10"),
        ("SET @z = ?", "@n", "SELECT @z", "10"), ("SELECT id INTO @y FROM t WHERE id = ?", "@v", "SELECT @y", "2"),
        ("INSERT INTO m1 SELECT id + ? FROM t", "@n", "SELECT * FROM m1 ORDER BY id", "2\n11\n12"), ("REPLACE INTO t SELECT id + ?, ? FROM t", "@n, @w", "SELECT * FROM t ORDER BY id", "1|x\n2|y\n11|abc\n12|abc"),
        ("UPDATE t a, t b SET a.a = ? WHERE a.id = b.id AND b.id = ?", "@n, @v", "SELECT * FROM t WHERE id < 3 ORDER BY id", "1|x\n2|10"), ("DELETE a FROM t a, t b WHERE a.id = b.id AND b.id = ?", "@v", "SELECT id FROM t ORDER BY id", "1\n11\n12"),
    ] {
        c.run(&format!("PREPARE s FROM '{q}'")).await;
        let said = c.run(&format!("EXECUTE s USING {using}")).await;
        assert_eq!(c.run(ask).await, left, "{q}: {said}");
    }
    c.run("PREPARE s FROM 'CALL p(?)'").await;
    assert!(c.run("EXECUTE s USING @n").await.starts_with("11"));
    c.run("PREPARE s FROM 'EXPLAIN SELECT * FROM t WHERE id = ?'").await;
    assert!(c.run("SET @n = 11; EXECUTE s USING @n").await.contains("const"));
}

/// ORDER BY a window's result by its name beside DISTINCT, and ANY_VALUE of a column that isn't grouped. (As 8.4.13.)
#[tokio::test]
async fn named_windows_and_any_value() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, n INT, v VARCHAR(5)); INSERT INTO t VALUES (1, 1, 'a'), (2, 1, 'a'), (3, 2, 'b'), (4, 2, 'b'), (5, 2, 'b')").await;
    for (q, said) in [
        ("SELECT DISTINCT ROW_NUMBER() OVER (ORDER BY id) r FROM t ORDER BY r DESC LIMIT 2", "5\n4"), ("SELECT DISTINCT v, COUNT(*) OVER (PARTITION BY v) c FROM t ORDER BY c DESC, v", "b|3\na|2"),
        ("SELECT v, COUNT(*) OVER (PARTITION BY v) c FROM t ORDER BY c DESC, id LIMIT 1", "b|3"), ("SELECT n, ANY_VALUE(v) x FROM t GROUP BY n ORDER BY n", "1|a\n2|b"),
        ("SELECT COUNT(*), ANY_VALUE(n > 0) FROM t", "5|1"), ("SELECT n FROM t GROUP BY n ORDER BY ANY_VALUE(v) DESC", "2\n1"), ("SELECT n, CONCAT(ANY_VALUE(v), MAX(v)) FROM t GROUP BY n ORDER BY n", "1|aa\n2|bb"),
        ("SELECT ANY_VALUE(v) FROM t WHERE id = 3", "b"),
    ] {
        assert_eq!(c.run(q).await, said, "{q}");
    }
    assert!(c.run("SELECT n, v FROM t GROUP BY n").await.starts_with("1055 "));
    assert!(c.run("SELECT n, ANY_VALUE(v), v FROM t GROUP BY n").await.starts_with("1055 "));
}

/// Columns that the GROUP BY doesn't decide. 8.4.13 takes some of them for decided and answers any row's, NULL beside 5 for the third.
/// (What is answered or refused as there is in the script query/decided_by_keys.)
#[tokio::test]
async fn a_column_that_groups_do_not_decide_is_refused() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE a (id INT PRIMARY KEY, k INT); INSERT INTO a VALUES (1, 1), (2, 2), (3, 9); CREATE TABLE b (id INT PRIMARY KEY, n INT); INSERT INTO b VALUES (1, 1), (2, 2)").await;
    c.run("CREATE TABLE t (s VARCHAR(9) PRIMARY KEY, n INT, v VARCHAR(9) COLLATE utf8mb4_bin UNIQUE, w VARCHAR(9)); INSERT INTO t VALUES ('1', 1, 'a', 'a'), ('01', 2, 'A', 'A')").await;
    for q in [
        "SELECT d.id, d.r FROM (SELECT a.id, ROW_NUMBER() OVER (ORDER BY a.id, b.id) r FROM a JOIN b) d GROUP BY d.id",
        "SELECT x.m, x.n FROM a, LATERAL (SELECT MAX(b.n) m, MIN(b.n + a.id) n FROM b) x GROUP BY x.m",
        "SELECT x.p, x.f FROM a LEFT JOIN LATERAL (SELECT NULLIF(b.n, 1) p, 5 f FROM b WHERE b.id = a.k) x ON TRUE GROUP BY x.p",
        // What a query in a LATERAL one reads of the row beside that.
        "SELECT l.c FROM a, LATERAL (SELECT d.id, d.c FROM (SELECT b.id, b.n + a.k c FROM b) d) l GROUP BY l.id",
        "SELECT l.c FROM a, LATERAL (SELECT d.n, d.c FROM (SELECT b.n, COUNT(*) + a.k c FROM b GROUP BY b.n) d) l GROUP BY l.n",
        "SELECT l.n FROM a, LATERAL (SELECT d.id, d.n FROM (SELECT x.id, b.n FROM b x JOIN b ON b.id = a.k) d) l GROUP BY l.id",
        "SELECT l.c FROM a, LATERAL (SELECT b.id, (SELECT MAX(y.n) FROM b y WHERE y.id = a.k) c FROM b) l GROUP BY l.id",
        "SELECT l.n FROM a, LATERAL (SELECT x.id, y.n FROM b x LEFT JOIN b y ON y.id = x.id AND x.n = a.k) l GROUP BY l.id",
        "SELECT l.n FROM a, LATERAL (SELECT x.id, y.n FROM b x LEFT JOIN (SELECT b.id, b.n FROM b WHERE b.n = a.k) y ON y.id = x.id) l GROUP BY l.id",
        "SELECT l.r FROM a, LATERAL (SELECT d.id, d.r FROM (SELECT b.id, RAND() + a.k r FROM b) d) l GROUP BY l.id",
        // A key that is NULL for a row that is there, and for one that isn't.
        "SELECT g.c FROM a LEFT JOIN (SELECT NULLIF(b.id, 1) k, COUNT(*) c FROM b GROUP BY NULLIF(b.id, 1)) g ON g.c = a.k GROUP BY g.k",
        // Texts that are equal to one number, or in another collation.
        "SELECT t.n FROM t JOIN a ON a.id = t.s GROUP BY a.id",
        "SELECT n, COUNT(*) FROM t WHERE s = 1",
        "SELECT s, COUNT(*) FROM t WHERE s = 1",
        "SELECT n, COUNT(*) FROM t WHERE v = 'a' COLLATE utf8mb4_0900_ai_ci",
        "SELECT v, COUNT(*) FROM t WHERE w = v GROUP BY w",
        "SELECT d.h FROM (SELECT w, HEX(w) h FROM t) d GROUP BY d.w",
    ] {
        let said = c.run(q).await;
        assert!(said.starts_with("1055 ") || said.starts_with("1140 "), "{q}: {said}");
    }
    // (Beside a row that is known in full it is.)
    for q in [
        "SELECT a.id, l.c FROM a, LATERAL (SELECT d.id, d.c FROM (SELECT b.id, b.n + a.k c FROM b) d) l GROUP BY a.id, l.id ORDER BY a.id, l.id LIMIT 3",
        "SELECT a.id, l.c FROM a, LATERAL (SELECT b.id, b.n + a.k c FROM b) l GROUP BY a.id, l.id ORDER BY a.id, l.id LIMIT 3",
        "SELECT a.id, l.c FROM a LEFT JOIN LATERAL (SELECT b.id, b.n + a.k c FROM b) l ON TRUE GROUP BY a.id, l.id ORDER BY a.id, l.id LIMIT 3",
    ] {
        assert_eq!(c.run(q).await, "1|2\n1|3\n2|3", "{q}");
    }
    // (Groups that IN leaves out are only its own.)
    c.run("SET sql_mode = ''").await;
    assert_eq!(c.run("SELECT COUNT(*) FROM (SELECT k IN (VALUES ROW(1)) x, id % 2 m FROM a GROUP BY id % 2) d").await, "2");
    assert_eq!(c.run("SELECT 1 IN (VALUES ROW(1), ROW(2)), (SELECT COUNT(*) FROM (SELECT id % 2 m FROM a GROUP BY m) d)").await, "1|2");
}

/// The select list of INSERT … SELECT is evaluated for each row just before that is written: what a trigger makes of a user
/// variable, and what a function finds in the table. (All of it is what 8.4.13 left in `u`, and `@a`.)
#[tokio::test]
async fn an_insert_evaluates_its_select_list_row_by_row() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, n INT, g INT); INSERT INTO t VALUES (1, 5, 1), (2, 4, 1), (3, 3, 2), (4, 2, 2), (5, 1, 3); CREATE VIEW w AS SELECT id, n, g FROM t; CREATE TABLE u (k INT AUTO_INCREMENT PRIMARY KEY, a INT, b INT, seen INT); CREATE TABLE plain LIKE u").await;
    c.run("CREATE TRIGGER ui BEFORE INSERT ON u FOR EACH ROW BEGIN SET NEW.seen = @a; SET @a = @a + 10; END").await;
    c.run("CREATE FUNCTION f(x INT) RETURNS INT NO SQL BEGIN SET @a = @a + x; RETURN @a; END").await;
    c.run("CREATE FUNCTION r() RETURNS INT NO SQL RETURN @a").await;
    c.run("CREATE FUNCTION c() RETURNS INT READS SQL DATA RETURN (SELECT COUNT(*) FROM u)").await;
    let mut wrong = String::new();
    for (into, q, left) in [
        ("u", "SELECT id, @a FROM t", "1/1/1 2/11/11 3/21/21 4/31/31 5/41/41|51"),
        ("u", "SELECT id, @a FROM t ORDER BY id", "1/1/1 2/11/11 3/21/21 4/31/31 5/41/41|51"),
        ("u", "SELECT id, @a FROM t ORDER BY n", "5/1/1 4/11/11 3/21/21 2/31/31 1/41/41|51"),
        ("u", "SELECT id, @a FROM t ORDER BY n LIMIT 3", "5/1/1 4/11/11 3/21/21|31"),
        ("u", "SELECT id, @a FROM (SELECT id FROM t LIMIT 10) d", "1/1/1 2/11/11 3/21/21 4/31/31 5/41/41|51"),
        ("u", "SELECT id, f(1) FROM t ORDER BY id", "1/2/2 2/13/13 3/24/24 4/35/35 5/46/46|56"),
        ("u", "SELECT id, r() FROM t ORDER BY id", "1/1/1 2/11/11 3/21/21 4/31/31 5/41/41|51"),
        ("u", "SELECT id, r() FROM t ORDER BY n", "5/1/1 4/11/11 3/21/21 2/31/31 1/41/41|51"),
        ("u", "SELECT id, c() FROM t ORDER BY id", "1/0/1 2/1/11 3/2/21 4/3/31 5/4/41|51"),
        ("u", "SELECT id, c() FROM t ORDER BY n", "5/0/1 4/1/11 3/2/21 2/3/31 1/4/41|51"),
        ("u", "SELECT id, @a := id FROM t ORDER BY id", "1/1/1 2/2/2 3/3/3 4/4/4 5/5/5|15"),
        ("u", "SELECT id, @a := @a + 1 FROM t ORDER BY n", "5/2/2 4/13/13 3/24/24 2/35/35 1/46/46|56"),
        ("u", "SELECT id, CONCAT(@a, '') FROM t ORDER BY id", "1/1/1 2/11/11 3/21/21 4/31/31 5/41/41|51"),
        ("u", "SELECT SQL_BUFFER_RESULT id, @a FROM t ORDER BY id", "1/1/1 2/11/11 3/21/21 4/31/31 5/41/41|51"),
        ("plain", "SELECT id, @a FROM t", "1/1 2/1 3/1 4/1 5/1|1"),
        ("plain", "SELECT id, @a FROM t ORDER BY id", "1/1 2/1 3/1 4/1 5/1|1"),
        ("plain", "SELECT id, @a FROM t ORDER BY n", "5/1 4/1 3/1 2/1 1/1|1"),
        ("plain", "SELECT id, f(1) FROM t ORDER BY id", "1/2 2/3 3/4 4/5 5/6|6"),
        ("plain", "SELECT id, @a := @a + 1 FROM t ORDER BY n", "5/2 4/3 3/4 2/5 1/6|6"),
    ] {
        c.run("TRUNCATE u; TRUNCATE plain; SET @a = 0").await;
        c.run("SET @a = 1").await;
        let said = c.run(&format!("INSERT INTO {into} (a, b) {q}")).await;
        let is = c.run(&format!("SELECT GROUP_CONCAT(CONCAT_WS('/', a, b, seen) ORDER BY k SEPARATOR ' '), @a FROM {into}")).await;
        if is != left {
            wrong += &format!("{q}: {said}\n  {is}\n  {left}\n");
        }
    }
    let all = "SELECT GROUP_CONCAT(CONCAT_WS('/', k, IFNULL(a, '-'), IFNULL(b, '-'), IFNULL(seen, '-')) ORDER BY k SEPARATOR ' '), @a FROM u";
    for (q, left) in [
        ("REPLACE INTO u (k, a) SELECT id, @a FROM t ORDER BY id", "1/1/-/1 2/11/-/11 3/21/-/21 4/31/-/31 5/41/-/41|51"),
    ] {
        c.run("TRUNCATE u; INSERT INTO u (k, a) VALUES (1, 1), (2, 2), (3, 3); SET @a = 1").await;
        let said = c.run(q).await;
        let is = c.run(all).await;
        if is != left {
            wrong += &format!("{q}: {said}\n  {is}\n  {left}\n");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
    // What the trigger changes is read in a condition, an order, beside groups or over a join, or the table is filled from itself: that hangs on the plan, and isn't stored.
    for q in [
        "SELECT id, IF(@a > 20, 1, 0) FROM t ORDER BY id",
        "SELECT k + 5, @a FROM u ORDER BY k",
        "SELECT k, @a FROM u ORDER BY a",
        "SELECT id, @a FROM t WHERE id < 3 UNION ALL SELECT id, @a FROM t WHERE id > 3",
        "SELECT id, @a FROM t WHERE id < 3 UNION SELECT id, @a FROM t WHERE id > 3",
        "SELECT g, @a FROM t GROUP BY g",
        "SELECT g, SUM(n) + @a FROM t GROUP BY g",
        "SELECT g, SUM(n + @a) FROM t GROUP BY g",
        "SELECT DISTINCT g, @a FROM t",
        "SELECT id, x FROM (SELECT id, @a AS x FROM t LIMIT 10) d",
        "SELECT id, ROW_NUMBER() OVER (ORDER BY id) + @a FROM t",
        "SELECT id, (SELECT @a) FROM t",
        "SELECT id, (SELECT @a + x.n FROM t x WHERE x.id = t.id) FROM t",
        "SELECT id, @a FROM w ORDER BY id",
        "SELECT t.id, @a FROM t JOIN t y ON y.id = t.id ORDER BY t.id",
        "SELECT t.id, @a FROM t JOIN t y ON y.n = t.n ORDER BY t.id",
        "SELECT id, @a FROM t ORDER BY @a, id DESC", "SELECT n, @a + 1 FROM t WHERE id > @a / 10", "SELECT id, @a FROM t WHERE @a < 25 ORDER BY id", "SELECT id, @a FROM t WHERE @a < 25 ORDER BY n", "SELECT g, MAX(n) FROM t GROUP BY g HAVING @a < 15"] {
        assert!(c.run(&format!("INSERT INTO u (a, b) {q}")).await.starts_with("1235 "), "{q}");
    }
}

/// An expression makes a text of an ENUM and a SET: it sorts, compares and is stored as one. (MIN and MAX in groups
/// answer the ENUM again. Types and orders are 8.4.13's.)
#[tokio::test]
async fn an_enum_in_an_expression_is_a_text() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, e ENUM('open','new','Done','archived'), s SET('open','new','Done')); INSERT INTO t VALUES (1,'new','new'),(2,'open','open'),(3,'Done','Done'),(4,'archived','open,new'),(5,NULL,NULL),(6,'new',''),(7,'open','new,Done')").await;
    let mut wrong = String::new();
    for (x, ty, order) in [
        ("e", "enum('open','new','Done','archived')", "5271634"),
        ("COALESCE(e, NULL)", "varchar(8)", "5431627"),
        ("COALESCE(e)", "varchar(8)", "5431627"),
        ("IFNULL(e, NULL)", "varchar(8)", "5431627"),
        ("IFNULL(NULL, e)", "varchar(8)", "5431627"),
        ("IFNULL(e, e)", "varchar(8)", "5431627"),
        ("IF(id < 9, e, NULL)", "varchar(8)", "5431627"),
        ("IF(id < 9, e, e)", "varchar(8)", "5431627"),
        ("CASE WHEN id < 9 THEN e END", "varchar(8)", "5431627"),
        ("CASE WHEN id < 9 THEN e ELSE e END", "varchar(8)", "5431627"),
        ("NULLIF(e, 'x')", "varchar(8)", "5431627"),
        ("NULLIF(e, NULL)", "varchar(8)", "5431627"),
        ("GREATEST(e, e)", "varchar(8)", "5431627"),
        ("ELT(1, e)", "varchar(8)", "5431627"),
        ("(SELECT e)", "enum('open','new','Done','archived')", "5271634"),
        ("(SELECT x.e FROM t x WHERE x.id = t.id)", "varchar(8)", "5431627"),
        ("ANY_VALUE(e)", "varchar(8)", "5431627"),
        ("LAG(e, 0) OVER (ORDER BY id)", "varchar(8)", "5431627"),
        ("FIRST_VALUE(e) OVER (PARTITION BY id)", "varchar(8)", "5431627"),
        ("MAX(e) OVER (PARTITION BY id)", "varchar(8)", "5431627"),
        ("NTH_VALUE(e, 1) OVER (PARTITION BY id)", "varchar(8)", "5431627"),
        ("s", "set('open','new','Done')", "5621437"),
        ("COALESCE(s, NULL)", "varchar(13)", "5631724"),
        ("COALESCE(s)", "varchar(13)", "5631724"),
        ("IFNULL(s, NULL)", "varchar(13)", "5631724"),
        ("IFNULL(NULL, s)", "varchar(13)", "5631724"),
        ("IFNULL(s, s)", "varchar(13)", "5631724"),
        ("IF(id < 9, s, NULL)", "varchar(13)", "5631724"),
        ("IF(id < 9, s, s)", "varchar(13)", "5631724"),
        ("CASE WHEN id < 9 THEN s END", "varchar(13)", "5631724"),
        ("CASE WHEN id < 9 THEN s ELSE s END", "varchar(13)", "5631724"),
        ("NULLIF(s, 'x')", "varchar(13)", "5631724"),
        ("NULLIF(s, NULL)", "varchar(13)", "5631724"),
        ("GREATEST(s, s)", "varchar(13)", "5631724"),
        ("ELT(1, s)", "varchar(13)", "5631724"),
        ("(SELECT s)", "set('open','new','Done')", "5621437"),
        ("(SELECT x.s FROM t x WHERE x.id = t.id)", "varchar(13)", "5631724"),
        ("ANY_VALUE(s)", "varchar(13)", "5631724"),
        ("LAG(s, 0) OVER (ORDER BY id)", "varchar(13)", "5631724"),
        ("FIRST_VALUE(s) OVER (PARTITION BY id)", "varchar(13)", "5631724"),
        ("MAX(s) OVER (PARTITION BY id)", "varchar(13)", "5631724"),
        ("NTH_VALUE(s, 1) OVER (PARTITION BY id)", "varchar(13)", "5631724"),
    ] {
        c.run(&format!("DROP TABLE IF EXISTS m; CREATE TABLE m AS SELECT id, {x} r FROM t")).await;
        let is = c.run("SELECT COLUMN_TYPE FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = 'test' AND TABLE_NAME = 'm' AND COLUMN_NAME = 'r'").await;
        let sorted = c.run(&format!("SELECT id, {x} r FROM t ORDER BY r, id")).await.lines().map(|l| l.split('|').next().unwrap().to_string()).collect::<String>();
        if (&is[..], &sorted[..]) != (ty, order) {
            wrong += &format!("{x}: {is} {sorted}, not {ty} {order}\n");
        }
    }
    for (x, ty, order) in [
        ("MAX(e)", "enum('open','new','Done','archived')", "120"),
        ("MIN(e)", "enum('open','new','Done','archived')", "201"),
        ("ANY_VALUE(e)", "varchar(8)", "012"),
        ("MAX(s)", "set('open','new','Done')", "210"),
        ("MIN(s)", "set('open','new','Done')", "021"),
        ("ANY_VALUE(s)", "varchar(13)", "012"),
    ] {
        c.run(&format!("DROP TABLE IF EXISTS m; CREATE TABLE m AS SELECT id % 3 g, {x} r FROM t GROUP BY g")).await;
        let is = c.run("SELECT COLUMN_TYPE FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = 'test' AND TABLE_NAME = 'm' AND COLUMN_NAME = 'r'").await;
        let sorted = c.run(&format!("SELECT id % 3 g, {x} r FROM t GROUP BY g ORDER BY r, g")).await.lines().map(|l| l.split('|').next().unwrap().to_string()).collect::<String>();
        if (&is[..], &sorted[..]) != (ty, order) {
            wrong += &format!("{x} in groups: {is} {sorted}, not {ty} {order}\n");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
    // Beside a function of NULL too, which is binary by itself.
    assert_eq!(c.run("SELECT id FROM t WHERE COALESCE(e, UPPER(NULL)) = 'NEW' ORDER BY id").await, "1\n6");
    assert_eq!(c.run("SELECT id FROM t WHERE COALESCE(s, RPAD(NULL, 2, '*')) IN ('NEW', 'OPEN') ORDER BY id").await, "1\n2");
}

/// A parameter is what stands beside it, whatever the client sends it as: exact beside an integer or a DECIMAL.
/// (Each is 8.4.13's: the type of the column a table gets from it, and its value.)
#[tokio::test]
async fn a_parameter_has_the_type_of_what_stands_beside_it() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE a (id INT PRIMARY KEY, b BIGINT, bu BIGINT UNSIGNED, m DECIMAL(24,4), d DOUBLE, s VARCHAR(20)); INSERT INTO a VALUES (1, 9007199254740993, 9007199254740993, 12345678901234567.88, 2.5, '3')").await;
    let mut wrong = String::new();
    for (x, v, ty, value) in [
        ("id + ?", "3", "bigint", "4"),
        ("id + ?", "2.5", "decimal(65,30)", "3.500000000000000000000000000000"),
        ("id + ?", "2.5e0", "double", "3.5"),
        ("id + ?", "'3'", "bigint", "4"),
        ("id + ?", "'2.5'", "decimal(65,30)", "3.500000000000000000000000000000"),
        ("id + ?", "NULL", "bigint", "NULL"),
        ("id + ?", "CAST(9007199254740993 AS SIGNED)", "bigint", "9007199254740994"),
        ("id + ?", "'9007199254740993'", "bigint", "9007199254740994"),
        ("m + ?", "3", "decimal(65,30)", "12345678901234570.880000000000000000000000000000"),
        ("m + ?", "2.5", "decimal(65,30)", "12345678901234570.380000000000000000000000000000"),
        ("m + ?", "2.5e0", "double", "1.234567890123457e16"),
        ("m + ?", "'3'", "decimal(65,30)", "12345678901234570.880000000000000000000000000000"),
        ("m + ?", "'2.5'", "decimal(65,30)", "12345678901234570.380000000000000000000000000000"),
        ("m + ?", "NULL", "decimal(65,30)", "NULL"),
        ("m + ?", "CAST(9007199254740993 AS SIGNED)", "decimal(65,30)", "21352878155975560.880000000000000000000000000000"),
        ("m + ?", "'9007199254740993'", "decimal(65,30)", "21352878155975560.880000000000000000000000000000"),
        ("d + ?", "3", "double", "5.5"),
        ("d + ?", "2.5", "double", "5"),
        ("d + ?", "2.5e0", "double", "5"),
        ("d + ?", "'3'", "double", "5.5"),
        ("d + ?", "'2.5'", "double", "5"),
        ("d + ?", "NULL", "double", "NULL"),
        ("d + ?", "CAST(9007199254740993 AS SIGNED)", "double", "9.007199254740994e15"),
        ("d + ?", "'9007199254740993'", "double", "9.007199254740994e15"),
        ("? * 3", "3", "bigint", "9"),
        ("? * 3", "2.5", "decimal(65,30)", "7.500000000000000000000000000000"),
        ("? * 3", "2.5e0", "double", "7.5"),
        ("? * 3", "'3'", "bigint", "9"),
        ("? * 3", "'2.5'", "decimal(65,30)", "7.500000000000000000000000000000"),
        ("? * 3", "NULL", "bigint", "NULL"),
        ("? * 3", "CAST(9007199254740993 AS SIGNED)", "bigint", "27021597764222979"),
        ("? * 3", "'9007199254740993'", "bigint", "27021597764222979"),
        ("ROUND(?)", "3", "decimal(36,0)", "3"),
        ("ROUND(?)", "2.5", "decimal(36,0)", "3"),
        ("ROUND(?)", "2.5e0", "double", "2"),
        ("ROUND(?)", "'3'", "decimal(36,0)", "3"),
        ("ROUND(?)", "'2.5'", "decimal(36,0)", "3"),
        ("ROUND(?)", "NULL", "decimal(36,0)", "NULL"),
        ("ROUND(?)", "CAST(9007199254740993 AS SIGNED)", "decimal(36,0)", "9007199254740993"),
        ("ROUND(?)", "'9007199254740993'", "decimal(36,0)", "9007199254740993"),
        ("? + ?", "3", "double", "6"),
        ("? + ?", "2.5", "double", "5"),
        ("? + ?", "2.5e0", "double", "5"),
        ("? + ?", "'3'", "double", "6"),
        ("? + ?", "'2.5'", "double", "5"),
        ("? + ?", "NULL", "double", "NULL"),
        ("? + ?", "CAST(9007199254740993 AS SIGNED)", "double", "1.8014398509481984e16"),
        ("? + ?", "'9007199254740993'", "double", "1.8014398509481984e16"),
        ("COALESCE(m, ?)", "3", "decimal(65,30)", "12345678901234567.880000000000000000000000000000"),
        ("COALESCE(m, ?)", "2.5", "decimal(65,30)", "12345678901234567.880000000000000000000000000000"),
        ("COALESCE(m, ?)", "2.5e0", "double", "1.2345678901234568e16"),
        ("COALESCE(m, ?)", "'3'", "decimal(65,30)", "12345678901234567.880000000000000000000000000000"),
        ("COALESCE(m, ?)", "'2.5'", "decimal(65,30)", "12345678901234567.880000000000000000000000000000"),
        ("COALESCE(m, ?)", "'abc'", "decimal(65,30)", "12345678901234567.880000000000000000000000000000"),
        ("COALESCE(m, ?)", "NULL", "decimal(65,30)", "12345678901234567.880000000000000000000000000000"),
        ("COALESCE(m, ?)", "CAST(9007199254740993 AS SIGNED)", "decimal(65,30)", "12345678901234567.880000000000000000000000000000"),
        ("COALESCE(m, ?)", "'9007199254740993'", "decimal(65,30)", "12345678901234567.880000000000000000000000000000"),
        ("IF(1, ?, m)", "3", "decimal(65,30)", "3.000000000000000000000000000000"),
        ("IF(1, ?, m)", "2.5", "decimal(65,30)", "2.500000000000000000000000000000"),
        ("IF(1, ?, m)", "2.5e0", "double", "2.5"),
        ("IF(1, ?, m)", "'3'", "decimal(65,30)", "3.000000000000000000000000000000"),
        ("IF(1, ?, m)", "'2.5'", "decimal(65,30)", "2.500000000000000000000000000000"),
        ("IF(1, ?, m)", "NULL", "decimal(65,30)", "NULL"),
        ("IF(1, ?, m)", "CAST(9007199254740993 AS SIGNED)", "decimal(65,30)", "9007199254740993.000000000000000000000000000000"),
        ("IF(1, ?, m)", "'9007199254740993'", "decimal(65,30)", "9007199254740993.000000000000000000000000000000"),
    ] {
        c.run(&format!("DROP TABLE IF EXISTS tt; SET @v = {v}; PREPARE s FROM 'CREATE TABLE tt AS SELECT {x} r FROM a'")).await;
        let said = c.run(&format!("EXECUTE s USING {}", vec!["@v"; x.matches('?').count()].join(", "))).await;
        let is = c.run("SELECT (SELECT COLUMN_TYPE FROM information_schema.COLUMNS WHERE TABLE_SCHEMA = 'test' AND TABLE_NAME = 'tt'), (SELECT CAST(r AS CHAR) FROM tt)").await;
        if is != format!("{ty}|{value}") {
            wrong += &format!("{x} with {v}: {is}, not {ty}|{value} ({said})\n");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
    // Who prepares is told it, also of a new table's: mysql2 for Node sends a whole number as a double where it isn't asked for one,
    // and a BIGINT beside that would be one too.
    let p = c.0.prepare(b"CREATE TABLE made SELECT id, IFNULL(b, ?) v, COALESCE(s, ?) x FROM a WHERE m > ?").await.unwrap();
    let told: Vec<_> = p.params.iter().map(|p| p.ty.kind).collect();
    assert_eq!(told, [mysql_types::Kind::BigInt, mysql_types::Kind::VarChar, mysql_types::Kind::Decimal]);
    // What is stored, and what isn't a number.
    for (q, v, left) in [
        ("b = b + ?", "'1'", "9007199254740994|9007199254740993|12345678901234567.8800"), ("b = b + ?", "'2.5'", "9007199254740996|9007199254740993|12345678901234567.8800"), ("bu = bu + ?", "'-1'", "9007199254740993|9007199254740992|12345678901234567.8800"),
        ("m = m + ?", "'0.1'", "9007199254740993|9007199254740993|12345678901234567.9800"), ("m = m * ?", "'2.7'", "9007199254740993|9007199254740993|33333333033333333.2760"), ("m = CASE WHEN id = 2 THEN m + ? ELSE m END", "'0.1'", "9007199254740993|9007199254740993|12345678901234567.8800"),
        ("m = ? + ?", "'0.1'", "9007199254740993|9007199254740993|0.2000"), ("m = -?", "'12345678901234567.88'", "9007199254740993|9007199254740993|-12345678901234567.8800"),
        ("b = b + ?", "'7x'", "1292 Truncated incorrect INTEGER value: '7x'"), ("m = m + ?", "'abc'", "1292 Truncated incorrect DECIMAL value: 'abc'"), ("b = ?", "'abc'", "1366 Incorrect integer value: 'abc' for column 'b' at row 1"),
    ] {
        c.run(&format!("SET @v = {v}; PREPARE s FROM 'UPDATE a SET {q}'; BEGIN")).await;
        let said = c.run(&format!("EXECUTE s USING {}", vec!["@v"; q.matches('?').count()].join(", "))).await;
        let is = if said.starts_with("ok") { c.run("SELECT b, bu, m FROM a").await } else { said };
        c.run("ROLLBACK").await;
        assert_eq!(is, left, "{q} with {v}");
    }
    // Beside functions and variables it is of their type; and a trigger sees what is stored.
    c.run("CREATE FUNCTION fb(x BIGINT) RETURNS BIGINT NO SQL RETURN x + 1").await;
    c.run("CREATE FUNCTION fd(x DECIMAL(24,4)) RETURNS DECIMAL(24,4) NO SQL RETURN x").await;
    c.run("CREATE FUNCTION fv(x INT) RETURNS INT NO SQL BEGIN SET @w = IFNULL(@w, 0) + x; RETURN @w; END").await;
    c.run("SET @i = 9007199254740993, @d = 12345678901234567.88, @s = '7', @w = 0").await;
    for (x, v, is) in [
        ("fb(?)", "'9007199254740993'", "9007199254740994"), ("fb(?)", "'2.5'", "4"), ("fd(?)", "'12345678901234567.88'", "12345678901234567.8800"), ("fb(b) + ?", "'9007199254740993'", "18014398509481987"), ("fd(m) * ? = 30864197253086419.7", "'2.5'", "1"),
        ("? + fb(1)", "'9007199254740993'", "9007199254740995"), ("fb(? + 1)", "'9007199254740993'", "9007199254740995"), ("@i + ?", "'9007199254740993'", "18014398509481986"), ("@d + ? = 12345678901234570.38", "'2.5'", "1"), ("@s + ?", "'2.5'", "9.5"),
        ("IF(?, fv(1), fv(2))", "'2.5'", "1"), ("IF(?, fv(1), fv(2))", "NULL", "3"), ("@i := @i + ?", "'9007199254740993'", "18014398509481986"), ("@i + ?", "'1'", "18014398509481987"),
    ] {
        c.run(&format!("SET @v = {v}; PREPARE s FROM 'SELECT {x} FROM a'")).await;
        assert_eq!(c.run("EXECUTE s USING @v").await, is, "{x} with {v}");
    }
    c.run("CREATE TRIGGER au BEFORE UPDATE ON a FOR EACH ROW BEGIN SET @seen = CONCAT_WS('/', NEW.b, NEW.m, NEW.s); SET @p = @p + 1; END").await;
    for (q, v, seen) in [
        ("b = ?", "'2.5'", "3/12345678901234567.8800/3"), ("b = b + ?", "'9007199254740993'", "18014398509481986/12345678901234567.8800/3"), ("b = fb(?)", "'9007199254740993'", "9007199254740994/12345678901234567.8800/3"),
        ("m = m + ? WHERE @q >= 1", "'2.5'", "9007199254740993/12345678901234570.3800/3"), ("m = m + ? * @p", "'2.5'", "9007199254740993/12345678901234570.3800/3"), ("s = ?", "'9007199254740993'", "9007199254740993/12345678901234567.8800/9007199254740993"),
    ] {
        c.run(&format!("SET @v = {v}, @p = 1, @q = 1; PREPARE s FROM 'UPDATE a SET {q}'; BEGIN")).await;
        let said = c.run("EXECUTE s USING @v").await;
        c.run("ROLLBACK").await;
        assert_eq!(c.run("SELECT @seen").await, seen, "{q} with {v}: {said}");
    }
    c.run("DROP TRIGGER au").await;
    // One that is wrong is an error at once, but where nobody looks at it.
    c.run("ALTER TABLE a ADD da DATE, ADD dt DATETIME; UPDATE a SET da = '2024-01-31', dt = '2024-01-31 10:00:00'").await;
    let bad = "1292 Truncated incorrect INTEGER value: 'x'";
    for (q, v, said) in [
        ("b = 1 WHERE id = 1 OR b = ?", "'x'", bad), ("b = 1 WHERE id = 7 AND b = ?", "'x'", bad), ("b = 1 WHERE b IN (1, ?)", "'x'", bad), ("b = 1 WHERE NULLIF(b, ?) IS NOT NULL", "'x'", bad), ("b = GREATEST(b, ?)", "'x'", bad),
        ("b = 1 WHERE COALESCE(b, ?) > 1", "'x'", "ok 1"), ("b = IF(id = 1, 9, b + ?)", "'x'", "ok 1"), ("b = CASE id WHEN 1 THEN 9 WHEN ? THEN 8 END", "'x'", "ok 1"),
        ("b = 1 WHERE da < ?", "'20240230'", "ok 1"), ("b = 1 WHERE da < ?", "'2024-02-30'", "ok 1"), ("b = 1 WHERE da < ?", "'x'", "1292 Incorrect datetime value: 'x'"), ("b = 1 WHERE da IN (?, '2000-01-01')", "'20240230'", "1292 Incorrect datetime value: '20240230'"),
        ("b = 1 WHERE dt BETWEEN ? AND '2030-01-01'", "'2024-02-30'", "1292 Incorrect datetime value: '2024-02-30'"), ("b = 1 WHERE dt BETWEEN ? AND '2030-01-01'", "'2024-01-31'", "ok 1"),
    ] {
        c.run(&format!("SET @v = {v}; PREPARE s FROM 'UPDATE a SET {}'; BEGIN", q.replace('\'', "''"))).await;
        let is = c.run("EXECUTE s USING @v").await;
        c.run("ROLLBACK").await;
        assert_eq!(is, said, "{q} with {v}");
    }
    for (q, v, rows) in [("dt > ?", "'x'", ""), ("dt <= ?", "'2024-02-30'", "1"), ("da = ?", "'2024-02-30'", ""), ("dt > ?", "'0000-00-00'", "1"), ("dt IN ('2020-01-01 10:00:00', ?)", "20240131100000", "1"), ("da NOT IN ('2020-01-01', ?)", "20240131", ""), ("da IN (?, '2020-01-01')", "20240131", "1"), ("COALESCE(da, ?) IS NOT NULL", "'x'", "1"), ("CONV(?, 16, 10) = 255", "'ff'", "1")] {
        c.run(&format!("SET @v = {v}; PREPARE s FROM 'SELECT id FROM a WHERE {}'", q.replace('\'', "''"))).await;
        assert_eq!(c.run("EXECUTE s USING @v").await, rows, "{q} with {v}");
    }
}

/// Connector/J asks for the words, as Hibernate starts. (The numbers are 8.4.13's.)
#[tokio::test]
async fn the_servers_words() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    assert_eq!(c.run("SELECT COUNT(*), SUM(RESERVED), MIN(WORD), MAX(WORD) FROM information_schema.KEYWORDS").await, "734|262|ACCESSIBLE|ZONE");
    assert_eq!(c.run("SELECT WORD, RESERVED FROM information_schema.KEYWORDS WHERE WORD IN ('SELECT', 'NAME', 'RANK') ORDER BY WORD").await, "NAME|0\nRANK|1\nSELECT|1");
}

/// EXISTS asks for a row, and evaluates nothing of the select list. (As 8.4.13.)
#[tokio::test]
async fn exists_evaluates_no_select_list() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (a INT, b INT); INSERT INTO t VALUES (1, 1), (2147483647, 2), (2147483647, 2); CREATE TABLE u (a INT); INSERT INTO u VALUES (1)").await;
    for q in ["SELECT CAST(a AS DECIMAL(12,3)) FROM t", "SELECT DISTINCT CAST(a AS DECIMAL(12,3)) FROM t ORDER BY 1 LIMIT 1", "SELECT CAST(a AS DECIMAL(12,3)) FROM t GROUP BY a", "SELECT (SELECT a FROM t) FROM t"] {
        assert_eq!(c.run(&format!("DELETE FROM u WHERE EXISTS ({q})")).await, "ok 1", "{q}");
        c.run("INSERT INTO u VALUES (1)").await;
    }
    assert_eq!(c.run("SELECT EXISTS (SELECT a FROM t LIMIT 0), EXISTS (SELECT a FROM t WHERE a = 5), EXISTS (SELECT a FROM t LIMIT 1 OFFSET 3), EXISTS (SELECT nosuch FROM t)").await, "1054 Unknown column 'nosuch' in 'field list'");
    assert_eq!(c.run("SELECT EXISTS (SELECT a FROM t LIMIT 0), EXISTS (SELECT a FROM t WHERE a = 5), EXISTS (SELECT a FROM t LIMIT 1 OFFSET 3)").await, "0|0|0");
    assert_eq!(c.run("UPDATE t SET b = CAST(a AS DECIMAL(12,3)) > 5").await, "1264 Out of range value for column '(null)' at row 1");
}

/// What a locking read with a LIMIT keeps from others: never more than what its narrowest condition finds, however the
/// rows are ordered, and nothing of a queue that has no job left. How many 8.4.13 locks is the last number; fewer is as good.
#[tokio::test(flavor = "multi_thread")]
async fn an_empty_queue_locks_nobodys_rows() {
    let s = Server::start().await;
    let (mut c, mut other) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
    c.run("CREATE TABLE j (id INT PRIMARY KEY, state VARCHAR(9), prio INT, run INT, note INT, KEY (state, prio), KEY (prio), KEY (run)); INSERT INTO j SELECT n, IF(n % 4 = 0, 'done', 'new'), n % 5, n * 3 % 31, n FROM (WITH RECURSIVE s AS (SELECT 1 n UNION ALL SELECT n + 1 FROM s WHERE n < 40) SELECT n FROM s) d; ANALYZE TABLE j").await;
    // Jobs that were done leave deleted entries behind.
    c.run("CREATE TABLE q (id INT PRIMARY KEY, state VARCHAR(9), KEY (state)); INSERT INTO q SELECT n, 'new' FROM (WITH RECURSIVE s AS (SELECT 1 n UNION ALL SELECT n + 1 FROM s WHERE n < 300) SELECT n FROM s) d; ANALYZE TABLE q; UPDATE q SET state = 'done'").await;
    let mut wrong = String::new();
    for level in ["REPEATABLE READ", "READ COMMITTED"] {
        c.run(&format!("SET SESSION TRANSACTION ISOLATION LEVEL {level}")).await;
        for (table, all, q, most) in [
            ("j", 40, "WHERE state = 'none' ORDER BY id LIMIT 1", 0), ("j", 40, "WHERE state = 'none' ORDER BY run, id LIMIT 2", 0), ("j", 40, "WHERE prio BETWEEN 3 AND 1 ORDER BY id LIMIT 1", 0), ("j", 40, "WHERE prio BETWEEN 3 AND 1 ORDER BY run, id LIMIT 2", 0),
            ("j", 40, "WHERE id <= 3 ORDER BY prio, id LIMIT 2", 3), ("j", 40, "WHERE id <= 3 ORDER BY prio DESC, id DESC LIMIT 2", 3), ("j", 40, "WHERE id <= 3 ORDER BY run, id LIMIT 1", 3), ("j", 40, "WHERE state = 'new' ORDER BY id LIMIT 1", 1), ("q", 300, "WHERE state = 'new' ORDER BY id LIMIT 1", 0),
            ("q", 300, "WHERE state = 'done' ORDER BY id LIMIT 1", 1),
        ] {
            c.run(&format!("BEGIN; SELECT id FROM {table} {q} FOR UPDATE")).await;
            let free = other.run(&format!("SELECT id FROM {table} FOR UPDATE SKIP LOCKED")).await.lines().count();
            c.run("ROLLBACK").await;
            if all - free > most {
                wrong += &format!("{level}: {q}: {} locked, not {most}\n", all - free);
            }
        }
        for (all, left, q, most) in [(300, 0, "UPDATE q SET state = 'mine' WHERE state = 'new' ORDER BY id LIMIT 1", 0), (300, 0, "DELETE FROM q WHERE state = 'new' ORDER BY id LIMIT 1", 0), (300, 0, "SELECT id FROM q WHERE state = 'new' ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED", 0), (300, 1, "UPDATE q SET state = 'mine' WHERE state = 'new' ORDER BY id LIMIT 1", 1), (300, 3, "DELETE FROM q WHERE state = 'new' ORDER BY id LIMIT 1", 3), (300, 60, "SELECT id FROM q WHERE state = 'new' ORDER BY id LIMIT 1 FOR UPDATE", 60)] {
            c.run(&format!("UPDATE q SET state = 'new' WHERE id > {}", 300 - left)).await;
            c.run(&format!("BEGIN; {q}")).await;
            let free = other.run("SELECT id FROM q FOR UPDATE SKIP LOCKED").await.lines().count();
            c.run("ROLLBACK; UPDATE q SET state = 'done'").await;
            if all - free > most {
                wrong += &format!("{level}: {left} left: {q}: {} locked, not {most}\n", all - free);
            }
        }
        // A backlog behind many that are done, each of which waited once.
        c.run("CREATE TABLE back (id INT PRIMARY KEY, state VARCHAR(9), KEY (state)); SET cte_max_recursion_depth = 9000; INSERT INTO back SELECT n, 'new' FROM (WITH RECURSIVE s AS (SELECT 1 n UNION ALL SELECT n + 1 FROM s WHERE n < 8000) SELECT n FROM s) d; ANALYZE TABLE back; UPDATE back SET state = 'done' WHERE id <= 6500").await;
        c.run("BEGIN; UPDATE back SET state = 'mine' WHERE state = 'new' ORDER BY id LIMIT 1").await;
        let free = other.run("SELECT id FROM back USE INDEX () WHERE id > 0 FOR UPDATE SKIP LOCKED").await.lines().count();
        c.run("ROLLBACK; DROP TABLE back").await;
        if 8000 - free > 1500 {
            wrong += &format!("{level}: 1500 wait behind 6500: {} locked\n", 8000 - free);
        }
        // A new job is kept out by the gap it would go into, and at READ COMMITTED not even by that.
        c.run("BEGIN; SELECT id FROM q WHERE state = 'new' ORDER BY id LIMIT 1 FOR UPDATE").await;
        for (state, kept) in [("new", true), ("later", true), ("aaa", false)] {
            let said = other.run(&format!("SET innodb_lock_wait_timeout = 1; INSERT INTO q VALUES (1000, '{state}'); DELETE FROM q WHERE id = 1000")).await;
            if said.contains("\n1205 ") != (kept && level == "REPEATABLE READ") {
                wrong += &format!("{level}: a job that is '{state}': {said}\n");
            }
        }
        c.run("ROLLBACK").await;
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// A text beside a number asks the index for the number it begins with, so that only the row found is locked, as in 8.4.13.
#[tokio::test(flavor = "multi_thread")]
async fn a_text_that_is_not_quite_a_number_locks_one_row() {
    let s = Server::start().await;
    let (mut c, mut other) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
    c.run("CREATE TABLE t (id INT PRIMARY KEY, i INT, b BIGINT, KEY (i), KEY (b)); INSERT INTO t VALUES (1, 1, 1), (2, 2, 2), (3, 3, 3), (4, -1, -1), (5, 0, 0), (6, 6, 9007199254740992), (7, 7, 9007199254740993), (8, NULL, NULL); ANALYZE TABLE t").await;
    let mut wrong = String::new();
    for column in ["id", "i", "b"] {
        for (text, op) in ["", "2 ", " 2", "2abc", "é", "2.5x", "-1 "].into_iter().flat_map(|t| [(t, "="), (t, "<=>")]) {
            let at = format!("{column} {op} '{text}'");
            let there = c.run(&format!("SELECT id FROM t IGNORE INDEX (i, b) WHERE {at}")).await.lines().filter(|l| l.parse::<i64>().is_ok()).count();
            let found = c.run(&format!("BEGIN; SELECT id FROM t WHERE {at} ORDER BY id FOR UPDATE")).await.lines().filter(|l| l.parse::<i64>().is_ok()).count();
            let free = other.run("SELECT id FROM t FORCE INDEX (PRIMARY) FOR UPDATE SKIP LOCKED").await.lines().count();
            c.run("ROLLBACK").await;
            if found != there || 8 - free != found {
                wrong += &format!("{at}: {found} found, not {there}, and {} locked\n", 8 - free);
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// Past 2^53 two integers are the same double. One that is written or sent (as Node sends each number) beside a column is
/// compared exactly all the same (in a list too, where 8.4.13 finds 5 as well when it's written); and a parameter that is no date or time is the same as nothing, not even as NULL.
#[tokio::test(flavor = "multi_thread")]
async fn a_double_beside_a_large_number_is_exact_and_what_is_no_date_is_nothing() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, b BIGINT, KEY (b), u BIGINT UNSIGNED, d DECIMAL(20,3), KEY (d), n BIGINT, dt DATETIME, KEY (dt), da DATE, ti TIME, KEY (ti)); INSERT INTO t VALUES (1, 1, 1, 1, 1, '2024-01-01', '2024-01-01', '00:00:01'), (5, 9007199254740993, 9007199254740993, 9007199254740993, 9007199254740993, '2024-01-05', '2024-01-05', '00:00:00'), (6, 9007199254740992, 9007199254740992, 9007199254740992, 9007199254740992, NULL, NULL, NULL), (7, 3, 3, 2.5, 3, '2024-01-07', '2024-01-07', '23:00:00'), (8, NULL, NULL, 0.1, NULL, NULL, NULL, '00:00:02')").await;
    c.run("SET @r = 9007199254740992e0, @x = 'x', @half = 2.5e0").await;
    let mut wrong = String::new();
    for (at, with, theirs) in [
        ("b = 9007199254740992e0", "", "6"), ("n = 9007199254740992e0", "", "6"), ("u = 9007199254740992e0", "", "6"), ("d = 9007199254740992e0", "", "6"), ("b > 9007199254740992e0", "", "5"), ("n > 9007199254740992e0", "", "5"), ("n < 9007199254740993e0", "", "1 7"), ("d > 9007199254740992e0", "", "5"),
        ("n IN (9007199254740992e0, 1)", "", "1 6"), ("d IN (9007199254740992e0, 1)", "", "1 6"), ("n BETWEEN 9007199254740992e0 AND 9007199254740992e0", "", "6"), ("d BETWEEN 9007199254740992e0 AND 9007199254740992e0", "", "6"), ("n + 0 = 9007199254740992e0", "", "5 6"), ("n <=> 9007199254740992e0", "", "6"), ("d = 0.1e0", "", "8"),
        ("n = @r", "", "6"), ("b = ?", "@r", "6"), ("b > ?", "@r", "5"), ("d = ?", "@r", "6"), ("b IN (?, 1)", "@r", "1 6"), ("d = ?", "@half", "7"), ("b > ?", "@half", "5 6 7"), ("b = ?", "@half", ""),
        ("dt <=> ?", "@x", ""), ("NOT dt <=> ?", "@x", "1 5 6 7 8"), ("NOT dt = ?", "@x", ""), ("dt <> ?", "@x", ""), ("dt IN (?, '2024-01-01')", "@x", "1"), ("da <=> ?", "@x", ""), ("ti <=> ?", "@x", ""), ("NOT ti <=> ?", "@x", "1 5 6 7 8"), ("ti = ?", "@x", ""), ("ti > ?", "@x", ""), ("dt <=> ?", "@nothing", "6 8"),
        ("dt = NULL", "", ""), ("dt <=> NULL", "", "6 8"), ("b <=> NULL", "", "8"),
    ] {
        let sql = format!("SELECT id FROM t WHERE {at} ORDER BY id");
        let said = match with {
            "" => c.run(&sql).await,
            with => c.run(&format!("PREPARE p FROM \"{sql}\"; EXECUTE p USING {with}")).await,
        };
        let ours = said.lines().filter(|l| l.parse::<i64>().is_ok()).collect::<Vec<_>>().join(" ");
        if ours != theirs {
            wrong += &format!("{at} {with}: {said}, not {theirs}\n");
        }
    }
    for (sql, theirs) in [
        ("DELETE FROM t WHERE ti = 'abc'", "1292 Incorrect time value: 'abc' for column 'ti' at row 1"), ("PREPARE p FROM 'DELETE FROM t WHERE ti = ?'; EXECUTE p USING @x", "1292 Truncated incorrect time value: 'x'"), ("PREPARE p FROM 'DELETE FROM t WHERE ti > ?'; EXECUTE p USING @x", "1292 Truncated incorrect time value: 'x'"),
        ("PREPARE p FROM 'DELETE FROM t WHERE ti IN (?, 1)'; EXECUTE p USING @x", "1292 Truncated incorrect time value: 'x'"), ("PREPARE p FROM 'DELETE FROM t WHERE b = ?'; EXECUTE p USING @r", "ok 1"),
    ] {
        let said = c.run(&format!("BEGIN; {sql}")).await;
        c.run("ROLLBACK").await;
        if !said.ends_with(theirs) {
            wrong += &format!("{sql}: {said}, not {theirs}\n");
        }
    }
    // A day that its month hasn't got lies after the last one, beside a TIMESTAMP and as the one value of a list too.
    c.run("CREATE TABLE k (id INT PRIMARY KEY, d DATE, s TIMESTAMP NULL, KEY (s)); INSERT INTO k VALUES (1, '2024-02-29', '2024-02-29'), (2, '2024-01-01', '2024-01-01'), (3, '2024-03-01', '2024-03-01'), (4, NULL, NULL); SET @f = '2024-02-30', @n = 20240230, @e = '', @nought = 0, @bare = '0'").await;
    for (at, with, theirs) in [("s < ?", "@f", "1 2"), ("s < ?", "@n", "1 2"), ("s > ?", "@f", "3"), ("s <> ?", "@f", "1 2 3"), ("d NOT IN (?)", "@f", "1 2 3"), ("d IN (?)", "@f", ""), ("d <=> ?", "@e", ""), ("d < ?", "@f", "1 2"), ("d > ?", "@nought", "1 2 3"), ("s > ?", "@nought", "1 2 3"), ("d >= ? AND d <= '2024-01-15'", "@nought", "2"), ("d BETWEEN ? AND '2024-01-15'", "@nought", "2"), ("d > ?", "@bare", "")] {
        let said = c.run(&format!("PREPARE p FROM \"SELECT id FROM k WHERE {at} ORDER BY id\"; EXECUTE p USING {with}")).await;
        let ours = said.lines().filter(|l| l.parse::<i64>().is_ok()).collect::<Vec<_>>().join(" ");
        if ours != theirs {
            wrong += &format!("{at} {with}: {said}, not {theirs}\n");
        }
    }
    // Beside a time a number that is none is NULL, a text is what it begins with, and a change takes neither.
    c.run("CREATE TABLE h (id INT PRIMARY KEY, ti TIME, KEY (ti)); INSERT INTO h VALUES (1, '00:00:01'), (2, '00:00:02'), (3, '23:00:00'), (4, NULL), (5, '00:00:00'), (6, '00:20:24'); SET @day = '2024-01-02', @iday = 20240102, @big = 9007199254740993, @i90 = 90, @i2 = 2, @d2 = 2.5, @m = -1").await;
    for (at, with, theirs, deletes) in [
        ("ti = ?", "@day", "6", ""), ("ti <> ?", "@day", "1 2 3 5", ""), ("ti <> ?", "@iday", "", ""), ("ti <> ?", "@big", "", ""), ("ti > ?", "@i90", "", ""), ("ti NOT IN (?, 1)", "@iday", "", ""), ("ti IN (?, 1)", "@big", "1", ""), ("ti BETWEEN ? AND 230000", "@day", "3 6", ""), ("NOT ti <=> ?", "@iday", "1 2 3 4 5 6", ""),
        ("ti <> ?", "@i2", "1 3 5 6", "ok 4"), ("ti <> ?", "@d2", "1 2 3 5 6", "ok 5"), ("ti > ?", "@m", "1 2 3 5 6", "ok 5"), ("ti NOT IN (?, 1)", "@i2", "3 5 6", "ok 3"),
    ] {
        let said = c.run(&format!("PREPARE p FROM 'SELECT id FROM h WHERE {at} ORDER BY id'; EXECUTE p USING {with}")).await;
        let ours = said.lines().filter(|l| l.parse::<i64>().is_ok()).collect::<Vec<_>>().join(" ");
        let gone = c.run(&format!("BEGIN; PREPARE p FROM 'DELETE FROM h WHERE {at}'; EXECUTE p USING {with}")).await;
        c.run("ROLLBACK").await;
        let right = if deletes.is_empty() { gone.lines().last().is_some_and(|l| l.starts_with("1292 ")) } else { gone.ends_with(deletes) };
        if ours != theirs || !right {
            wrong += &format!("{at} {with}: {said}, not {theirs}; {gone}\n");
        }
    }
    // What is wrong with a value is said each time it is sent.
    c.run("PREPARE p FROM 'SELECT id FROM k WHERE id = ?'").await;
    for _ in 0..2 {
        let said = c.run("EXECUTE p USING @x; SHOW WARNINGS").await;
        if !said.contains("1292|Truncated incorrect INTEGER value: 'x'") {
            wrong += &format!("a warning: {said}\n");
        }
    }
    // A change ends when a row gets to a date, a time or bits that are none, and not before; at once for what is no number.
    c.run("CREATE TABLE q (id INT PRIMARY KEY, n INT, d DATE, ti TIME, b BIT(8), k INT); INSERT INTO q VALUES (1, 1, '2024-01-01', '00:00:01', 1, 0), (2, 5, '2024-02-29', '10:00:00', 5, 0); CREATE TABLE qe LIKE q; CREATE TABLE qk LIKE q; ALTER TABLE qk ADD KEY (d), ADD KEY (ti); INSERT INTO qk SELECT * FROM q").await;
    for column in ["d", "ti", "b", "n"] {
        for (at, rows, empty) in [
            ("{c} = ?", false, true), ("{c} <> ?", false, true), ("id = 9 AND {c} <> ?", true, true), ("{c} <> ? AND id = 9", true, true), ("id = 1 OR {c} <> ?", false, true), ("id > 0 OR {c} <> ?", true, true), ("IF(id > 0, 1, {c} <> ?)", true, true), ("{c} NOT BETWEEN '2024-01-01' AND ?", false, true),
        ] {
            if column != "d" && at.contains("BETWEEN") {
                continue;
            }
            for (table, passes) in [("q", rows), ("qk", rows), ("qe", empty)] {
                let sql = format!("UPDATE {table} SET k = k WHERE {}", at.replace("{c}", column));
                let said = c.run(&format!("PREPARE p FROM \"{sql}\"; EXECUTE p USING @x")).await;
                if said.lines().last().is_some_and(|l| l.starts_with("1292 ")) != (column == "n" || !passes) {
                    wrong += &format!("{sql}: {said}\n");
                }
            }
        }
    }
    if !c.run("PREPARE p FROM \"UPDATE q SET k = k WHERE d IN ('2024-01-01', ?)\"; EXECUTE p USING @x").await.lines().last().is_some_and(|l| l.starts_with("1292 ")) {
        wrong += "a list that has the row's date and one that is none\n";
    }
    // One too small for a decimal isn't 0.
    if c.run("SET @tiny = 1e-320; PREPARE p FROM 'SELECT 1 FROM k WHERE id - 1 = ? OR id = ?'; EXECUTE p USING @tiny, @tiny").await.contains('1') {
        wrong += "1e-320 is 0\n";
    }
    // A sum that is stored in a text has the digits of what was sent, where a SELECT has thirty.
    c.run("CREATE TABLE s (v VARCHAR(20), d DECIMAL(20,3)); INSERT INTO s VALUES (NULL, 1.5); SET @a = '2.5', @b = '2', @c = '1e1', @z = '2.0', @i = 2, @n = 2.5, @two = '2abc'").await;
    for (sum, with, theirs) in [("? + 1", "@a", "3.5"), ("? + 1", "@b", "3"), ("? + 1", "@c", "11"), ("? + 1", "@z", "3.0"), ("? + 1", "@i", "3"), ("? + 1", "@n", "3.5"), ("? * 2", "@a", "5.0"), ("d + ?", "@a", "4.000"), ("d + ?", "@i", "3.500")] {
        let said = c.run(&format!("PREPARE p FROM 'UPDATE s SET v = {sum}'; EXECUTE p USING {with}; SELECT v FROM s")).await;
        if said.lines().last() != Some(theirs) {
            wrong += &format!("v = {sum} {with}: {said}, not {theirs}\n");
        }
    }
    // Of a text that begins with a time a query takes that.
    let time = c.run("PREPARE p FROM 'SELECT id FROM t WHERE ti = ?'; EXECUTE p USING @two").await;
    if !time.lines().any(|l| l == "8") {
        wrong += &format!("ti = '2abc': {time}\n");
    }
    // Past 17 digits a double's shortest text is another number: one that is written, or in a variable, is its own value, and
    // one that is sent is that text's, as there. What no column can hold equals nothing.
    c.run("CREATE TABLE g (id INT PRIMARY KEY, b BIGINT, KEY (b), u BIGINT UNSIGNED, KEY (u), f DECIMAL(30,0)); INSERT INTO g VALUES (1, 1234567890123456768, 9223372036854775808, 1234567890123456768), (2, 1234567890123456800, 18446744073709551615, 1234567890123456800), (3, 1234567890123456769, 9223372036854775809, 1234567890123456769), (4, 9223372036854775807, 1, 9223372036854775807), (5, -9223372036854775808, 0, 5); SET @id = 1234567890123456768e0, @p63 = 9223372036854775808e0, @p64 = 18446744073709551616e0").await;
    for (at, with, theirs) in [
        ("b = 1234567890123456768e0", "", "1"), ("b > 1234567890123456768e0", "", "2 3 4"), ("b <= 1234567890123456768e0", "", "1 5"), ("b = @id", "", "1"), ("b = ?", "@id", "2"), ("b > ?", "@id", "4"), ("b IN (?, 5)", "@id", "1"), ("b BETWEEN ? AND ?", "@id, @id", "1"), ("b + 0 = ?", "@id", "1 2 3"), ("(b, id) IN ((?, 1), (?, 2))", "@id, @id", "1"), ("b = 9223372036854775808e0", "", ""), ("b <= 9223372036854775808e0", "", "1 2 3 4 5"), ("b = -9223372036854775808e0", "", "5"),
        ("u = 9223372036854775808e0", "", "1"), ("u > 9223372036854775808e0", "", "2 3"), ("u = @p63", "", "1"), ("u = 18446744073709551616e0", "", ""), ("u = @p64", "", ""), ("u = ?", "@p64", ""), ("u <= ?", "@p64", "1 2 3 4 5"), ("u > ?", "@p63", "2"), ("f = 1234567890123456768e0", "", "2"), ("f > 1234567890123456768e0", "", "4"),
    ] {
        let sql = format!("SELECT id FROM g WHERE {at} ORDER BY id");
        let said = if with.is_empty() { c.run(&sql).await } else { c.run(&format!("PREPARE p FROM \"{sql}\"; EXECUTE p USING {with}")).await };
        let ours = said.lines().filter(|l| l.parse::<i64>().is_ok()).collect::<Vec<_>>().join(" ");
        if ours != theirs {
            wrong += &format!("{at} {with}: {said}, not {theirs}\n");
        }
    }
    // A date among other things beside a text is the text it is.
    c.run("CREATE TABLE v (id INT PRIMARY KEY, v VARCHAR(30)); INSERT INTO v VALUES (1, '1'), (2, '2024-01-02'), (3, '2024-01-02 00:00:00'), (4, '20240102'), (6, 'x'), (7, NULL), (8, '2024-1-2'); SET @d = TIMESTAMP'2024-01-02 00:00:00', @a = DATE'2024-01-02'").await;
    for (at, with, theirs) in [
        ("v IN (TIMESTAMP'2024-01-02 00:00:00', 1)", "", "1 3"), ("v IN (DATE'2024-01-02', 1)", "", "1 2"), ("v NOT IN (DATE'2024-01-02', 1)", "", "3 4 6 8"), ("v IN (DATE'2024-01-02', DATE'2024-01-03')", "", "2 3 4 8"), ("v IN (DATE'2024-01-02', NULL)", "", "2 3 4 8"), ("v IN (?, 1)", "@d", "1 3"), ("v IN (?, 1)", "@a", "1 2"), ("v IN (?, '1')", "@d", "1 3"),
    ] {
        let sql = format!("SELECT id FROM v WHERE {at} ORDER BY id");
        let said = if with.is_empty() { c.run(&sql).await } else { c.run(&format!("PREPARE p FROM \"{sql}\"; EXECUTE p USING {with}")).await };
        let ours = said.lines().filter(|l| l.parse::<i64>().is_ok()).collect::<Vec<_>>().join(" ");
        if ours != theirs {
            wrong += &format!("{at} {with}: {said}, not {theirs}\n");
        }
    }
    // Nothing equals NULL: no row is locked on the way to that.
    let mut other = s.connect(Some("test")).await;
    c.run("BEGIN; SELECT id FROM t WHERE dt = NULL FOR UPDATE").await;
    let free = other.run("SELECT id FROM t FORCE INDEX (PRIMARY) FOR UPDATE SKIP LOCKED").await;
    assert!(wrong.is_empty() && free.lines().count() == 5, "{wrong}{free}");
}

/// CASE, IF and NULLIF make a text of an ENUM, and its position where a number is asked for; others only the text.
#[tokio::test(flavor = "multi_thread")]
async fn a_chosen_enum_is_its_position_beside_a_number() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE e (id INT PRIMARY KEY, e ENUM('z','b','a'), s SET('q','p')); INSERT INTO e VALUES (1, 'z', 'p'), (2, 'b', 'q,p'), (3, 'a', 'q'), (4, NULL, NULL)").await;
    let mut wrong = String::new();
    for (e, theirs) in [
        ("(CASE WHEN id < 9 THEN e END) + 0", "1,2,3,-"), ("(CASE WHEN id < 3 THEN e ELSE 'b' END) + 0", "1,2,0,0"), ("(CASE id WHEN 4 THEN 'x' ELSE e END) + 0", "1,2,3,0"), ("IF(id < 9, e, NULL) + 0", "1,2,3,-"), ("IF(id < 9, s, NULL) + 0", "2,3,1,-"), ("NULLIF(e, 'x') + 0", "1,2,3,-"), ("NULLIF(e, 'b') + 0", "1,-,3,-"),
        ("COALESCE(e, NULL) + 0", "0,0,0,-"), ("COALESCE(e, 'q') + 0", "0,0,0,0"), ("ABS(IF(id < 9, e, NULL))", "1,2,3,-"), ("CAST(IF(id < 9, e, NULL) AS UNSIGNED)", "0,0,0,-"), ("GREATEST(e, 'a') + 0", "0,0,0,-"), ("(SELECT x.e FROM e x WHERE x.id = e.id) + 0", "0,0,0,-"), ("IF(id < 9, CASE WHEN id < 9 THEN e END, NULL) + 0", "1,2,3,-"),
        ("IF(id < 9, e, NULL)", "z,b,a,-"), ("(CASE WHEN id < 9 THEN e END) = 2", "0,1,0,-"), ("COALESCE(e, 'q') = 2", "0,0,0,0"), ("IF(IF(id < 9, e, NULL), 'yes', 'no')", "yes,yes,yes,no"),
        ("CASE WHEN IF(id < 9, e, NULL) THEN 'yes' ELSE 'no' END", "yes,yes,yes,no"), ("IF(id < 9, e, NULL) AND 1", "1,1,1,-"), ("NOT IF(id < 9, e, NULL)", "0,0,0,-"), ("IF(id < 9, e, NULL) IS TRUE", "1,1,1,0"), ("IF(id < 9, e, NULL) XOR 0", "1,1,1,-"),
    ] {
        let said = c.run(&format!("SELECT GROUP_CONCAT(IFNULL({e}, '-') ORDER BY id) FROM e")).await;
        if said.lines().next() != Some(theirs) {
            wrong += &format!("{e}: {said}, not {theirs}\n");
        }
    }
    let sums = c.run("SELECT SUM(IF(id < 9, e, NULL)), SUM(CASE WHEN id < 9 THEN e END), SUM(COALESCE(e, 'q')), SUM(NULLIF(e, 'x')) FROM e").await;
    assert!(wrong.is_empty() && sums.starts_with("6|6|0|6"), "{wrong}{sums}");
}

/// A worker's change doesn't wait for a job of another queue that somebody has locked, though it is the first in the order
/// asked for: 8.4.13 goes by the index of the queue. (Its SELECT ... FOR UPDATE goes in order there, and waits.)
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_doesnt_wait_for_a_job_of_another_queue() {
    let s = Server::start().await;
    let (mut c, mut other) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
    let mut wrong = String::new();
    for of in [2, 20] {
        c.run(&format!("CREATE TABLE j (id INT PRIMARY KEY, q VARCHAR(9), at INT, tries INT DEFAULT 0, KEY (q), KEY (at)); INSERT INTO j (id, q, at) SELECT n, IF(n % {of} = 1, 'mail', 'sms'), n FROM (WITH RECURSIVE s AS (SELECT 0 n UNION ALL SELECT n + 1 FROM s WHERE n < 399) SELECT n FROM s) d; ANALYZE TABLE j")).await;
        c.run("BEGIN; SELECT id FROM j WHERE id = 0 FOR UPDATE").await;
        for level in ["REPEATABLE READ", "READ COMMITTED"] {
            for sql in ["UPDATE j SET tries = 1 WHERE q = 'mail' ORDER BY at LIMIT 1", "DELETE FROM j WHERE q = 'mail' ORDER BY at LIMIT 1"] {
                let said = other.run(&format!("SET innodb_lock_wait_timeout = 1; SET SESSION TRANSACTION ISOLATION LEVEL {level}; BEGIN; {sql}")).await;
                other.run("ROLLBACK").await;
                if !said.ends_with("ok 1") {
                    wrong += &format!("one of {of}, {level}: {sql}: {said}\n");
                }
            }
        }
        c.run("ROLLBACK; DROP TABLE j").await;
    }
    // Nor does a query of a small table; with 2,000 rows it does there, by some indexes.
    for key in ["KEY (q, state, at)", "KEY (q, state)", "KEY (q)", "KEY (q), KEY (at)"] {
        c.run(&format!("CREATE TABLE j (id INT PRIMARY KEY, q VARCHAR(9), state VARCHAR(9), at INT, {key}); INSERT INTO j SELECT n, IF(n % 2 = 1, 'a', 'b'), 'new', n FROM (WITH RECURSIVE s AS (SELECT 1 n UNION ALL SELECT n + 1 FROM s WHERE n < 21) SELECT n FROM s) d; ANALYZE TABLE j")).await;
        c.run("BEGIN; SELECT id FROM j WHERE id = 1 FOR UPDATE").await;
        for level in ["REPEATABLE READ", "READ COMMITTED"] {
            let said = other.run(&format!("SET innodb_lock_wait_timeout = 1; SET SESSION TRANSACTION ISOLATION LEVEL {level}; BEGIN; SELECT id FROM j WHERE state = 'new' AND q = 'b' ORDER BY id LIMIT 1 FOR UPDATE")).await;
            other.run("ROLLBACK").await;
            if said.lines().last() != Some("2") {
                wrong += &format!("{key}, {level}: {said}\n");
            }
        }
        c.run("ROLLBACK; DROP TABLE j").await;
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// A number that a CAST can't hold is an error of whatever changes rows, wherever the CAST stands.
#[tokio::test(flavor = "multi_thread")]
async fn a_cast_out_of_range_ends_a_change() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE a (c0 BIGINT); INSERT INTO a VALUES (2147483647), (5); CREATE TABLE t (c3 DECIMAL(20,3)); INSERT INTO t VALUES (1), (2)").await;
    let mut wrong = String::new();
    for sql in [
        "DELETE FROM t WHERE c3 = CAST(2147483647 AS DECIMAL(12,3))", "DELETE FROM t WHERE c3 = (SELECT MAX(CAST(c0 AS DECIMAL(12,3))) FROM a)", "DELETE FROM t WHERE c3 = ALL (SELECT CAST(c0 AS DECIMAL(12,3)) FROM a)", "DELETE FROM t WHERE c3 IN (SELECT CAST(c0 AS DECIMAL(12,3)) FROM a)",
        "DELETE FROM t WHERE CAST(c3 * 9999999999 AS DECIMAL(12,3)) = 5", "UPDATE t SET c3 = CAST(2147483647 AS DECIMAL(12,3))", "INSERT INTO t SELECT CAST(c0 AS DECIMAL(12,3)) FROM a", "DELETE FROM t WHERE c3 = CAST(300 AS DECIMAL(2,0))", "DELETE FROM t WHERE c3 > ANY (SELECT CAST(c0 AS DECIMAL(12,3)) FROM a)",
    ] {
        let said = c.run(&format!("BEGIN; {sql}")).await;
        c.run("ROLLBACK").await;
        if !said.starts_with("ok 0\n1264 ") {
            wrong += &format!("{sql}: {said}\n");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// `SQL_CALC_FOUND_ROWS` where the client doesn't send the text: what MySQL 8.4.13 answered. (`compat`'s
/// `session/calc_found_rows` has the rest.)
#[tokio::test]
async fn found_rows_are_counted_in_prepared_statements_and_programs() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY); INSERT INTO t VALUES (1), (2), (3), (4), (5), (6)").await;
    let p = c.0.prepare(b"SELECT SQL_CALC_FOUND_ROWS id FROM t WHERE id > ? ORDER BY id LIMIT ?, ?").await.unwrap();
    assert_eq!((p.params.len(), p.columns.len(), p.warnings), (3, 1, 1));
    assert!(c.run("SHOW WARNINGS").await.contains("1287|SQL_CALC_FOUND_ROWS is deprecated"));
    for (after, skip, limit, rows, found) in [(1, 1, 2, "3\n4", 5), (4, 0, 9, "5\n6", 2), (0, 9, 1, "", 6), (0, 0, 0, "", 6), (9, 0, 1, "", 0)] {
        let int = |n: i64| Param { value: Value::Int(n), ty: Type::int(Kind::BigInt, false) };
        let mut out = support::Text::default();
        c.0.execute_prepared(p.id, vec![int(after), int(skip), int(limit)], &mut out).await.unwrap();
        assert_eq!(c.run("SHOW WARNINGS").await, "");
        assert_eq!((out.lines.join("\n").as_str(), c.run("SELECT FOUND_ROWS()").await), (rows, found.to_string()), "{after} {skip} {limit}");
    }
    c.run("CREATE PROCEDURE p(o INT, l INT) BEGIN SELECT SQL_CALC_FOUND_ROWS id FROM t ORDER BY id LIMIT o, l; SELECT FOUND_ROWS(); END").await;
    assert_eq!(c.run("CALL p(1, 2)").await, "2\n3\n6\nok 0");
    c.run("CREATE PROCEDURE q() BEGIN DECLARE a INT; DECLARE c CURSOR FOR SELECT SQL_CALC_FOUND_ROWS id FROM t ORDER BY id LIMIT 2; OPEN c; FETCH c INTO a; FETCH c INTO a; CLOSE c; SELECT a, FOUND_ROWS(); END").await;
    assert_eq!(c.run("CALL q()").await, "2|6\nok 0");
    c.run("CREATE FUNCTION f() RETURNS INT READS SQL DATA BEGIN DECLARE a INT; SELECT SQL_CALC_FOUND_ROWS id INTO a FROM t ORDER BY id LIMIT 1; RETURN FOUND_ROWS(); END").await;
    assert_eq!(c.run("SELECT f()").await, "6");
    // It says nothing of a view, whose LIMIT stays.
    assert_eq!(c.run("CREATE VIEW v AS SELECT SQL_CALC_FOUND_ROWS id FROM t ORDER BY id LIMIT 2; SELECT * FROM v; SELECT FOUND_ROWS()").await, "ok 0\n1\n2\n2");
    assert!(c.run("EXPLAIN SELECT SQL_CALC_FOUND_ROWS id FROM t LIMIT 1").await.starts_with("1|SIMPLE|t|"));
    // Refused, never without their LIMIT.
    for sql in ["INSERT INTO t SELECT SQL_CALC_FOUND_ROWS id + 10 FROM t LIMIT 1", "CREATE TABLE u AS SELECT SQL_CALC_FOUND_ROWS id FROM t LIMIT 1", "(SELECT SQL_CALC_FOUND_ROWS id FROM t LIMIT 4) LIMIT 1"] {
        assert!(c.run(sql).await.starts_with("1235 "), "{sql}");
    }
}

/// A long INSERT of literals is read some rows at a time out of its own text, also where that is prepared and doesn't
/// begin at its first byte.
#[tokio::test]
async fn a_long_prepared_insert_begins_after_a_comment() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, s VARCHAR(100))").await;
    let rows = (1..=1_500).map(|i| format!("({i}, '{}')", "x".repeat(60))).collect::<Vec<_>>().join(", ");
    let p = c.0.prepare(format!("\n  /* by an application that says so */ INSERT INTO t VALUES {rows} -- and more").as_bytes()).await.unwrap();
    let mut out = support::Text::default();
    c.0.execute_prepared(p.id, vec![], &mut out).await.unwrap();
    assert_eq!(c.run("SELECT COUNT(*), SUM(id), SUM(LENGTH(s)) FROM t").await, "1500|1125750|90000");
}

/// A condition on a view finds its index however long the sums in it are, as in MySQL.
#[tokio::test]
async fn views_of_long_sums_keep_their_index() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    let sum = vec!["n"; 200].join(" + ");
    c.run(&format!("CREATE TABLE t (id INT PRIMARY KEY, k INT, n INT, KEY (k)); INSERT INTO t VALUES (1, 1, 1), (2, 1, 2), (3, 2, 3); CREATE VIEW a AS SELECT id, k, {sum} AS s FROM t; CREATE VIEW b AS SELECT id, k, s + 1 AS s FROM a")).await;
    for (sql, rows, key) in [("SELECT s FROM a WHERE id = 2", "400", "PRIMARY"), ("SELECT s FROM b WHERE id = 2", "401", "PRIMARY"), ("SELECT s FROM b WHERE k = 2", "601", "k"), ("SELECT x.s FROM t JOIN b x ON x.id = t.k WHERE t.id = 3", "401", "PRIMARY")] {
        assert_eq!(c.run(sql).await, rows, "{sql}");
        let plan = c.run(&format!("EXPLAIN {sql}")).await;
        assert!(!plan.contains("derived") && plan.lines().last().unwrap().contains(&format!("|{key}|")), "{sql}: {plan}");
    }
}

/// The list of an IN is there once for all copies of its condition: what one of them makes of it is its own.
#[tokio::test]
async fn a_list_is_the_same_for_everybody_who_reads_it() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    let long = (0..40).map(|i| (i * 2).to_string()).collect::<Vec<_>>().join(", ");
    c.run("CREATE TABLE l (id INT PRIMARY KEY, n INT, KEY n (n)); INSERT INTO l VALUES (1, 1), (2, 4), (3, 3), (4, 10), (5, 6)").await;
    // Constants alone, and one with columns and a parameter, run twice with other values.
    c.run(&format!("PREPARE a FROM 'SELECT GROUP_CONCAT(id ORDER BY id) FROM l WHERE n IN ({long}) AND id > ?'; PREPARE b FROM 'SELECT GROUP_CONCAT(id ORDER BY id) FROM l WHERE n IN (id, ?, id + 2)'")).await;
    for (x, a, b) in [(1, "2,4,5", "1,2,3"), (4, "5", "1,2,3"), (10, "NULL", "1,2,3,4"), (2, "4,5", "1,2,3")] {
        c.run(&format!("SET @x = {x}")).await;
        assert_eq!([c.run("EXECUTE a USING @x").await, c.run("EXECUTE b USING @x").await], [a, b], "{x}");
    }
    c.run(&format!("CREATE FUNCTION f(x INT, y INT) RETURNS INT DETERMINISTIC RETURN (x IN ({long})) + 10 * (x IN (y, y + 1, 7))")).await;
    assert_eq!(c.run("SELECT GROUP_CONCAT(f(n, id) ORDER BY id), GROUP_CONCAT(f(id, n) ORDER BY id) FROM l").await, "10,1,10,1,11|10,1,10,1,0");
    // A view that is taken into its reader twice: its columns stand elsewhere for each.
    c.run(&format!("CREATE VIEW v AS SELECT id, n, n IN (id, id + 2, 6) AS x, n IN ({long}) AS y FROM l")).await;
    assert_eq!(c.run("SELECT GROUP_CONCAT(a.x, b.x, a.y, b.y ORDER BY a.id) FROM v a JOIN v b ON b.id = a.id + 1").await, "1101,1110,1001,0111");
    assert_eq!(c.run("SELECT GROUP_CONCAT(id ORDER BY id) FROM v WHERE x AND y").await, "2,5");
}

/// Where MySQL looks for a text in each branch by one collation, and here the set is made first by another: nothing is changed or stored.
#[tokio::test]
async fn a_change_refuses_a_set_of_texts_with_another_collation() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, s VARCHAR(9), b VARCHAR(9) COLLATE utf8mb4_bin, i INT); INSERT INTO t VALUES (1, 'a', 'a', 1), (2, 'A', 'A', 2); CREATE TABLE r LIKE t; INSERT INTO r SELECT * FROM t").await;
    let asks = |c: &str| [format!("DELETE FROM t WHERE {c}"), format!("UPDATE t SET i = 3 WHERE {c}"), format!("INSERT INTO r SELECT id + 5, s, b, i FROM t WHERE {c}"), format!("CREATE TABLE n AS SELECT id FROM t WHERE {c}")];
    for refused in [
        "b NOT IN (SELECT s FROM r INTERSECT SELECT s FROM r)", "b IN (SELECT s FROM r EXCEPT SELECT 'b')", "b = ANY (SELECT s FROM r EXCEPT ALL SELECT s FROM r)",
        "s <> ALL (SELECT s FROM r UNION SELECT b FROM r)", "s IN (SELECT b FROM r UNION SELECT s FROM r)", "(i, b) IN (SELECT i, s FROM r INTERSECT SELECT i, s FROM r)",
        "b IN ((SELECT s FROM r INTERSECT SELECT s FROM r) UNION SELECT 'x')",
    ] {
        for sql in asks(refused) {
            let said = c.run(&sql).await;
            assert!(said.starts_with("1235 ") && said.contains("COLLATE"), "{sql}: {said}");
        }
        assert!(!c.run(&format!("SELECT id FROM t WHERE {refused}")).await.starts_with("1235 "), "{refused}");
    }
    assert_eq!(c.run("SELECT GROUP_CONCAT(id, i) FROM t").await, "11,22");
    for done in [
        "b NOT IN (SELECT s COLLATE utf8mb4_bin FROM r INTERSECT SELECT s COLLATE utf8mb4_bin FROM r)", "b IN (SELECT s FROM r UNION SELECT 'none')", "b NOT IN (SELECT s FROM r UNION SELECT b FROM r)", "s IN (SELECT s FROM r EXCEPT SELECT s FROM r)",
        "b IN (SELECT b FROM r INTERSECT SELECT b FROM r)", "i IN (SELECT i FROM r EXCEPT SELECT i FROM r)", "b IN (SELECT DISTINCT s FROM r)", "b IN (SELECT x.s FROM (SELECT s FROM r EXCEPT SELECT 'b') x)",
    ] {
        for sql in asks(done) {
            let said = c.run(&format!("START TRANSACTION; {sql}; ROLLBACK; DROP TABLE IF EXISTS n")).await;
            assert!(!said.contains("1235 "), "{sql}: {said}");
        }
    }
}

/// `(g, i / 3) NOT IN (…)`: a pair that is there isn't deleted because one side has more digits than the other shows. With IN in a condition the
/// shown ones count, as on MySQL with fresh statistics.
#[tokio::test]
async fn all_digits_of_a_pair_count_where_false_isnt_unknown() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, g INT, i INT); INSERT INTO t VALUES (1, 1, 1), (2, 1, 2), (3, 2, 3), (4, 2, 4), (5, 3, 5), (6, 3, 6); CREATE TABLE r LIKE t; INSERT INTO r SELECT * FROM t").await;
    for (none, sql) in [("ok 0", "DELETE FROM t WHERE {}"), ("ok 0", "UPDATE t SET g = 9 WHERE {}"), ("0", "SELECT COUNT(*) FROM t WHERE {}"), ("0", "SELECT SUM({}) FROM t")] {
        for pair in ["(g, i / 3) NOT IN (SELECT g, i / 3 FROM r)", "NOT ((g, i / 3) IN (SELECT DISTINCT g, i / 3 FROM r))", "(g, i / 3) <> ALL (SELECT g, i / 3 FROM r WHERE r.g = t.g)", "(id, g, i / 3) NOT IN (SELECT id, g, i / 3 FROM r)", "((g, i / 3) NOT IN (SELECT g, i / 3 FROM r) OR g > 7)"] {
            let sql = sql.replace("{}", pair);
            assert!(c.run(&sql).await.starts_with(none), "{sql}");
        }
    }
    for (found, sql) in [
        ("6", "SELECT SUM({}) FROM t"), ("6", "SELECT COUNT(*) FROM t WHERE CASE WHEN {} THEN 1 ELSE 0 END = 1"), ("6", "SELECT COUNT(*) FROM t WHERE ({}) = 1"),
        ("2", "SELECT COUNT(*) FROM t WHERE NOT ((g, i / 3) NOT IN (SELECT g, i / 3 FROM r)) OR id < 0"), ("4", "SELECT COUNT(*) FROM t WHERE ((g, i / 3) NOT IN (SELECT g, i / 3 FROM r)) IS NOT FALSE"),
        ("2", "SELECT COUNT(*) FROM t WHERE {} OR id < 0"), ("2", "SELECT COUNT(*) FROM (SELECT id, g, i FROM t HAVING {}) x"), ("2", "SELECT COUNT(*) FROM t WHERE IF({}, 1, 0)"),
        ("4", "SELECT COUNT(*) FROM t WHERE ({}) IS NOT TRUE"), ("4", "SELECT COUNT(*) FROM t WHERE (NOT ({})) IS NOT FALSE"), ("2", "SELECT COUNT(*) FROM t WHERE NOT (NOT ({})) OR id < 0"), ("ok 2", "DELETE FROM t WHERE {} OR id < 0"),
    ] {
        let sql = sql.replace("{}", "(g, i / 3) IN (SELECT g, i / 3 FROM r)");
        assert!(c.run(&sql).await.starts_with(found), "{sql}");
    }
}
