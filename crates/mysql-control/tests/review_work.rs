//! rv-wire: working time as a customer's usage has it.

mod common;

use common::{Node, Shared};
use mysql_async::prelude::Queryable;
use serde_json::Value;
use std::time::{Duration, Instant};

/// User and system time of this process in ms.
fn cpu() -> i64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
    let of: Vec<&str> = stat.rsplit_once(')').unwrap().1.split_whitespace().collect();
    (of[11].parse::<i64>().unwrap() + of[12].parse::<i64>().unwrap()) * 10
}

async fn work(n: &Node, id: &str) -> i64 {
    n.mysql.control.usage.flush().await;
    n.ok("GET", &format!("/v1/mysql/databases/{id}/usage"), Value::Null).await["work_ms"].as_i64().unwrap()
}

const FOREVER: &str = "SELECT COUNT(*) FROM s a JOIN s b JOIN s c JOIN s d WHERE a.n + b.n + c.n + d.n = -1";

async fn tables(n: &Node, url: &str) {
    let mut c = n.connect(url).await.unwrap();
    let numbers = |n: usize| (1..=n).map(|n| format!("({n})")).collect::<Vec<_>>().join(", ");
    for sql in ["CREATE TABLE s (n INT PRIMARY KEY)", &format!("INSERT INTO s VALUES {}", numbers(300))] {
        c.query_drop(sql).await.unwrap();
    }
}

/// Of a database whose clients compute in every way, about what the process used is counted, never more; and of another one
/// whose clients only wait, next to nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_is_counted_is_what_was_used_and_whose_it_was() {
    let shared = Shared::new("rv_work");
    let n = shared.node("test", None).await;
    let ((busy, url), (waits, other)) = (n.create("busy").await, n.create("waits").await);
    tables(&n, &url).await;
    let mut still = vec![];
    for _ in 0..20 {
        let mut c = n.connect(&other).await.unwrap();
        still.push(tokio::spawn(async move { c.query_drop("SELECT SLEEP(12)").await.unwrap() }));
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let calls = format!("SELECT SUM(LENGTH({}CONCAT(n, '\\''){})) FROM s WHERE n <= 6", "QUOTE(".repeat(19), ")".repeat(19));
    let sort = "SELECT COUNT(*) FROM (SELECT a.n + b.n * 1000 AS k FROM s a JOIN s b WHERE b.n <= 60 ORDER BY REVERSE(CONCAT('x', a.n * 7919 % 1000, b.n)) LIMIT 100000) t";
    let mut all = vec![];
    for (name, sql, how) in [("a join", FOREVER, "its time"), ("a join", FOREVER, "leaves"), ("long calls", &calls[..], "ends"), ("a sort", sort, "ends"), ("a sort", sort, "leaves")] {
        let (before, used) = (work(&n, &busy).await, cpu());
        let mut tasks = vec![];
        for _ in 0..2 {
            let mut c = n.connect(&url).await.unwrap();
            let (sql, how) = (sql.to_string(), how.to_string());
            tasks.push(tokio::spawn(async move {
                match how.as_str() {
                    "its time" => {
                        c.query_drop("SET max_execution_time = 1500").await.unwrap();
                        assert!(c.query_drop(sql).await.is_err());
                    }
                    "leaves" => _ = tokio::time::timeout(Duration::from_millis(700), c.query_drop(sql)).await,
                    _ => {
                        let began = Instant::now();
                        while began.elapsed() < Duration::from_millis(1500) {
                            c.query_drop(&sql).await.unwrap();
                        }
                    }
                }
            }));
        }
        for t in tasks {
            t.await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(700)).await;
        let (counted, used) = (work(&n, &busy).await - before, cpu() - used);
        println!("{name}, {how}: {counted} ms counted, {used} ms used by the process");
        all.push((name, how, counted, used));
    }
    for t in still {
        t.await.unwrap();
    }
    let idle = work(&n, &waits).await;
    println!("20 clients that waited 12 s: {idle} ms");
    assert!(all.iter().all(|a| a.2 <= a.3 + 30 && a.2 * 2 > a.3), "{all:?}");
    assert!(idle < 200, "{idle}");
}

/// A node stops while a statement computes: what that had until then is in the usage.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_that_stops_has_counted_what_still_ran() {
    let shared = Shared::new("rv_work_stop");
    let dir = tempfile::tempdir().unwrap();
    let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(dir.path().join("objects"))).unwrap();
    let n = shared.node_on("test", None, objects, kv_store::StoreOptions::default(), Duration::from_secs(1)).await;
    let (id, url) = n.create("d").await;
    tables(&n, &url).await;
    let mut c = n.connect(&url).await.unwrap();
    let before = work(&n, &id).await;
    let runs = tokio::spawn(async move { c.query_drop(FOREVER).await });
    tokio::time::sleep(Duration::from_millis(700)).await;
    let began = Instant::now();
    n.front.shutdown().await;
    let took = began.elapsed();
    let counted = work(&n, &id).await - before;
    println!("it stopped after {took:?}; {counted} ms are counted; the statement ended with {:?}", runs.await.unwrap().map_err(|e| e.to_string()));
    assert!(counted > 700, "{counted}");
}

/// What a client sends and nobody computes with: values for a parameter, and then it's forgotten.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_reading_counts() {
    let shared = Shared::new("rv_work_read");
    let n = shared.node("test", None).await;
    let (id, url) = n.create("d").await;
    let mut c = n.connect(&url).await.unwrap();
    c.query_drop("DO 1").await.unwrap();
    let (before, used) = (work(&n, &id).await, cpu());
    // (The text is a comment's: nothing is made of it.)
    let sql = format!("DO 1 /* {} */", "x".repeat(15 << 20));
    for _ in 0..10 {
        c.query_drop(&sql).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    println!("150 MB of comments: {} ms counted, {} ms used by the process and its client", work(&n, &id).await - before, cpu() - used);
}
