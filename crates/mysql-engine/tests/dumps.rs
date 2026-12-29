//! Dumps that other servers' own tools made (`dumps/*.sql`, by `dumps/generate.sh`), loaded as the
//! `mysql` client loads them, and what is there then: every definition and every row, as the real MySQL
//! 8.4.13 has it after the same dump (`dumps/*.txt`).
//!
//! `ROLL_DUMPS=record ROLL_DUMPS_URL=mysql://root@127.0.0.1:3307` writes the answers from the real server;
//! `ROLL_DUMPS=ours` those of MariaDB's dump, which MySQL itself doesn't take whole: read them.
//! The other way round, our dumps in the real server, is `dumps/out.sh`.

#[path = "compat/ours.rs"]
mod ours;
#[path = "compat/target.rs"]
mod target;

use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Opts};
use std::fmt::Write;
use std::path::{Path, PathBuf};

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/dumps")
}

/// The statements of a dump with the line each begins on, as the client finds them: `DELIMITER` is its
/// own command, and a delimiter in quotes or a comment is none.
fn statements(dump: &[u8]) -> Vec<(usize, Vec<u8>)> {
    let (mut out, mut now, mut line, mut begun) = (Vec::new(), Vec::new(), 1, 1);
    let mut delimiter = b";".to_vec();
    let mut at = 0;
    while at < dump.len() {
        let rest = &dump[at..];
        let blank = now.iter().all(|b: &u8| b.is_ascii_whitespace());
        if blank {
            now.clear();
            begun = line;
        }
        let start = at == 0 || dump[at - 1] == b'\n';
        let end = rest.iter().position(|b| *b == b'\n').map_or(rest.len(), |n| n + 1);
        if start && blank && rest.starts_with(b"DELIMITER ") {
            delimiter = rest[10..end].trim_ascii().to_vec();
            (at, line) = (at + end, line + 1);
            continue;
        }
        let taken = match rest[0] {
            q @ (b'\'' | b'"' | b'`') => {
                let mut n = 1;
                while n < rest.len() && rest[n] != q {
                    n += 1 + (rest[n] == b'\\' && q != b'`') as usize;
                }
                n + 1
            }
            b'-' if rest.starts_with(b"-- ") || rest.starts_with(b"--\n") => {
                (at, line) = (at + end, line + 1);
                continue;
            }
            b'/' if rest.starts_with(b"/*") => rest.windows(2).position(|w| w == b"*/").map_or(rest.len(), |n| n + 2),
            _ if rest.starts_with(&delimiter) => {
                if !blank {
                    out.push((begun, std::mem::take(&mut now)));
                }
                at += delimiter.len();
                continue;
            }
            _ => 1,
        };
        let taken = taken.min(rest.len());
        now.extend_from_slice(&rest[..taken]);
        line += rest[..taken].iter().filter(|b| **b == b'\n').count();
        at += taken;
    }
    if !now.trim_ascii().is_empty() {
        out.push((begun, now));
    }
    out
}

/// A dump of mydumper's, whose files stand one after the other in it, as myloader loads them: tables (views
/// are tables too at first), rows, what a table's triggers need to be there, and views in the end. A
/// statement ends with `;` at a line's end.
fn mydumpers(dump: &[u8]) -> Vec<(usize, Vec<u8>)> {
    let lines: Vec<&[u8]> = dump.split_inclusive(|b| *b == b'\n').collect();
    let begins: Vec<usize> = (0..lines.len()).filter(|n| lines[*n].starts_with(b"-- file: ")).collect();
    let name = |n: usize| std::str::from_utf8(&lines[n][9..]).unwrap().trim_end().to_string();
    let rank = |n: &usize| match name(*n) {
        f if f.ends_with("-schema-create.sql") => 0,
        f if f.ends_with("-schema.sql") => 1,
        f if f.ends_with("-schema-view.sql") => 3,
        f if f.ends_with("-schema-triggers.sql") => 4,
        f if f.ends_with("-schema-post.sql") => 5,
        _ => 2,
    };
    let mut files: Vec<(usize, usize)> = begins.iter().enumerate().map(|(i, n)| (*n, begins.get(i + 1).copied().unwrap_or(lines.len()))).collect();
    files.sort_by_key(|(n, _)| rank(n));
    let mut out = Vec::new();
    for (first, end) in files {
        // Each is loaded by itself, into the database its name begins with.
        if rank(&first) > 0 {
            out.push((first + 1, b"USE shop".to_vec()));
        }
        let (mut now, mut begun) = (Vec::new(), first + 2);
        for (n, l) in lines.iter().enumerate().take(end).skip(first + 1) {
            if now.is_empty() {
                begun = n + 1;
            }
            now.extend_from_slice(l);
            if l.trim_ascii_end().ends_with(b";") && !l.ends_with(b"; \n") {
                let text = now.trim_ascii_end();
                out.push((begun, text[..text.len() - 1].to_vec()));
                now.clear();
            }
        }
    }
    out
}

const TABLES: [&str; 6] = ["customers", "orders", "legacy", "we``ird \"t\"", "log", "empty_one"];

fn questions() -> Vec<String> {
    let mut q: Vec<String> = vec!["SHOW CREATE DATABASE shop".into(), "SHOW FULL TABLES".into()];
    q.extend(TABLES.iter().map(|t| format!("SHOW CREATE TABLE `{t}`")));
    q.extend(["totals", "a_top", "people"].map(|v| format!("SHOW CREATE VIEW {v}")));
    q.extend(["orders_bi", "orders_ai"].map(|t| format!("SHOW CREATE TRIGGER {t}")));
    q.extend(["PROCEDURE total_of", "FUNCTION with_vat", "EVENT nightly"].map(|r| format!("SHOW CREATE {r}")));
    q.extend(TABLES.iter().map(|t| format!("SELECT * FROM `{t}`")));
    q.extend([
        "SELECT id, HEX(name), HEX(bio), MD5(photo), LENGTH(photo), HEX(bits), HEX(raw), HEX(key16), ratio, small FROM customers ORDER BY id",
        "SELECT id, HEX(note), JSON_TYPE(data), data->'$.a[3]' FROM orders ORDER BY id",
        "SELECT code, HEX(what) FROM legacy ORDER BY at",
        "SELECT * FROM totals ORDER BY id",
        "SELECT * FROM a_top ORDER BY name",
        "SELECT * FROM people ORDER BY id",
        "SELECT with_vat(10)",
        "CALL total_of(1, @sum)",
        "SELECT @sum",
        "INSERT INTO orders (customer, net) VALUES (7, -5)",
        "SELECT id, net, gross, cents FROM orders WHERE id > 1005",
        "SELECT * FROM log",
        "INSERT INTO customers (name) VALUES ('next')",
        "INSERT INTO people (id, name) VALUES (50, 'Bob')",
        "INSERT INTO orders (customer, net) VALUES (12345, 1)",
        "DELETE FROM customers WHERE id = 1",
        "SELECT COUNT(*) FROM orders",
        "SELECT index_name, seq_in_index, column_name, sub_part, index_type FROM information_schema.statistics WHERE table_schema = 'shop' ORDER BY table_name, index_name, seq_in_index",
    ].map(String::from));
    q
}

/// Load a dump into an empty server and ask what is there.
async fn load(url: &str, name: &str) -> String {
    target::reset(url).await.expect("an empty server");
    let dump = std::fs::read(dir().join(format!("{name}.sql"))).unwrap();
    let mut out = String::from("What was refused:\n");
    let mut c = Conn::new(Opts::from_url(url).unwrap()).await.unwrap();
    if !dump.windows(3).any(|w| w == b"USE") {
        // One made without --databases is loaded into a database that is there.
        c.query_drop("CREATE DATABASE shop DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci").await.unwrap();
        c.query_drop("USE shop").await.unwrap();
    }
    for (line, s) in if name == "mydumper" { mydumpers(&dump) } else { statements(&dump) } {
        if let Err(e) = c.query_drop(&s[..]).await {
            let begins: String = String::from_utf8_lossy(&s).chars().take(100).collect();
            let _ = writeln!(out, "  line {line}: {e}\n    {}", begins.replace('\n', " "));
        }
    }
    c.disconnect().await.unwrap();
    out + &answers(url).await
}

async fn answers(url: &str) -> String {
    let mut out = String::new();
    let mut s = target::connect(url, "shop").await.expect("the database is there");
    for q in questions() {
        let r = s.run(&q, &["created".into()], q.contains("ORDER BY"), false).await;
        let _ = write!(out, "{q}\n{}", r.text);
    }
    s.leave().await;
    out
}

/// What is in a server that somebody else filled: `out.sh`'s two sides.
#[tokio::test]
async fn answers_of_a_server() {
    let Ok(to) = std::env::var("ROLL_DUMPS_TO") else { return };
    std::fs::write(to, answers(&std::env::var("ROLL_DUMPS_URL").expect("ROLL_DUMPS_URL")).await).unwrap();
}

/// The connection goes in the middle of a load. What the client was told is there is there, the statement it
/// was at is there whole or not at all, and the same dump once more gives what it gives at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_load_that_broke_off_is_begun_again() {
    let name = "mysqldump-8.0";
    let server = ours::Server::with([("root", "root", false)]).await;
    let dump = std::fs::read(dir().join(format!("{name}.sql"))).unwrap();
    let all = statements(&dump);
    let at = all.iter().position(|(_, s)| s.starts_with(b"INSERT INTO `orders`")).unwrap();
    let mut c = Conn::new(Opts::from_url(&server.url).unwrap()).await.unwrap();
    for (_, s) in &all[..at] {
        c.query_drop(&s[..]).await.unwrap();
    }
    let id: u32 = c.query_first("SELECT CONNECTION_ID()").await.unwrap().unwrap();
    let mut other = Conn::new(Opts::from_url(&server.url).unwrap()).await.unwrap();
    let (_, killed) = tokio::join!(c.query_drop(&all[at].1[..]), other.query_drop(format!("KILL {id}")));
    killed.unwrap();
    let customers: u64 = other.query_first("SELECT COUNT(*) FROM shop.customers").await.unwrap().unwrap();
    let orders: u64 = other.query_first("SELECT COUNT(*) FROM shop.orders").await.unwrap().unwrap();
    assert!(customers == 3 && (orders == 0 || orders == 3), "{customers} customers and {orders} orders");
    // Its LOCK TABLES went with it.
    other.query_drop("DELETE FROM shop.orders").await.unwrap();
    other.disconnect().await.unwrap();
    let again = load(&server.url, name).await;
    assert!(again == std::fs::read_to_string(dir().join(format!("{name}.txt"))).unwrap());
}

async fn check(name: &str) {
    let expected = dir().join(format!("{name}.txt"));
    let mode = std::env::var("ROLL_DUMPS").unwrap_or_default();
    let mariadbs = name.starts_with("maria");
    if mode == "record" && !mariadbs {
        let url = std::env::var("ROLL_DUMPS_URL").expect("ROLL_DUMPS_URL");
        // The dumps' definer, whom an empty server may not know.
        let mut c = Conn::new(Opts::from_url(&url).unwrap()).await.unwrap();
        c.query_drop("CREATE USER IF NOT EXISTS 'root'@'%'").await.unwrap();
        c.query_drop("GRANT ALL ON *.* TO 'root'@'%' WITH GRANT OPTION").await.unwrap();
        c.disconnect().await.unwrap();
        // Every engine is one here, and the reference's user is of another host.
        std::fs::write(expected, load(&url, name).await.replace("ENGINE=MyISAM", "ENGINE=InnoDB").replace("root`@`localhost", "root`@`%")).unwrap();
        return;
    }
    let server = ours::Server::with([("root", "root", false)]).await;
    let is = load(&server.url, name).await;
    if mode == "ours" && mariadbs {
        std::fs::write(expected, is).unwrap();
        return;
    }
    let was = std::fs::read_to_string(expected).unwrap_or_default();
    let without = |a: &str, b: &str, sign: &str| -> String {
        let there: std::collections::HashSet<&str> = b.lines().collect();
        a.lines().filter(|l| !there.contains(l)).take(12).map(|l| format!("{sign} {l}\n")).collect()
    };
    let wrong = without(&was, &is, "-") + &without(&is, &was, "+");
    assert!(was == is, "{name}: MySQL's lines (-) and ours (+)\n{wrong}({} and {} lines)", was.lines().count(), is.lines().count());
}

macro_rules! dumps {
    ($($test:ident $name:literal)*) => { $(#[tokio::test(flavor = "multi_thread")] async fn $test() { check($name).await })* };
}

dumps! {
    mysqldump_57 "mysqldump-5.7"
    mysqldump_80 "mysqldump-8.0"
    mysqldump_80_one_by_one "mysqldump-8.0-one-by-one"
    mysqldump_84 "mysqldump-8.4"
    mysqldump_84_as_ansi "mysqldump-8.4-compat"
    mariadb_dump "mariadb-dump-11.4"
    phpmyadmin "phpmyadmin"
    mydumper "mydumper"
}
