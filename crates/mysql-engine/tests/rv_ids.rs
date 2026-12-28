//! Review rv-engine: ids past 2^53 that are sent as a DOUBLE over the binary protocol, as mysql2 for Node sends each
//! number, beside 8.4.13: which row is found, changed and deleted. (EXECUTE ... USING may be another matter.) The real
//! server's answers are in `rv_ids.txt`; `RV_MYSQL=mysql://root@127.0.0.1:3307` asks it again.
#[path = "compat/ours.rs"]
mod ours;
#[allow(dead_code)]
#[path = "compat/target.rs"]
mod target;

use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Opts, Params, Value};

const IDS: [u64; 12] = [1234567890123456768, 1234567890123456769, 1234567890123456800, 1234567890123456789, 123456789012345680, 123456789012345678, 9007199254740992, 9007199254740993, 7205759403792793600, 7205759403792794000, 9223372036854774784, 9223372036854775807];

async fn told(url: &str) -> Vec<(String, String)> {
    let mut c = Conn::new(Opts::from_url(url).unwrap()).await.unwrap();
    for q in ["DROP DATABASE IF EXISTS rvi", "CREATE DATABASE rvi", "USE rvi"] { c.query_drop(q).await.unwrap(); }
    let mut out = Vec::new();
    for (t, ty, key) in [("b", "BIGINT", "PRIMARY KEY (id)"), ("bn", "BIGINT", "KEY z (x)"), ("u", "BIGINT UNSIGNED", "PRIMARY KEY (id)"), ("un", "BIGINT UNSIGNED", "KEY z (x)"), ("d", "DECIMAL(20,0)", "PRIMARY KEY (id)")] {
        c.query_drop(format!("CREATE TABLE {t} (id {ty}, x INT DEFAULT 0, {key})")).await.unwrap();
        c.query_drop(format!("INSERT INTO {t} (id) VALUES {}", IDS.map(|i| format!("({i})")).join(", "))).await.unwrap();
        if ty.contains("UNSIGNED") { c.query_drop(format!("INSERT INTO {t} (id) VALUES (9223372036854775808), (9223372036854776000), (18446744073709551615)")).await.unwrap(); }
        for w in ["id = ?", "id > ?", "id <= ?", "id IN (?, 5)", "id <=> ?", "id BETWEEN ? AND ?", "NOT id = ?", "id + 0 = ?"] {
            for change in [false, true] {
                let q = if change { format!("DELETE FROM {t} WHERE {w}") } else { format!("SELECT id FROM {t} WHERE {w} ORDER BY id") };
                for n in IDS.into_iter().chain([9223372036854775808, u64::MAX]) {
                    for (kind, v) in [("double", Value::Double(n as f64)), ("text", Value::Bytes(n.to_string().into_bytes())), ("integer", Value::UInt(n))] {
                        // Prepared anew each time.
                        let s = c.prep(&q).await.unwrap();
                        c.query_drop("BEGIN").await.unwrap();
                        let said = match c.exec::<mysql_async::Row, _, _>(&s, Params::Positional(vec![v; w.matches('?').count()])).await {
                            Ok(rows) if !change => rows.into_iter().map(|r| format!("{:?}", r[0])).collect::<Vec<_>>().join(" "),
                            Ok(_) => { let left: Vec<mysql_async::Row> = c.query(format!("SELECT id FROM {t} ORDER BY id")).await.unwrap(); format!("left {}", left.into_iter().map(|r| format!("{:?}", r[0])).collect::<Vec<_>>().join(" ")) }
                            Err(mysql_async::Error::Server(e)) => format!("error {}", e.code),
                            Err(e) => panic!("{e}"),
                        };
                        c.query_drop("ROLLBACK").await.unwrap();
                        c.close(s).await.unwrap();
                        out.push((format!("{q}: {kind} {n}"), said));
                    }
                }
            }
        }
    }
    c.query_drop("DROP DATABASE rvi").await.unwrap();
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn i1_ids_as_doubles() {
    let file = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/rv_ids.txt");
    if let Ok(url) = std::env::var("RV_MYSQL") {
        std::fs::write(file, told(&url).await.iter().map(|(q, a)| format!("{q}\t{a}\n")).collect::<String>()).unwrap();
    }
    let server = ours::Server::start().await;
    let ours = told(&server.url).await;
    let text = std::fs::read_to_string(file).unwrap();
    let theirs: std::collections::HashMap<&str, &str> = text.lines().filter_map(|l| l.split_once('\t')).collect();
    let wrong: Vec<String> = ours.iter().filter(|(q, a)| theirs.get(q.as_str()) != Some(&a.as_str())).map(|(q, a)| format!("{q}\n    MySQL: {}\n    here:  {a}", theirs.get(q.as_str()).unwrap_or(&"(not asked)"))).collect();
    println!("{} questions, {} differ", ours.len(), wrong.len());
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// As in rolld: an engine opens only where the allocator counts.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);
