//! INSERTs of thousands of rows of literals, which go in some at a time: each is the one statement it is with
//! the real MySQL 8.4.13, whose answers are in `listed.txt`.
//!
//! `ROLL_LISTED=record ROLL_LISTED_URL=mysql://root@127.0.0.1:3307` writes them.

#[path = "compat/ours.rs"]
mod ours;
#[path = "compat/target.rs"]
#[allow(dead_code)]
mod target;

use futures::StreamExt;
use std::fmt::Write;

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

/// Several times what is read at once.
const ROWS: usize = 2_500;

/// `INSERT … VALUES` with the rows that `row` makes of their numbers, from 1 on.
fn insert(into: &str, row: impl Fn(usize) -> String) -> String {
    let rows: Vec<String> = (1..=ROWS).map(row).collect();
    // (The blanks make the text long with fewer rows.)
    let sql = format!("{into} VALUES {}", rows.join(&format!(",{}", " ".repeat(36))));
    assert!(sql.len() > 70 << 10, "too short to go in some at a time: {} bytes", sql.len());
    sql
}

const FLAGS: &str = "CREATE TABLE f (id INT AUTO_INCREMENT PRIMARY KEY, a TINYINT NOT NULL, b INT DEFAULT 7, UNIQUE KEY b (b))";
const WHAT: &str = "SELECT COUNT(*), MIN(id), MAX(id), SUM(a), SUM(b), COUNT(b) FROM f";
const SAID: &str = "SELECT ROW_COUNT(), LAST_INSERT_ID()";

/// What each is about, and its statements.
fn cases() -> Vec<(&'static str, Vec<String>)> {
    let s = |l: &[&str]| -> Vec<String> { l.iter().map(|s| s.to_string()).collect() };
    let around = |before: &[&str], sql: String, after: &[&str]| -> Vec<String> { [s(before), vec![sql], s(after)].concat() };
    let plain = |n: usize| format!("({n},{},{n})", n % 2);
    let but = |at: usize, other: &'static str| move |n: usize| if n == at { other.to_string() } else { format!("({n},{},{n})", n % 2) };
    let lax = "SET sql_mode = '', max_error_count = 5";
    let all = "SELECT id, HEX(v), HEX(t), n, d, r, HEX(bits) FROM k WHERE id <= 14 OR id > 2498 ORDER BY id";
    vec![
        ("every kind of literal", around(
            &["SET max_error_count = 5", "CREATE TABLE k (id INT PRIMARY KEY, v VARBINARY(20), t VARCHAR(20), n INT DEFAULT 7, d DECIMAL(9,2), r DOUBLE, bits BIT(8))"],
            insert("INSERT INTO k", |n| match n % 14 {
                0 => format!("({n}, _binary 'a\\0b\\\\c\\'d', _utf8mb4 'é', -5, -2.50, -1.5e3, b'101')"),
                1 => format!("({n}, 0x4142, 'a' 'b', +5, +2.5, 1e2, x'41')"),
                2 => format!("({n}, x'4142', _latin1 'e', DEFAULT, 1, .5, 0b11)"),
                3 => format!("({n}, NULL, NULL, NULL, NULL, NULL, NULL)"),
                4 => format!("({n}, '', '', TRUE, FALSE, TRUE, FALSE)"),
                5 => format!("( {n} , 'it''s' /* a note */ , 'x),(y' , 0 , '3.14' , '1e1' , 'A' )"),
                6 => format!("({n}, _binary 0x00ff, _binary x'41', -0, 0.005, -0.0, _binary b'1')"),
                _ => format!("({n}, 'v{n}', 't{n}', {n}, {n}.25, {n}.5, 1)"),
            }),
            &["SELECT ROW_COUNT()", all, "SELECT COUNT(*), SUM(n), SUM(d), SUM(r), SUM(bits + 0), SUM(CRC32(v)), SUM(CRC32(t)) FROM k"],
        )),
        ("numbers by AUTO_INCREMENT", around(&[FLAGS, "INSERT INTO f (a) VALUES (0)"], insert("INSERT INTO f (a, b)", |n| format!("(1,{})", n + 7)), &[SAID, WHAT, "INSERT INTO f (a, b) VALUES (1, NULL)", SAID])),
        ("some numbers given", around(
            &[FLAGS],
            insert("INSERT INTO f", |n| match n { 1_600 => "(50000,1,1600)".into(), 5 => "(0,1,5)".into(), 9 => "(DEFAULT,1,9)".into(), _ => format!("(NULL,1,{n})") }),
            &[SAID, WHAT, "SELECT id, b FROM f WHERE b IN (5, 9, 1599, 1600, 1601, 2500)"],
        )),
        ("all numbers given", around(&[FLAGS], insert("INSERT INTO f", plain), &[SAID, WHAT, "INSERT INTO f (a, b) VALUES (1, NULL)", SAID])),
        ("warnings say their row", around(
            &[FLAGS, lax],
            insert("INSERT INTO f", |n| match n { 3 => "(3,300,3)".into(), 1_600 => "(1600,'1x',1600)".into(), 2_499 => "(2499,-900,'y')".into(), 2_500 => "(2500,NULL,NULL)".into(), _ => plain(n) }),
            &["SELECT * FROM f WHERE id IN (3, 1600, 2499, 2500)", WHAT],
        )),
        ("more warnings than are kept", around(&[FLAGS, lax], insert("INSERT INTO f", |n| format!("({n},999,{n})")), &[WHAT])),
        ("a bad value late", around(&[FLAGS], insert("INSERT INTO f", but(1_600, "(1600,300,1600)")), &[WHAT, SAID])),
        ("a bad value early, a wrong number of values late", around(&[FLAGS], insert("INSERT INTO f", |n| match n { 2 => "(2,300,2)".into(), 2_200 => "(1,2)".into(), _ => plain(n) }), &[WHAT])),
        ("a duplicate early, a wrong number of values late", around(&[FLAGS], insert("INSERT INTO f", |n| match n { 2 => "(1,0,2)".into(), 2_200 => "(1,2,3,4)".into(), _ => plain(n) }), &[WHAT])),
        ("two wrong numbers of values", around(&[FLAGS], insert("INSERT INTO f", |n| match n { 2_100 => "(1,2,3,4)".into(), 2_200 => "(1)".into(), _ => plain(n) }), &[WHAT])),
        ("a wrong number of values in all", around(&[FLAGS], insert("INSERT INTO f", |n| format!("({n},1)")), &[WHAT])),
        ("a table and a column that aren't there", vec![FLAGS.into(), insert("INSERT INTO nothing", plain), insert("INSERT INTO f (id, a, z)", plain), WHAT.into()]),
        ("a syntax error in the last row", around(&[FLAGS], insert("INSERT INTO f", but(ROWS, "(1,2,)")), &[WHAT])),
        ("a duplicate late", around(&[FLAGS], insert("INSERT INTO f", but(1_600, "(1600,1,1500)")), &[WHAT, "INSERT INTO f (a) VALUES (1)", "SELECT LAST_INSERT_ID()"])),
        ("IGNORE", around(
            &[FLAGS, "INSERT INTO f VALUES (30, 1, 30), (1600, 1, 1600)", "SET max_error_count = 3"],
            insert("INSERT IGNORE INTO f", |n| match n { 1_900 => "(1900,300,1900)".into(), _ => plain(n) }),
            &[SAID, WHAT],
        )),
        ("IGNORE with numbers by AUTO_INCREMENT", around(
            &[FLAGS, "INSERT INTO f VALUES (1, 1, 100), (2, 1, 800), (3, 1, 2100)"],
            insert("INSERT IGNORE INTO f (a, b)", |n| format!("(1,{n})")),
            &[SAID, WHAT, "SELECT id, b FROM f WHERE b IN (99, 100, 101, 799, 800, 801, 2099, 2100, 2101, 2500) ORDER BY b"],
        )),
        ("REPLACE", around(&[FLAGS, "INSERT INTO f VALUES (30, 1, 40), (1600, 1, 1900)"], insert("REPLACE INTO f", plain), &[SAID, WHAT])),
        ("ON DUPLICATE KEY UPDATE", around(
            &[FLAGS, "INSERT INTO f VALUES (30, 1, 30), (1600, 1, 1600), (1601, 1, 1601)"],
            insert("INSERT INTO f", |n| match n { 1_601 => "(1601,1,1601)".into(), _ => plain(n) }) + " ON DUPLICATE KEY UPDATE a = a + VALUES(a) + 1",
            &[SAID, "SELECT * FROM f WHERE id IN (29, 30, 1599, 1600, 1601)", WHAT],
        )),
        ("ON DUPLICATE KEY UPDATE with a name for the new row", around(
            &[FLAGS, "INSERT INTO f VALUES (30, 1, 30), (1600, 1, 1600)"],
            insert("INSERT INTO f", plain) + " AS new ON DUPLICATE KEY UPDATE a = new.a + 5, b = new.b + (SELECT 100000)",
            &[SAID, "SELECT * FROM f WHERE id IN (30, 1600)", WHAT],
        )),
        ("a trigger", around(
            &[FLAGS, "CREATE TABLE log (n INT)", "CREATE TRIGGER t BEFORE INSERT ON f FOR EACH ROW BEGIN IF NEW.id % 1000 = 0 THEN INSERT INTO log VALUES (NEW.id); END IF; SET NEW.a = NEW.a + 1; END"],
            insert("INSERT INTO f", plain),
            &[SAID, WHAT, "SELECT COUNT(*), SUM(n) FROM log"],
        )),
        ("a trigger refuses a late row", around(
            &[FLAGS, "CREATE TABLE log (n INT)", "CREATE TRIGGER t BEFORE INSERT ON f FOR EACH ROW BEGIN INSERT INTO log VALUES (NEW.id); IF NEW.id = 1600 THEN SIGNAL SQLSTATE '45000' SET MESSAGE_TEXT = 'not this one'; END IF; END"],
            insert("INSERT INTO f", plain),
            &[WHAT, "SELECT COUNT(*) FROM log"],
        )),
        ("a parent that is missing late", around(
            &["CREATE TABLE p (id INT PRIMARY KEY)", "INSERT INTO p VALUES (0), (1)", "CREATE TABLE c (id INT PRIMARY KEY, p INT, n INT, CONSTRAINT of_p FOREIGN KEY (p) REFERENCES p (id))"],
            insert("INSERT INTO c", but(1_600, "(1600,2,0)")),
            &["SELECT COUNT(*) FROM c"],
        )),
        ("in a transaction", around(
            &[FLAGS, "SET autocommit = 0", "INSERT INTO f VALUES (70000, 1, -1)", "SAVEPOINT s"],
            insert("INSERT INTO f", but(1_600, "(1600,300,1600)")),
            &[WHAT, "ROLLBACK TO s", "COMMIT", WHAT],
        )),
        ("rows of which each is read alone", around(
            &["CREATE TABLE long_ones (id INT PRIMARY KEY, n INT NOT NULL, t MEDIUMTEXT)", lax],
            format!("INSERT INTO long_ones VALUES (1,NULL,'{0}'),(2,2,'{0}'),(3,NULL,'{0}')", "x".repeat(40_000)),
            &["SELECT id, n, LENGTH(t) FROM long_ones"],
        )),
        ("a backslash that is one", around(
            &["CREATE TABLE k (id INT PRIMARY KEY, t VARCHAR(20))", "SET sql_mode = 'NO_BACKSLASH_ESCAPES,ANSI_QUOTES'"],
            insert("INSERT INTO k", |n| format!("({n},'a\\')")),
            &["SELECT COUNT(*), MIN(t), MAX(t) FROM k"],
        )),
        ("a statement after it", around(&[FLAGS], insert("INSERT INTO f", plain) + "; SELECT COUNT(*) FROM f", &[])),
        ("a value that is computed among them", around(&[FLAGS], insert("INSERT INTO f", but(2_200, "(2200,1+1,2200)")), &[SAID, WHAT])),
    ]
}

async fn answers(url: &str) -> String {
    // Each in a database of its own, some side by side.
    let each = futures::stream::iter(cases().into_iter().enumerate()).map(|(n, (what, statements))| async move {
        let database = format!("listed_{n}");
        target::execute(url, &format!("DROP DATABASE IF EXISTS {database}")).await.unwrap();
        target::execute(url, &format!("CREATE DATABASE {database}")).await.unwrap();
        let mut c = target::connect(url, &database).await.unwrap();
        let mut out = format!("== {what}\n");
        for sql in statements {
            let reply = c.run(&sql, &[], true, false).await;
            let _ = writeln!(out, "> {}{}\n{}", sql.chars().take(110).collect::<String>(), if sql.len() > 110 { " …" } else { "" }, reply.text.trim_end());
        }
        c.leave().await;
        out
    });
    each.buffered(4).collect::<Vec<String>>().await.concat()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_insert_is_one_statement() {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/listed.txt");
    if std::env::var("ROLL_LISTED").is_ok_and(|m| m == "record") {
        std::fs::write(file, answers(&std::env::var("ROLL_LISTED_URL").expect("ROLL_LISTED_URL")).await).unwrap();
        return;
    }
    let server = ours::Server::start().await;
    let is = answers(&server.url).await;
    let was = std::fs::read_to_string(file).unwrap_or_default();
    // Case by case: a difference says which it is.
    let wrong: Vec<String> = was.split("== ").zip(is.split("== ")).filter(|(a, b)| a != b).map(|(a, b)| format!("MySQL: {a}\nours: {b}")).collect();
    assert!(wrong.is_empty() && was.len() == is.len(), "{} cases are other ones:\n{}", wrong.len(), wrong.join("\n"));
}
