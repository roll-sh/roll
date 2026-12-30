//! Review rv-engine: depth. Each case runs in a process of its own, on a worker whose stack is 2 MB as in rolld, so
//! that one that ends the process is a line in the answer and not the end of the test.
//!
//! `cargo test --profile fleet -p mysql-engine --test rv_deep -- every_way --nocapture`; `RV_ONLY=JSON` asks some.
#![cfg(all(target_os = "linux", not(debug_assertions)))] // some 990 processes

mod support;

use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use support::Server;

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

/// A name, how it is prepared, what is asked, and whether it has to work.
struct Case {
    name: String,
    before: Vec<String>,
    ask: Vec<String>,
    works: bool,
}

fn around(open: &str, middle: &str, close: &str, n: usize) -> String {
    format!("{}{middle}{}", open.repeat(n), close.repeat(n))
}

fn list(n: usize, f: impl Fn(usize) -> String, by: &str) -> String {
    (0..n).map(f).collect::<Vec<_>>().join(by)
}

fn cases() -> Vec<Case> {
    let mut all: Vec<Case> = Vec::new();
    let mut add = |name: String, before: Vec<String>, ask: Vec<String>, works: bool| all.push(Case { name, before, ask, works });
    let one = |s: String| vec![s];

    // What people and their libraries write: long and flat. All of it has to work.
    for n in [100, 1_000, 5_000] {
        for (what, sql) in [
            ("AND", list(n, |i| format!("n <> {}", i + 10), " AND ")), ("OR", list(n, |i| format!("n = {i}"), " OR ")), ("OR of ANDs", list(n, |i| format!("(id = {i} AND n = {i})"), " OR ")), ("XOR", if n > 200 { "1".into() } else { list(n, |i| format!("n = {i}"), " XOR ") }),
            ("IN", format!("n IN ({})", list(n, |i| i.to_string(), ", "))), ("rows IN", format!("(id, n) IN ({})", list(n, |i| format!("({i}, {i})"), ", "))), ("IN with expressions", format!("n IN ({})", list(n, |i| format!("{i} + id - id"), ", "))),
        ] {
            for q in [format!("SELECT COUNT(*) FROM t WHERE {sql}"), format!("UPDATE t SET n = n WHERE {sql}")] {
                add(format!("usual: {what} of {n}"), vec![], one(q), true);
            }
        }
        for (what, sql) in [
            ("CASE", format!("SELECT CASE n {} END FROM t", list(n, |i| format!("WHEN {i} THEN {i}"), " "))), ("CASE WHEN", format!("UPDATE t SET n = CASE {} ELSE n END", list(n, |i| format!("WHEN id = {} THEN {i}", i + 5), " "))),
            ("CONCAT", format!("SELECT LENGTH(CONCAT({})) FROM t", list(n, |i| format!("'{i}'"), ", "))), ("COALESCE", format!("SELECT COALESCE({}) FROM t", list(n, |_| "NULL".into(), ", "))),
            ("columns", format!("SELECT {} FROM t", list(n.min(4_000), |i| format!("n + {i} AS c{i}"), ", "))), ("VALUES", format!("INSERT INTO k VALUES {}", list(n, |i| format!("({}, 1)", i + 10), ", "))),
        ] {
            add(format!("usual: {what} of {n}"), vec![], one(sql), true);
        }
    }
    for n in [50, 200, 1_000] {
        add(format!("usual: UNION ALL of {n}"), vec![], one(list(n, |i| format!("SELECT {i}"), " UNION ALL ")), true);
        add(format!("usual: UNION of {n}"), vec![], one(list(n, |i| format!("SELECT id + {i} AS a FROM t"), " UNION ")), true);
        add(format!("usual: a list of CTEs of {n}"), vec![], one(format!("WITH {} SELECT * FROM {} LIMIT 1", list(n, |i| format!("c{i} AS (SELECT {i} AS a)"), ", "), list(n.min(60), |i| format!("c{i}"), ", "))), true);
    }
    for n in [30, 60, 120, 200] {
        for op in ["+", "||", "*", "-", "%", "|"] {
            add(format!("usual: {op} of {n}"), vec![], one(format!("SELECT {}", list(n, |_| "1".into(), &format!(" {op} ")))), true);
        }
        add(format!("usual: CONCATs in one another, {n}"), vec![], one(format!("SELECT {}", around("CONCAT('a', ", "'b'", ")", n))), true);
        add(format!("usual: ANDs in parentheses, {n}"), vec![], one(format!("SELECT COUNT(*) FROM t WHERE {}", around("(n > 0 AND ", "1", ")", n))), true);
        add(format!("usual: ORs to the left, {n}"), vec![], one(format!("SELECT COUNT(*) FROM t WHERE {}{}", "(".repeat(n), list(n, |i| format!("n = {i})"), " OR "))), true);
        add(format!("usual: IFs, {n}"), vec![], one(format!("SELECT {} FROM t", around("IF(n = 1, 1, ", "0", ")", n))), true);
        add(format!("usual: REPLACEs, {n}"), vec![], one(format!("SELECT {} FROM t", around("REPLACE(", "s", ", 'a', 'b')", n))), true);
    }

    // The same in what is kept: views, programs, tables. MySQL takes thousands of each.
    for n in [30, 60, 70, 100, 200] {
        let sum = list(n, |_| "n".into(), " + ");
        let ors = format!("{}{}", "(".repeat(n), list(n, |i| format!("n = {i})"), " OR "));
        for (what, sql) in [
            ("a view of a sum", format!("CREATE VIEW v1 AS SELECT {sum} AS a FROM t; SELECT * FROM v1")), ("a view of ORs to the left", format!("CREATE VIEW v1 AS SELECT id FROM t WHERE {ors}; SELECT * FROM v1")), ("a view of IFs", format!("CREATE VIEW v1 AS SELECT {} AS a FROM t; SELECT * FROM v1", around("IF(n = 1, 1, ", "0", ")", n))),
            ("a view of ANDs", format!("CREATE VIEW v1 AS SELECT id FROM t WHERE {}; SELECT * FROM v1", list(n, |i| format!("n <> {}", i + 9), " AND "))), ("a view of CASE WHENs", format!("CREATE VIEW v1 AS SELECT CASE {} END AS a FROM t; SELECT * FROM v1", list(n, |i| format!("WHEN n = {i} THEN {i}"), " "))), ("a view of a UNION", format!("CREATE VIEW v1 AS {}; SELECT * FROM v1", list(n, |i| format!("SELECT id + {i} AS a FROM t"), " UNION ALL "))),
            ("a procedure of a sum", format!("CREATE PROCEDURE p(n INT) SELECT {sum}; CALL p(1)")), ("a procedure of ELSEIFs", format!("CREATE PROCEDURE p(n INT) BEGIN IF n = -1 THEN SELECT 0; {} END IF; END; CALL p(3)", list(n, |i| format!("ELSEIF n = {i} THEN SELECT {i};"), " "))), ("a procedure of CASEs", format!("CREATE PROCEDURE p(n INT) BEGIN CASE n {} ELSE SELECT 0; END CASE; END; CALL p(3)", list(n, |i| format!("WHEN {i} THEN SELECT {i};"), " "))),
            ("a procedure of statements", format!("CREATE PROCEDURE p() BEGIN {} END; CALL p()", "UPDATE t SET n = n; ".repeat(n))), ("a trigger of a sum", format!("CREATE TRIGGER g BEFORE UPDATE ON t FOR EACH ROW SET NEW.n = {}; UPDATE t SET n = 1", list(n, |_| "OLD.n".into(), " + "))), ("a generated column", format!("CREATE TABLE g (n INT, a INT AS ({sum}) STORED, CHECK ({ors})); INSERT INTO g (n) VALUES (1); SELECT * FROM g")), ("|| in a view", format!("SET sql_mode = 'PIPES_AS_CONCAT'; CREATE VIEW v1 AS SELECT {} AS a; SELECT * FROM v1", list(n, |_| "'x'".into(), " || "))),
        ] {
            add(format!("usual, kept: {what} of {n}"), vec![], one(sql), true);
        }
    }

    // Operators and forms that aren't in deep.rs, in one another.
    for (open, close) in [
        ("- ", ""), ("~", ""), ("!", ""), ("NOT ", ""), ("+", ""), ("BINARY ", ""), ("- - (", ")"), ("", " IS NULL"), ("", " IS NOT TRUE"), ("", " COLLATE utf8mb4_bin"), ("", " + 1"), ("", " = 1"), ("", " <=> 1"), ("", " AND 1 OR 0"), ("", " XOR 1"), ("", " LIKE 1"), ("", " NOT LIKE 1 ESCAPE '|'"), ("", " REGEXP 1"), ("", " IN (1)"), ("", " NOT IN (1, 2)"), ("", " BETWEEN 0 AND 1"), ("1 BETWEEN ", " AND 2"),
        ("", " SOUNDS LIKE 1"), ("", " MEMBER OF ('[1]')"), ("", " DIV 1"), ("", " << 0"), ("", " || 0"), ("'2020-01-01' + INTERVAL ", " DAY"), ("", " + INTERVAL 1 DAY"), ("INTERVAL 1 DAY + ", ""), ("{d '2020-01-01'} = ", ""), ("{x ", "}"), ("CONVERT(", ", SIGNED)"), ("CONVERT(", " USING latin1)"), ("SUBSTRING(", " FROM 1 FOR 1)"), ("TRIM(BOTH 'a' FROM ", ")"), ("POSITION(1 IN ", ")"), ("EXTRACT(DAY FROM ", ")"),
        ("ROW(1, ", ") = ROW(1, 1)"), ("(1, ", ") IN ((1, 1))"), ("JSON_ARRAY(", ")"), ("JSON_OBJECT('a', ", ")"), ("JSON_EXTRACT(JSON_ARRAY(", "), '$[0]')"), ("JSON_MERGE_PRESERVE('[]', ", ")"), ("CAST(JSON_ARRAY(", ") AS CHAR)"), ("JSON_SCHEMA_VALID('{}', JSON_ARRAY(", "))"), ("@a := ", ""), ("@a := (", ") + 1"), ("LAST_INSERT_ID(", ")"), ("GET_LOCK('a', ", ")"), ("INTERVAL(1, ", ")"), ("FIELD(1, ", ")"), ("ELT(1, ", ")"), ("DATE_ADD('2020-01-01', INTERVAL ", " DAY)"), ("CHAR(", " USING utf8mb4)"), ("WEIGHT_STRING(", ")"), ("IFNULL(NULL, ", ")"), ("NULLIF(", ", 3)"), ("REGEXP_REPLACE(", ", 'a', 'b')"), ("CASE WHEN 0 THEN 1 ELSE ", " END"), ("ANY_VALUE(", ")"),
        ("(SELECT * FROM (SELECT ", ") x)"), ("(SELECT ", " UNION SELECT 1 LIMIT 1)"), ("(SELECT ", " FROM DUAL WHERE 1 GROUP BY 1 HAVING 1)"), ("(SELECT SUM(", ") OVER ())"), ("(VALUES ROW(", "))"), ("(WITH a AS (SELECT ", " AS b) SELECT b FROM a)"), ("1 > ALL (SELECT ", ")"), ("(1, 1) IN (SELECT 1, ", ")"), ("(SELECT GROUP_CONCAT(1 ORDER BY ", "))"), ("(SELECT a FROM JSON_TABLE(JSON_ARRAY(", "), '$[*]' COLUMNS (a INT PATH '$')) j)"),
    ] {
        for n in [60, 127, 254, 1_000, 100_000] {
            let e = around(open, "1", close, n);
            if e.len() > 6 << 20 {
                continue;
            }
            let mut ask = vec![format!("SELECT {e}")];
            if n < 1_000 {
                let quoted = e.replace('\'', "''");
                ask.extend([format!("SELECT id FROM t WHERE {e} AND n = {e} ORDER BY {e}"), format!("SELECT {e}, COUNT(*) FROM t GROUP BY {e} WITH ROLLUP"), format!("EXPLAIN FORMAT=TREE SELECT id FROM t WHERE {e}"), format!("UPDATE t SET n = {e} WHERE id = 1"),
                    format!("INSERT INTO k VALUES (5, {e}) ON DUPLICATE KEY UPDATE n = {e}"), format!("PREPARE s FROM 'SELECT {quoted} FROM t WHERE id = ?'"), "SET @i = 1; EXECUTE s USING @i; EXECUTE s USING @i; DEALLOCATE PREPARE s".into(), format!("CREATE VIEW v1 AS SELECT id, {e} AS a FROM t"), "SELECT * FROM v1 WHERE a = 1".into(),
                    format!("CREATE TABLE g (id INT, a INT AS ({e}) VIRTUAL, KEY ((id + ({e}))))"), "INSERT INTO g (id) VALUES (1), (2); SELECT * FROM g; SHOW CREATE TABLE g".into(), format!("SELECT * FROM t PARTITION (p0) WHERE {e}"), format!("SET @x = {e}"), format!("DO {e}"), format!("SHOW VARIABLES WHERE {e}"), format!("CALL nothing({e})"), format!("DELETE FROM k WHERE n = {e} ORDER BY {e} LIMIT 1"), format!("SELECT 1 LIMIT {e}")]);
            }
            add(format!("{open}…{close} {n} deep"), vec![], ask, false);
        }
    }

    // Two that nest in each other, long and deep at once.
    for (a, b) in [(("(SELECT ", ")"), ("1 + (", ")")), (("(SELECT * FROM (SELECT ", " AS a) x)"), ("CASE WHEN 1 THEN ", " END")), (("EXISTS (SELECT 1 FROM t a LEFT JOIN t b ON ", ")"), ("NOT (", ")")), (("JSON_LENGTH(JSON_ARRAY(", "))"), ("IF(1, ", ", 0)")), (("(SELECT SUM(", ") OVER (ORDER BY id) FROM t LIMIT 1)"), ("1 IN (2, ", ")")), (("(SELECT MAX(", ") FROM t WHERE id = 1)"), ("CONCAT(", ", '')"))] {
        for (n, k) in [(60, 2), (30, 5), (12, 18), (62, 3), (85, 1)] {
            let pair = |middle: String| format!("{}{}{}{}{}", a.0, b.0.repeat(k), middle, b.1.repeat(k), a.1);
            let e = (0..n).fold("1".to_string(), |m, _| pair(m));
            let long = list(200, |i| format!("n <> {}", i + 10), " AND ");
            add(format!("{}…{} with {} of {}…{} between, {n} deep", a.0, a.1, k, b.0, b.1), vec![], vec![format!("SELECT {e}"), format!("SELECT {e} FROM t WHERE {long} AND {e}"), format!("SELECT {}", list(40, |_| e.clone(), ", ")), format!("CREATE VIEW v1 AS SELECT {e} AS a"), "SELECT * FROM v1".into(), format!("EXPLAIN FORMAT=TREE SELECT {e}")], false);
        }
    }

    // Short texts that name each other.
    for n in [60, 62, 63, 300, 3_000] {
        add(format!("CTEs each of which reads the one before, {n}"), vec![], vec![format!("WITH c0 AS (SELECT 1 AS a), {} SELECT * FROM c{n}", list(n, |i| format!("c{} AS (SELECT a + 1 AS a FROM c{i})", i + 1), ", ")), format!("WITH c0 AS (SELECT 1 AS a), {} SELECT * FROM c{n}", list(n, |i| format!("c{} AS (SELECT DISTINCT a + 1 AS a FROM c{i} LIMIT 5)", i + 1), ", "))], n <= 60);
        add(format!("windows of windows, {n}"), vec![], one(format!("SELECT SUM(n) OVER w{n} FROM t WINDOW w0 AS (PARTITION BY id), {}", list(n, |i| format!("w{} AS (w{i})", i + 1), ", "))), false);
        add(format!("windows of windows, the last first, {n}"), vec![], one(format!("SELECT SUM(n) OVER w0 FROM t WINDOW {}, w{n} AS (ORDER BY id)", list(n, |i| format!("w{i} AS (w{})", i + 1), ", "))), false);
        add(format!("LATERAL after LATERAL, {n}"), vec![], one(format!("SELECT * FROM (SELECT 1 AS a) x0 {}", list(n, |i| format!("JOIN LATERAL (SELECT x{i}.a + 1 AS a) x{}", i + 1), " "))), false);
        add(format!("comments in one another, {n}"), vec![], one(format!("SELECT 1 {} 2 {}", "/*!50000 +".repeat(n), "*/".repeat(n))), false);
        add(format!("EXPLAIN EXPLAIN, {n}"), vec![], one(format!("{} SELECT 1", "EXPLAIN ".repeat(n))), false);
        add(format!("columns of columns, {n}"), vec![], vec![format!("CREATE TABLE g (c0 INT, {})", list(n.min(1_000), |i| format!("c{} INT AS ({}) VIRTUAL", i + 1, around("(", &format!("c{i}"), " + 1)", 50)), ", ")), "INSERT INTO g (c0) VALUES (1); SELECT * FROM g; UPDATE g SET c0 = 2".into(), format!("SELECT * FROM g WHERE c{} > 1", n.min(1_000))], false);
    }
    for (n, high) in [(20, 40), (61, 55), (61, 20)] {
        let e = |inner: String| around("(", &inner, " + 1)", high);
        let views = |distinct: &str| (1..=n).map(|i| format!("CREATE VIEW v{i} AS SELECT {distinct}id, {} AS a FROM v{}", e("a".into()), i - 1)).collect::<Vec<_>>();
        let mut before = vec!["CREATE VIEW v0 AS SELECT id, n AS a FROM t".to_string()];
        before.extend(views(""));
        let ask = vec![format!("SELECT * FROM v{n}"), format!("SELECT a FROM v{n} WHERE a > 1 AND a < 100000 GROUP BY a HAVING a > 1 ORDER BY a"), format!("SELECT x.a, y.a FROM v{n} x JOIN v{n} y ON x.a = y.a AND x.id = y.id"), format!("EXPLAIN FORMAT=TREE SELECT * FROM v{n} WHERE a = 5"), format!("UPDATE v{n} SET id = id WHERE a = 7"), format!("CREATE TABLE made AS SELECT * FROM v{n}"), format!("SELECT (SELECT MAX(a) FROM v{n} WHERE id = t.id) FROM t"), format!("PREPARE s FROM 'SELECT * FROM v{n} WHERE a > ?'"), "SET @a = 1; EXECUTE s USING @a".into(), "SELECT COUNT(*) FROM information_schema.columns WHERE table_schema = 'test'".into(), format!("SHOW FIELDS FROM v{n}")];
        add(format!("{n} views on views, each {high} high"), before, ask, n * high < 1_000);
        let two = |i: usize| format!("CREATE VIEW w{i} AS SELECT a + a AS a FROM w{}", i - 1);
        if high == 20 {
            let mut before = vec!["CREATE VIEW w0 AS SELECT n AS a FROM t".to_string()];
            before.extend((1..=n).map(two));
            add(format!("{n} views that each name the one before twice"), before, vec![format!("SELECT * FROM w{n}"), "SELECT * FROM w12".into(), "SELECT * FROM w24".into()], false);
        }
    }

    // Programs that call each other.
    for n in [20, 100, 254, 1_000, 5_000] {
        let deep = around("(", "x", " + 1)", 50);
        add(format!("a procedure that calls itself, {n}"), one("CREATE PROCEDURE p(x INT) BEGIN IF x > 0 THEN CALL p(x - 1); END IF; END".into()), vec![format!("SET max_sp_recursion_depth = {}", n.min(255)), format!("CALL p({n})"), "SELECT 1".into()], false);
        add(format!("one with a query, a cursor, a handler and a deep expression, {n}"), one(format!("CREATE PROCEDURE p(x INT) BEGIN DECLARE a INT; DECLARE c CURSOR FOR SELECT {deep} FROM t; DECLARE EXIT HANDLER FOR SQLEXCEPTION BEGIN CALL p(x - 1); RESIGNAL; END; OPEN c; FETCH c INTO a; IF x > 0 THEN BEGIN CALL p(x - 1); END; END IF; SIGNAL SQLSTATE '45000'; END")), vec![format!("SET max_sp_recursion_depth = {}", n.min(8)), "CALL p(8)".into()], false);
        add(format!("a prepared text that calls the procedure, {n}"), one("CREATE PROCEDURE p(x INT) BEGIN IF x > 0 THEN SET @s = CONCAT('CALL p(', x - 1, ')'); PREPARE s FROM @s; EXECUTE s; END IF; END".into()), vec![format!("SET max_sp_recursion_depth = {}", n.min(255)), format!("CALL p({n})")], false);
        if n <= 1_000 {
            let mut before = vec!["CREATE FUNCTION f0(x INT) RETURNS INT DETERMINISTIC RETURN x".to_string()];
            before.extend((1..=n).map(|i| format!("CREATE FUNCTION f{i}(x INT) RETURNS INT READS SQL DATA RETURN (SELECT MAX(f{}({deep})) FROM t)", i - 1)));
            add(format!("functions that call functions in queries, {n}"), before, vec![format!("SELECT f{n}(1)"), format!("SELECT f{n}(id) FROM t WHERE f{n}(id) > 0"), format!("SET @a = f{n}(1)")], false);
            let mut before = vec!["CREATE FUNCTION f0(x INT) RETURNS INT DETERMINISTIC RETURN x".to_string(), "CREATE VIEW v0 AS SELECT id, f0(n) AS a FROM t".into()];
            before.extend((1..=n).flat_map(|i| [format!("CREATE FUNCTION f{i}(x INT) RETURNS INT READS SQL DATA RETURN (SELECT MAX(a) + x FROM v{})", i - 1), format!("CREATE VIEW v{i} AS SELECT id, f{i}(n) AS a FROM t")]));
            add(format!("functions and views in turn, {n}"), before, vec![format!("SELECT * FROM v{}", n.min(12)), format!("EXPLAIN SELECT * FROM v{n}")], false);
            let mut before = vec!["CREATE TABLE z0 (id INT PRIMARY KEY)".to_string()];
            before.extend((1..=n).flat_map(|i| [format!("CREATE TABLE z{i} (id INT PRIMARY KEY)"), format!("CREATE TRIGGER g{i} BEFORE INSERT ON z{i} FOR EACH ROW BEGIN DECLARE x INT DEFAULT 1; IF {deep} THEN INSERT INTO z{} VALUES (NEW.id); END IF; END", i - 1)]));
            add(format!("triggers that fire triggers, {n}"), before, vec![format!("INSERT INTO z{n} VALUES (1)"), format!("INSERT INTO z{n} VALUES (1)")], false);
            let mut before = vec!["CREATE TABLE z0 (id INT PRIMARY KEY, KEY (id))".to_string()];
            before.extend((1..=n).map(|i| format!("CREATE TABLE z{i} (id INT PRIMARY KEY, FOREIGN KEY (id) REFERENCES z{} (id) ON DELETE CASCADE ON UPDATE CASCADE)", i - 1)));
            before.extend((0..=n).map(|i| format!("INSERT INTO z{i} VALUES (1)")));
            add(format!("cascades from table to table, {n}"), before, vec!["UPDATE z0 SET id = 2".into(), "DELETE FROM z0".into(), "DROP TABLE z0".into(), "TRUNCATE z0".into()], false);
        }
        add(format!("rows that refer to rows, {n}"), vec!["CREATE TABLE z (id INT PRIMARY KEY, up INT, FOREIGN KEY (up) REFERENCES z (id) ON DELETE CASCADE)".into(), format!("INSERT INTO z VALUES (0, NULL), {}", list(n, |i| format!("({}, {i})", i + 1), ", "))], vec!["DELETE FROM z WHERE id = 0".into(), "SELECT COUNT(*) FROM z".into()], false);
        let mut before = vec!["CREATE ROLE r0".to_string(), "GRANT SELECT ON *.* TO r0".into()];
        before.extend((1..=n.min(1_500)).flat_map(|i| [format!("CREATE ROLE r{i}"), format!("GRANT r{} TO r{i}", i - 1)]));
        add(format!("roles of roles, {n}"), before, vec![format!("SHOW GRANTS FOR r{}", n.min(1_500)), format!("CREATE USER u IDENTIFIED BY 'aB3$aB3$aB3$'; GRANT r{} TO u; SHOW GRANTS FOR u USING r{}", n.min(1_500), n.min(1_500)), format!("GRANT r{} TO r0", n.min(1_500))], false);
    }

    // Values that nest, put together at run time.
    for n in [99, 100, 101, 300, 5_000, 20_000, 40_000, 100_000] {
        let text = |open: &str, middle: &str, close: &str| format!("CONCAT(REPEAT('{open}', {n}), '{middle}', REPEAT('{close}', {n}))");
        let (array, object) = (text("[", "1", "]"), text("{\"a\":", "1", "}"));
        for (what, d) in [("arrays", &array), ("objects", &object)] {
            add(format!("a document of {n} {what}"), vec![], ["CAST(@ AS JSON)", "JSON_VALID(@)", "JSON_DEPTH(@)", "JSON_PRETTY(@)", "JSON_EXTRACT(@, '$**.a')", "JSON_SEARCH(@, 'all', '1')", "JSON_CONTAINS(@, @)", "JSON_OVERLAPS(@, @)", "JSON_MERGE_PATCH(@, @)", "JSON_MERGE_PRESERVE(@, @)", "JSON_SCHEMA_VALID(@, @)", "JSON_ARRAY(CAST(@ AS JSON))", "JSON_SET('[]', '$[0]', CAST(@ AS JSON))", "JSON_UNQUOTE(@)", "JSON_KEYS(@)", "JSON_REMOVE(@, '$[0]')", "JSON_STORAGE_SIZE(@)", "JSON_SCHEMA_VALIDATION_REPORT(@, @)"]
                .iter().map(|f| format!("SELECT LENGTH({})", f.replace('@', d))).chain([format!("INSERT INTO docs VALUES (1, {d})"), "SELECT j, JSON_ARRAY(j), JSON_OBJECT('a', j) FROM docs; SELECT * FROM docs ORDER BY j; SELECT DISTINCT j FROM docs; SELECT JSON_ARRAYAGG(j) FROM docs; UPDATE docs SET j = JSON_ARRAY(j)".into()]).collect(), false);
        }
        add(format!("a document that grows in a WITH RECURSIVE, {n}"), one("SET cte_max_recursion_depth = 1000000".into()), ["JSON_ARRAY(j)", "JSON_OBJECT('a', j)", "JSON_SET('[1]', '$[0]', j)", "JSON_ARRAY_APPEND('[]', '$', j)", "JSON_MERGE_PRESERVE(JSON_ARRAY(j), '1')", "JSON_INSERT('{}', '$.a', j)"].iter().map(|f| format!("WITH RECURSIVE q AS (SELECT CAST('[]' AS JSON) AS j, 1 AS n UNION ALL SELECT {f}, n + 1 FROM q WHERE n < {n}) SELECT MAX(n), MAX(JSON_DEPTH(j)), MAX(LENGTH(j)) FROM q WHERE n > {n} - 2")).collect(), false);
        if n <= 5_000 {
            add(format!("a document that grows in a variable, {n}"), one(format!("CREATE PROCEDURE p() BEGIN DECLARE i INT DEFAULT 0; DECLARE j JSON DEFAULT '[]'; WHILE i < {n} DO SET j = JSON_ARRAY(j), j = JSON_OBJECT('a', j), i = i + 1; END WHILE; INSERT INTO docs VALUES (2, j); SELECT LENGTH(j); END")), vec!["CALL p()".into(), "SELECT JSON_DEPTH(j) FROM docs; SELECT * FROM docs".into()], false);
            add(format!("a document that grows in its column, {n}"), one("INSERT INTO docs VALUES (3, '[]')".into()), vec![format!("CREATE PROCEDURE p() BEGIN DECLARE i INT DEFAULT 0; WHILE i < {n} DO UPDATE docs SET j = JSON_ARRAY(j); SET i = i + 1; END WHILE; END"), "CALL p()".into(), "SELECT JSON_DEPTH(j) FROM docs".into(), "SELECT id FROM docs".into(), "INSERT INTO docs VALUES (9, '[]'); SELECT COUNT(*) FROM docs".into(), "CHECK TABLE docs".into(), "ALTER TABLE docs ADD c INT, ALGORITHM = COPY".into(), "DELETE FROM docs WHERE id = 3".into(), "SELECT * FROM docs".into()], false);
        }
        if n <= 5_000 {
            for f in ["(SELECT JSON_ARRAYAGG(j))", "(SELECT JSON_OBJECTAGG('a', j))", "(SELECT JSON_ARRAYAGG(j) OVER ())", "CAST(CONCAT('[', CAST(j AS CHAR), ']') AS JSON)", "JSON_MERGE_PATCH('{}', JSON_OBJECT('a', j))", "JSON_REPLACE('[1]', '$[0]', j)", "(SELECT a FROM JSON_TABLE(JSON_ARRAY(j), '$' COLUMNS (a JSON PATH '$')) x)"] {
                add(format!("a document that grows by {f}, {n}"), one(format!("CREATE PROCEDURE p() BEGIN DECLARE i INT DEFAULT 0; DECLARE j JSON DEFAULT '[]'; WHILE i < {n} DO SET j = {f}, i = i + 1; END WHILE; INSERT INTO docs VALUES (2, j); END")), vec!["CALL p()".into(), "SELECT JSON_DEPTH(j) FROM docs; SELECT * FROM docs".into()], false);
            }
        }
        if (5_000..100_000).contains(&n) && n % 5_000 == 0 {
            // A hundred levels a step.
            for (what, open, close) in [("arrays", "JSON_ARRAY(", ")"), ("objects", "JSON_OBJECT('a', ", ")"), ("arrays of two", "JSON_ARRAY(1, ", ")")] {
                let (f, g) = (around(open, "j", close, 100), around(open, "j", close, 50));
                for last in if n > 5_000 { &["1", "LENGTH(j)", "j = JSON_ARRAY(j)"][..] } else { &["1", "LENGTH(j)", "j = JSON_ARRAY(j)", "JSON_DEPTH(j)", "JSON_TYPE(j)", "JSON_CONTAINS(j, '7')", "JSON_EXTRACT(j, '$[0]') IS NULL", "JSON_EXTRACT(j, '$**.b') IS NULL", "JSON_SEARCH(j, 'one', 'x')", "JSON_PRETTY(j) IS NULL", "CAST(j AS CHAR) IS NULL", "JSON_SCHEMA_VALID('{}', j)", "JSON_STORAGE_SIZE(j)", "JSON_OVERLAPS(j, j)", "JSON_VALID(j)", "MD5(j)"][..] } {
                    add(format!("{what} that grow a hundred a step, {n}, then {last}"), one("SET cte_max_recursion_depth = 1000000".into()), vec![format!("WITH RECURSIVE q AS (SELECT CAST('[]' AS JSON) AS j, 1 AS n UNION ALL SELECT {f}, n + 1 FROM q WHERE n < {}) SELECT {last} FROM q WHERE n = {}", n / 100, n / 100)], false);
                }
                add(format!("{what} in a variable that grow a hundred a step, {n}"), one(format!("CREATE PROCEDURE p() BEGIN DECLARE i INT DEFAULT 0; DECLARE j JSON DEFAULT '[]'; WHILE i < {} DO SET j = {g}, i = i + 1; END WHILE; SELECT JSON_TYPE(j); INSERT INTO docs VALUES (2, j); SELECT LENGTH(j); END", n / 50)), vec!["CALL p()".into(), "SELECT id FROM docs".into(), "SELECT * FROM docs".into(), "DELETE FROM docs".into(), "SELECT COUNT(*) FROM docs".into()], false);
            }
        }
        if n == 5_000 {
            for levels in [2_000, 4_000, 6_000, 8_000, 10_000, 14_000] {
                for (how, end) in [("dropped", "SELECT 1"), ("its length", "SELECT LENGTH(j)"), ("stored", "INSERT INTO docs VALUES (2, j)"), ("compared", "SELECT j = JSON_ARRAY(j)"), ("its depth", "SELECT JSON_DEPTH(j)"), ("copied", "SET k = j; SELECT 2")] {
                    add(format!("a variable {levels} levels deep, {how}"), one(format!("CREATE PROCEDURE p() BEGIN DECLARE i INT DEFAULT 0; DECLARE j, k JSON DEFAULT '[]'; WHILE i < {} DO SET j = {}, i = i + 1; END WHILE; {end}; END", levels / 50, around("JSON_ARRAY(", "j", ")", 50))), one("CALL p()".into()), false);
                }
            }
        }
        add(format!("a schema that refers to itself, and paths, {n}"), vec![], vec![format!("SELECT JSON_SCHEMA_VALID('{{\"$ref\": \"#\"}}', {array})"), format!("SELECT JSON_SCHEMA_VALID('{{\"definitions\": {{\"a\": {{\"items\": {{\"$ref\": \"#/definitions/a\"}}}}}}, \"$ref\": \"#/definitions/a\"}}', {array})"), format!("SELECT JSON_SCHEMA_VALID({}, '1')", text("{\"not\":", "{}", "}")), format!("SELECT JSON_EXTRACT('[1]', CONCAT('$', REPEAT('[0]', {n})))"), format!("SELECT JSON_EXTRACT('[1]', CONCAT('$', REPEAT('**', {n}), '[0]'))"), format!("SELECT JSON_SET('[]', CONCAT('$', REPEAT('[0]', {n})), 1)")], false);
        let patterns: Vec<String> = [("(", "a", ")"), ("(?:", "a", ")*"), ("(?=", "a", ")"), ("(?<!", "a", ")"), ("(?>", "a", ")"), ("[", "a", "]"), ("[a&&", "a", "]"), ("[^", "a", "]"), ("(a|", "a", ")"), ("", "a", "{1,2}"), ("", "a", "*"), ("(?i)", "a", ""), ("(?i:", "a", ")"), ("(a", "b", ")\\\\1"), ("\\\\Q", "a", "\\\\E"), ("(?#", "a", ")")].iter()
            .flat_map(|(a, b, c)| { let p = text(a, b, c); [format!("SELECT 'aaab' REGEXP {p}"), format!("SELECT REGEXP_REPLACE('aaab', {p}, 'x'), REGEXP_SUBSTR('aaab', {p}), REGEXP_INSTR('aaab', {p}), REGEXP_LIKE('aaab', {p}, 'c')")] }).collect();
        add(format!("patterns {n} deep"), vec![], patterns, false);
        add(format!("other texts that nest, {n}"), vec!["CREATE TABLE ft (id INT PRIMARY KEY, a TEXT, FULLTEXT KEY (a))".into(), "INSERT INTO ft VALUES (1, 'some words')".into()], vec![
            format!("SELECT * FROM ft WHERE MATCH (a) AGAINST ('{}' IN BOOLEAN MODE)", around("+(", "words", ")", n)), format!("SELECT * FROM ft WHERE MATCH (a) AGAINST ('{}' IN BOOLEAN MODE)", around("(some ", "words", ")", n)), format!("SELECT * FROM ft WHERE MATCH (a) AGAINST ('{}' IN BOOLEAN MODE)", "+-~<>".repeat(n)),
            format!("SELECT EXTRACTVALUE({}, '/a')", text("<a>", "1", "</a>")), format!("SELECT UPDATEXML({}, '/a', 'b')", text("<a>", "1", "</a>")), format!("SELECT EXTRACTVALUE('<a/>', {})", text("(", "1", ")")), format!("SELECT ST_ASTEXT(ST_GEOMFROMTEXT({}))", text("GEOMETRYCOLLECTION(", "POINT(1 1)", ")")), format!("SELECT ST_GEOMFROMGEOJSON({})", text("{\"type\":\"GeometryCollection\",\"geometries\":[", "", "]}")),
            format!("SELECT REPEAT('a', {n}) LIKE REPEAT('%a', {n}), REPEAT('a', {n}) LIKE REPEAT('_', {n})"), format!("SELECT * FROM JSON_TABLE({array}, '$' COLUMNS (a JSON PATH '$')) x"), format!("PREPARE s FROM 'SELECT {}'", around("(", "1", ")", n)), format!("SET @s = CONCAT('SELECT ', {})", text("-(", "1", ")")), "PREPARE s FROM @s; EXECUTE s".into(),
        ], false);
    }

    // The parser alone: what opens and never closes, and what holds statements.
    for n in [200, 1_000, 100_000, 1_000_000] {
        for open in ["(", "SELECT (", "(SELECT ", "CASE ", "IF(1,", "[", "{", "/*! ", "NOT ", "- ", "a.", "BEGIN ", "SELECT * FROM (", "SELECT * FROM ((t JOIN ", "WITH a AS (", "VALUES ROW(", "EXISTS(", "1 IN (", "CAST(", "@a:=", "PREPARE s FROM ", "EXPLAIN ", "ALTER TABLE t ADD CHECK (", "CREATE EVENT e ON SCHEDULE EVERY 1 DAY DO ", "BEGIN DECLARE EXIT HANDLER FOR 1 "] {
            if open.len() * n > 6 << 20 {
                continue;
            }
            add(format!("never closed: {open}, {n}"), vec![], vec![open.repeat(n), format!("SELECT 1 + {}", open.repeat(n)), format!("CREATE PROCEDURE p() BEGIN {}", open.repeat(n)), format!("SELECT * FROM t WHERE {}", open.repeat(n))], false);
        }
        let blocks = [("BEGIN ", "END; "), ("w: WHILE 0 DO ", "END WHILE; "), ("LOOP ", "END LOOP; "), ("IF 0 THEN SELECT 1; ELSE ", "END IF; "), ("IF 0 THEN SELECT 1; ELSEIF 1 THEN ", "END IF; "), ("BEGIN DECLARE CONTINUE HANDLER FOR NOT FOUND ", "END; "), ("CASE WHEN 1 THEN SELECT 1; ELSE ", "END CASE; ")];
        for (open, close) in blocks {
            if n <= 100_000 {
                add(format!("a body of {open}…{close}, {n}"), vec![], vec![format!("CREATE PROCEDURE p() BEGIN {} END", around(open, if open == "LOOP " { "SIGNAL SQLSTATE '45000'; " } else { "SELECT 1; " }, close, n)), "CALL p()".into(), "SHOW CREATE PROCEDURE p".into()], false);
            }
        }
    }
    for n in [60, 62, 100, 250, 3_000] {
        for (what, from) in [
            ("commas in parentheses", around("(t, ", "t z", ")", n)), ("joins in parentheses to the left", format!("{}t z{}", "(".repeat(n), list(n, |i| format!(" JOIN t a{i})"), ""))), ("USING", list(n, |i| format!("(SELECT 1 AS a) x{i}"), " JOIN ").replace(") x", ") x").to_string()), ("NATURAL", format!("t a0 {}", list(n, |i| format!("NATURAL JOIN t b{i}"), " "))),
            ("RIGHT JOIN", format!("t z {}", list(n, |i| format!("RIGHT JOIN t a{i} ON 1"), " "))), ("derived tables", list(n, |i| format!("(SELECT {i} AS a) x{i}"), ", ")), ("subqueries of ON", (0..n).fold("t z".to_string(), |q, i| format!("t a{i} JOIN t b{i} ON EXISTS (SELECT 1 FROM {q})"))),
        ] {
            add(format!("a FROM of {what}, {n}"), vec![], vec![format!("SELECT 1 FROM {from} LIMIT 1"), format!("SELECT * FROM {from} LIMIT 1"), format!("EXPLAIN SELECT 1 FROM {from}"), format!("DELETE z FROM {from}")], false);
        }
    }
    all
}

/// One of them, here: what it says to each statement, the time and the memory. Then the same, given up in the middle.
async fn run(case: Case) {
    let s = Arc::new(Server::start().await);
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, n INT, s TEXT); INSERT INTO t VALUES (1, 1, 'a'), (2, 2, 'b'); CREATE TABLE k (id INT PRIMARY KEY, n INT); INSERT INTO k VALUES (1, 1); CREATE TABLE docs (id INT PRIMARY KEY, j JSON)").await;
    let (b, a) = (Arc::new(case.before), Arc::new(case.ask));
    // On a worker, as the server's connections are.
    let (its, its_ask) = (b.clone(), a.clone());
    let mut c = tokio::spawn(async move {
        for q in its.iter() {
            let said = c.run(q).await;
            if said.lines().any(|l| !l.starts_with("ok ")) {
                println!("before: {} for {}", said.chars().take(90).collect::<String>(), q.chars().take(60).collect::<String>());
                break;
            }
        }
        for q in its_ask.iter() {
            let began = Instant::now();
            let said = c.run(q).await;
            println!("said: {:.1} s {}", began.elapsed().as_secs_f64(), said.replace('\n', " / ").chars().take(70).collect::<String>());
        }
        c
    }).await.unwrap();
    for q in a.iter().take(if std::env::var_os("RV_PATIENT").is_some() { 0 } else { 6 }) {
        for us in [50, 700, 6_000] {
            let mut other = s.connect(Some("test")).await;
            let q = q.clone();
            let j = tokio::spawn(async move { other.run(&q).await });
            tokio::time::sleep(Duration::from_micros(us)).await;
            j.abort();
            drop(tokio::time::timeout(Duration::from_secs(20), j).await);
        }
    }
    assert_eq!(c.run("SELECT 'here'").await, "here");
    let peak = std::fs::read_to_string("/proc/self/status").unwrap().lines().find(|l| l.starts_with("VmHWM")).map_or(String::new(), |l| l[6..].trim().to_string());
    println!("over: {peak}");
}

/// Short texts whose work doubles with each level: they take their time, and end when they are told to, while others
/// are served.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn doubles() {
    let Ok(which) = std::env::var("RV_DOUBLES") else { return };
    let (kind, n) = which.split_once(' ').unwrap();
    let n: usize = n.parse().unwrap();
    let q = match kind {
        "group" => format!("SELECT {}", around("(SELECT ", "1", " FROM DUAL WHERE 1 GROUP BY 1 HAVING 1)", n)),
        "groupby" => format!("SELECT {}", around("(SELECT ", "1", " GROUP BY 1)", n)),
        "having" => format!("SELECT {}", around("(SELECT ", "1", " HAVING 1)", n)),
        "order" => format!("SELECT {}", around("(SELECT ", "1", " AS a ORDER BY a)", n)),
        "alias" => format!("SELECT {}", around("(SELECT ", "1", " AS a FROM t GROUP BY a HAVING a > 0 LIMIT 1)", n)),
        "derived" => format!("SELECT * FROM {}", around("(SELECT a + a AS a FROM ", "(SELECT 1 AS a) x", ") x", n)),
        "views" => format!("SELECT * FROM w{n}"),
        "andor" => format!("SELECT 1{}", " AND 1 OR 0".repeat(n)),
        "case" => format!("SELECT {}", around("CASE ", "1", " WHEN 1 THEN 1 WHEN 2 THEN 2 END", n)),
        "between" => format!("SELECT {}", around("(", "id", " BETWEEN 0 AND 5)", n)).replace("SELECT ", "SELECT * FROM t WHERE "),
        "loop" | "loop-quiet" | "loop-handler" | "loop-label" => "CALL p()".into(),
        _ => format!("SELECT {}", around("(SELECT ", "1", &format!(" {kind})"), n)),
    };
    let s = Arc::new(Server::start().await);
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, n INT); INSERT INTO t VALUES (1, 1), (2, 2)").await;
    // One that never ends by itself, whatever its handlers say to being ended.
    let body = match kind {
        "loop" => around("LOOP ", "SET @a = (SELECT MAX(n) FROM t); ", "END LOOP; ", n),
        "loop-quiet" => around("LOOP ", "SET @a = 1; ", "END LOOP; ", n),
        "loop-handler" => format!("DECLARE CONTINUE HANDLER FOR SQLEXCEPTION, 1317, SQLSTATE '70100' SET @caught = 1; {}", around("LOOP ", "SET @a = (SELECT MAX(n) FROM t); ", "END LOOP; ", n)),
        "loop-label" => format!("a: LOOP {} ITERATE a; END LOOP; ", around("IF 1 THEN ", "ITERATE a; ", "END IF; ", n)),
        _ => String::new(),
    };
    if !body.is_empty() {
        let said = c.run(&format!("CREATE PROCEDURE p() BEGIN {body} END")).await;
        assert_eq!(said, "ok 0");
    }
    if kind == "views" {
        c.run("CREATE VIEW w0 AS SELECT n AS a FROM t").await;
        for i in 1..=n {
            let began = Instant::now();
            let said = c.run(&format!("CREATE VIEW w{i} AS SELECT a + a AS a FROM w{}", i - 1)).await;
            if began.elapsed() > Duration::from_millis(300) || said != "ok 0" {
                println!("view {i}: {said} in {:.1?}", began.elapsed());
            }
        }
    }
    let killer = c.0.killer();
    let began = Instant::now();
    let j = tokio::spawn(async move { c.run(&q).await });
    // From threads of their own: the workers may all be at work.
    let k = std::thread::spawn(move || { std::thread::sleep(Duration::from_secs(3)); killer.kill_query(); Instant::now() });
    let (rt, s2, over) = (tokio::runtime::Handle::current(), s.clone(), Arc::new(std::sync::atomic::AtomicBool::new(false)));
    let o = over.clone();
    let other = std::thread::spawn(move || {
        let mut longest = Duration::ZERO;
        while !o.load(std::sync::atomic::Ordering::Relaxed) {
            let (s, asked) = (s2.clone(), Instant::now());
            let (said, hears) = std::sync::mpsc::channel();
            rt.spawn(async move { let mut c = s.connect(Some("test")).await; c.run("SELECT 1").await; drop(said.send(())) });
            drop(hears.recv_timeout(Duration::from_secs(20)));
            longest = longest.max(asked.elapsed());
            std::thread::sleep(Duration::from_millis(5));
        }
        longest
    });
    let said = tokio::time::timeout(Duration::from_secs(25), j).await;
    let took = began.elapsed();
    over.store(true, std::sync::atomic::Ordering::Relaxed);
    let (killed, longest) = (k.join().unwrap(), other.join().unwrap());
    let said = match said { Ok(s) => s.unwrap().chars().take(80).collect::<String>().replace('\n', " / "), Err(_) => "STILL AT WORK".into() };
    println!("doubles {which}: {took:.2?}{}; another waits up to {longest:.0?}: {said}", if took > Duration::from_secs(3) { format!(", {:.2?} after it was killed", killed.elapsed()) } else { String::new() });
    // One that doesn't end would keep the runtime.
    std::process::exit(0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn child() {
    if let Some(n) = std::env::var("RV_CASE").ok().and_then(|n| n.parse::<usize>().ok()) {
        run(cases().into_iter().nth(n).unwrap()).await;
    }
}

/// The seconds a case may take. Some are long because they are much, and end by themselves; alone in a release build (30 Dec 2026, a
/// machine of 4 vCPU) they took what stands beside them, and up to three times that beside three others.
fn patience(name: &str) -> u32 {
    match name {
        // 229 and 486 s: some 25 statements that each make several texts of up to 64 MB, 2.5 s a statement (MySQL 8.4 takes 4.7 s).
        "CAST(JSON_ARRAY(…) AS CHAR) 60 deep" | "CAST(JSON_ARRAY(…) AS CHAR) 127 deep" => 1_800,
        // 12 and 24 s: a thousand tables are made first.
        "triggers that fire triggers, 1000" | "cascades from table to table, 1000" => 180,
        _ if std::env::var_os("RV_PATIENT").is_some() => 900,
        _ => 60,
    }
}

#[test]
fn every_way() {
    let only = std::env::var("RV_ONLY").ok();
    let list: Vec<(usize, Case)> = cases().into_iter().enumerate().filter(|(_, c)| only.as_ref().is_none_or(|o| c.name.contains(o))).collect();
    println!("{} cases", list.len());
    let next = Mutex::new(list.into_iter());
    let bad = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| loop {
                let Some((n, case)) = next.lock().unwrap().next() else { return };
                let began = Instant::now();
                let out = Command::new("timeout").arg(patience(&case.name).to_string()).arg(std::env::current_exe().unwrap()).args(["--exact", "child", "--nocapture"]).env("RV_CASE", n.to_string()).stdin(Stdio::null()).output().unwrap();
                let said = String::from_utf8_lossy(&out.stdout).into_owned();
                let lines: Vec<&str> = said.lines().filter(|l| l.starts_with("said: ") || l.starts_with("before: ") || l.contains("... before: ")).collect();
                let refused = said.lines().filter(|l| l.starts_with("said: ")).any(|l| l.split(' ').nth(3).is_some_and(|w| w.len() == 4 && w.parse::<u16>().is_ok()) && l.split(' ').nth(4).is_some_and(|w| w != "/"));
                let peak = said.lines().find(|l| l.starts_with("over: ")).unwrap_or("").replace("over: ", "");
                let err = String::from_utf8_lossy(&out.stderr);
                let how = match out.status.code() {
                    Some(0) if case.works && refused => "REFUSED",
                    Some(0) if said.contains(" 1105 ") => "1105",
                    Some(0) => if refused { "an error" } else { "works" },
                    Some(124) => "TOO LONG",
                    _ => "ENDS THE PROCESS",
                };
                println!("#{n} {how}: {} | {} | {peak} | {:.1} s", case.name, lines.iter().map(|l| l.replace("said: ", "")).collect::<Vec<_>>().join(" ; ").chars().take(if how == "works" || how == "an error" { 160 } else { 900 }).collect::<String>(), began.elapsed().as_secs_f64());
                if !matches!(how, "works" | "an error") {
                    bad.lock().unwrap().push(format!("#{n} {how}: {}: {} {}", case.name, out.status, err.lines().filter(|l| !l.is_empty()).take(4).collect::<Vec<_>>().join(" / ").chars().take(300).collect::<String>()));
                }
            });
        }
    });
    let bad = bad.into_inner().unwrap();
    assert!(bad.is_empty(), "{} are wrong:\n{}", bad.len(), bad.join("\n"));
}
