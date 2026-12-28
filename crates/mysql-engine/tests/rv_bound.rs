//! Review rv-engine: parameters over the binary protocol, as drivers send them (a number as a text, as a DOUBLE or as a
//! BIGINT), beside 8.4.13: which rows they find, what is calculated from them, what they write and which rows stay
//! locked, with a type that changes between two executes of one statement. The real server's answers are in
//! `rv_bound.txt`, which isn't in the repository (3 MB): `RV_MYSQL=mysql://root@127.0.0.1:3307` asks it.
//!
//! `cargo test --profile fleet -p mysql-engine --test rv_bound -- --nocapture`

#[path = "compat/ours.rs"]
mod ours;
#[allow(dead_code)]
#[path = "compat/target.rs"]
mod target;

use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Opts, Params, Value};
use std::fmt::Write;

fn t(s: &str) -> Value {
    Value::Bytes(s.as_bytes().to_vec())
}

/// (mysql2 for Node sends each number as a DOUBLE, PDO and many others send texts, Go and Java a BIGINT.)
fn values() -> Vec<(&'static str, Value)> {
    vec![
        ("int 2", Value::Int(2)), ("text 2", t("2")), ("double 2", Value::Double(2.0)), ("text 02", t("02")), ("text 2abc", t("2abc")), ("double 2.5", Value::Double(2.5)), ("text 2.5", t("2.5")), ("null", Value::NULL),
        ("text 2.0", t("2.0")), ("int big", Value::Int(9007199254740993)), ("text big", t("9007199254740993")), ("double big", Value::Double(9007199254740992.0)), ("text abc", t("abc")), ("int -1", Value::Int(-1)), ("uint max", Value::UInt(u64::MAX)),
        ("text max", t("18446744073709551615")), ("text 1e1", t("1e1")), ("text empty", t("")), ("text blank", t("2 ")), ("text é", t("é")), ("no utf8", Value::Bytes(vec![0x32, 0xff])), ("date", Value::Date(2024, 1, 2, 0, 0, 0, 0)), ("text date", t("2024-01-02")),
        ("int date", Value::Int(20240102)), ("time", Value::Time(false, 0, 0, 0, 2, 0)), ("text 0.1", t("0.1")), ("double 0.1", Value::Double(0.1)), ("text b", t("b")),
    ]
}

const COLUMNS: [&str; 13] = ["i", "u", "b", "d", "f", "v", "w", "dt", "da", "ti", "en", "vb", "l"];

const TABLE: [&str; 2] = [
    "CREATE TABLE t (id INT PRIMARY KEY, i INT, KEY (i), u BIGINT UNSIGNED, KEY (u), b BIGINT, KEY (b), d DECIMAL(20,3), KEY (d), f DOUBLE, KEY (f), v VARCHAR(30), KEY (v), w VARCHAR(30) COLLATE utf8mb4_bin, KEY (w), dt DATETIME, KEY (dt), da DATE, KEY (da), ti TIME, KEY (ti), en ENUM('a','b','2'), KEY (en), vb VARBINARY(30), KEY (vb), l VARCHAR(30) CHARACTER SET latin1, KEY (l))",
    "INSERT INTO t VALUES (1, 1, 1, 1, 1, 1, '1', '1', '2024-01-01', '2024-01-01', '00:00:01', 'a', '1', '1'), (2, 2, 2, 2, 2, 2, '2', '2', '2024-01-02', '2024-01-02', '00:00:02', 'b', '2', '2'), (3, 3, 3, 3, 2.5, 2.5, '02', '02', '2024-01-02 10:00:00', '2024-01-03', '00:02:00', '2', '02', '02'), \
     (4, -1, 18446744073709551615, -1, -1, -1, '2abc', '2abc', '2024-02-29', '2024-02-29', '-00:00:01', 'a', '2abc', '2abc'), (5, 0, 0, 9007199254740993, 9007199254740993, 9007199254740992, 'abc', 'ABC', '1999-12-31', '1999-12-31', '00:00:00', 'a', 'abc', 'é'), \
     (6, 2147483647, 9007199254740992, 9007199254740992, 9007199254740992, 1e15, '9007199254740993', '9007199254740993', '2038-01-19', '2038-01-19', '23:59:59', NULL, '', ''), (7, 20240102, 20240102, 20240102, 0.1, 0.1, '2024-01-02', '20240102', '2024-01-02', '2024-01-02', '20:24:01', 'b', 'é', 'é'), (8, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)",
];

/// A question, and what is read after it before it's rolled back.
fn questions() -> Vec<(String, &'static str)> {
    let mut all = Vec::new();
    for c in COLUMNS {
        for w in [format!("{c} = ?"), format!("{c} > ?"), format!("{c} IN (?, 1)"), format!("{c} <=> ?")] {
            all.push((format!("SELECT id FROM t WHERE {w} ORDER BY id"), ""));
        }
        all.push((format!("UPDATE t SET {c} = ? WHERE id = 1"), "SELECT * FROM t WHERE id = 1"));
        all.push((format!("INSERT INTO t (id, {c}) VALUES (50, ?)"), "SELECT * FROM t WHERE id = 50"));
        all.push((format!("DELETE FROM t WHERE {c} = ?"), "SELECT id FROM t ORDER BY id"));
    }
    for e in ["?", "? + 1", "? + ?", "? * 3", "? / 3", "-?", "i + ?", "b + ?", "d + ?", "d * ?", "f + ?", "v + ?", "? = 2", "? = '2'", "? < '10'", "? = i", "IF(1, ?, 0)", "COALESCE(?, 1)", "COALESCE(NULL, ?)", "CONCAT(?, 'x')", "CAST(? AS SIGNED)", "CAST(? AS DECIMAL(20,3))", "CAST(? AS CHAR)", "GREATEST(?, 3)", "ROUND(?, 1)", "HEX(?)", "LENGTH(?)", "CHARSET(?)", "COLLATION(?)", "JSON_ARRAY(?)", "? IS NULL", "NOT ?", "? AND 1", "(SELECT ?)", "DATE(?)", "? + INTERVAL 1 DAY", "MOD(?, 2)", "? DIV 1", "? | 0"] {
        all.push((format!("SELECT {e} AS a FROM t WHERE id = 5"), ""));
    }
    for q in ["SELECT SUM(d + ?), SUM(b * ?), AVG(?), MAX(?) FROM t WHERE id < 4", "SELECT id FROM t WHERE i + ? = 4 ORDER BY id", "SELECT id FROM t WHERE i = ? + 0 ORDER BY id", "SELECT id FROM t WHERE b = ? + 0 ORDER BY id", "SELECT id FROM t WHERE i BETWEEN ? AND ? ORDER BY id", "SELECT id FROM t WHERE (i, v) = (?, ?) ORDER BY id",
        "SELECT id FROM t WHERE v LIKE ? ORDER BY id", "SELECT id FROM t WHERE i = (SELECT ?) ORDER BY id", "SELECT * FROM (SELECT ? AS a) x WHERE a = 2", "SELECT id FROM t ORDER BY i = ? DESC, id", "SELECT id FROM t WHERE ? ORDER BY id", "SELECT v FROM t WHERE id = 1 UNION SELECT ?", "SELECT id FROM t ORDER BY id LIMIT ?", "SELECT id FROM t WHERE CONCAT(v, '') = ? ORDER BY id"] {
        all.push((q.into(), ""));
    }
    for q in ["UPDATE t SET i = i + ? WHERE id = 2", "UPDATE t SET d = d + ? WHERE id = 5", "UPDATE t SET b = b + ? WHERE id = 5", "UPDATE t SET v = ? + 1 WHERE id = 2", "UPDATE t SET i = IF(i = ?, 50, i)", "INSERT INTO t (id, i) VALUES (2, 1) ON DUPLICATE KEY UPDATE i = i + ?", "INSERT INTO t (id, v, i) SELECT id + 100, ?, i FROM t WHERE v = ?"] {
        all.push((q.into(), "SELECT * FROM t ORDER BY id"));
    }
    // Lists and their opposite, where rows go or stay: a value beside one of another type.
    for c in ["i", "b", "d", "v", "w", "dt", "da", "ti", "en"] {
        for w in [format!("{c} IN (?, 1)"), format!("{c} NOT IN (?, 1)"), format!("{c} <> ?"), format!("NOT ({c} <=> ?)")] {
            all.push((format!("DELETE FROM t WHERE {w}"), "SELECT id FROM t ORDER BY id"));
        }
        all.push((format!("SELECT id FROM t WHERE {c} NOT IN (?, 1) ORDER BY id"), ""));
    }
    // What nobody else may have: another connection takes the rest.
    for w in ["i = ?", "v = ?", "id = ?", "b = ?", "dt = ?", "l = ?"] {
        all.push((format!("SELECT id FROM t WHERE {w} FOR UPDATE"), "OTHER"));
        all.push((format!("UPDATE t SET da = NULL WHERE {w}"), "OTHER"));
    }
    all
}

async fn rows(r: Result<mysql_async::QueryResult<'_, '_, mysql_async::BinaryProtocol>, mysql_async::Error>) -> String {
    let mut r = match r {
        Ok(r) => r,
        Err(e) => return refused(&e),
    };
    let mut out = String::new();
    loop {
        match r.next().await {
            Ok(Some(row)) => {
                let cells: Vec<String> = row.unwrap().iter().map(|v| match v {
                    Value::Bytes(b) => std::str::from_utf8(b).map_or_else(|_| format!("{b:x?}"), |s| format!("{s:?}")),
                    v => format!("{v:?}"),
                }).collect();
                write!(out, "({}) ", cells.join(", ")).unwrap();
            }
            Ok(None) => break,
            Err(e) => return refused(&e),
        }
    }
    write!(out, "ok {}, {} warnings", r.affected_rows(), r.warnings()).unwrap();
    out
}

fn refused(e: &mysql_async::Error) -> String {
    match e {
        mysql_async::Error::Server(e) => format!("error {}", e.code),
        // The connection is gone: that's never an answer.
        e => panic!("{e}"),
    }
}

/// The two servers' schemas are made anew: `rvb` is ours alone.
async fn told(url: &str) -> Vec<(String, String)> {
    let connect = || async { Conn::new(Opts::from_url(url).unwrap()).await.unwrap() };
    let (mut c, mut other) = (connect().await, connect().await);
    for q in ["DROP DATABASE IF EXISTS rvb", "CREATE DATABASE rvb", "USE rvb"].into_iter().chain(TABLE) {
        c.query_drop(q).await.unwrap();
    }
    other.query_drop("USE rvb").await.unwrap();
    let mut out = Vec::new();
    // `fresh`: prepared anew for each value, as by an application that always sends the same type. (utf8mb4 too.)
    for names in ["fresh", "utf8mb4", "latin1"] {
        c.query_drop(format!("SET NAMES {}", if names == "fresh" { "utf8mb4" } else { names })).await.unwrap();
        for (q, after) in questions() {
            // Another character set matters to texts alone.
            if names == "latin1" && !["v ", "l ", "CONCAT", "CHARSET", "COLLATION", "HEX", "LENGTH"].iter().any(|w| q.contains(w)) {
                continue;
            }
            let marks = q.matches('?').count();
            let mut s = match c.prep(&q).await {
                Ok(s) => s,
                Err(e) => { out.push((format!("{names}: {q}"), refused(&e))); continue }
            };
            // There and back: each comes after two others.
            let mut values = values();
            if names != "fresh" {
                values.extend(values.clone().into_iter().rev().skip(1));
            }
            for (n, (name, v)) in values.into_iter().enumerate() {
                if names == "fresh" && n > 0 {
                    c.close(s).await.unwrap();
                    s = c.prep(&q).await.unwrap();
                }
                c.query_drop("BEGIN").await.unwrap();
                let mut said = rows(c.exec_iter(&s, Params::Positional(vec![v; marks])).await).await;
                if after == "OTHER" {
                    other.query_drop("BEGIN").await.unwrap();
                    let free: Vec<i64> = other.query("SELECT id FROM t FORCE INDEX (PRIMARY) ORDER BY id FOR UPDATE SKIP LOCKED").await.unwrap();
                    other.query_drop("ROLLBACK").await.unwrap();
                    write!(said, "; free: {free:?}").unwrap();
                } else if !after.is_empty() {
                    let left = rows(c.exec_iter(after, ()).await).await;
                    write!(said, "; {left}").unwrap();
                }
                c.query_drop("ROLLBACK").await.unwrap();
                out.push((format!("{names}: {q}: {n} {name}"), said));
            }
            c.close(s).await.unwrap();
        }
    }
    c.query_drop("DROP DATABASE rvb").await.unwrap();
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn p1_parameters_as_drivers_send_them() {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/rv_bound.txt");
    if let Ok(url) = std::env::var("RV_MYSQL") {
        let theirs = told(&url).await;
        std::fs::write(file, theirs.iter().map(|(q, a)| format!("{q}\t{a}\n")).collect::<String>()).unwrap();
        println!("{} answers of the real server", theirs.len());
    }
    let server = ours::Server::start().await;
    let ours = told(&server.url).await;
    let text = std::fs::read_to_string(file).unwrap();
    let theirs: std::collections::HashMap<&str, &str> = text.lines().filter_map(|l| l.split_once('\t')).collect();
    let (mut same, mut warned, mut wrong) = (0, 0, Vec::new());
    // (Each answer ends with `, <n> warnings`, and so does what is read after it.)
    let bare = |a: &str| a.split("; ").map(|p| p.strip_suffix(" warnings").and_then(|p| p.rsplit_once(", ")).map_or(p, |(p, _)| p)).collect::<Vec<_>>().join("; ");
    for (q, a) in &ours {
        match theirs.get(q.as_str()) {
            Some(b) if b == a => same += 1,
            Some(b) if bare(b) == bare(a) => warned += 1,
            b => wrong.push(format!("{q}\n    MySQL: {}\n    here:  {a}", b.unwrap_or(&"(not asked)"))),
        }
    }
    println!("of those prepared anew {} differ", wrong.iter().filter(|w| w.starts_with("fresh")).count());
    println!("{} questions: {same} the same, {warned} but for warnings, {} differ", ours.len(), wrong.len());
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// As in rolld: an engine opens only where the allocator counts.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);
