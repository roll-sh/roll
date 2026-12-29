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

/// As in rolld: no database opens where nobody counts what a statement takes.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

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
    // (They waited 240 s in all. What it does cost is a command for each, 10 to 30 ms in a debug build: see `what_small_commands_count`.)
    assert!(idle < 2400, "{idle}");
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

/// Where the time of clients that only wait comes from: from their number, or from how long they wait. Beside others who compute, too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement"]
async fn what_waiting_counts() {
    let shared = Shared::new("rv_work_wait");
    let n = shared.node("test", None).await;
    let (busy, url) = n.create("busy").await;
    tables(&n, &url).await;
    for others in [0, 4] {
        let mut computes = vec![];
        for _ in 0..others {
            let mut c = n.connect(&url).await.unwrap();
            computes.push(tokio::spawn(async move { _ = c.query_drop(FOREVER).await }));
        }
        let (id, other) = n.create(&format!("waits{others}")).await;
        let mut all = vec![];
        for _ in 0..20 {
            all.push(n.connect(&other).await.unwrap());
        }
        for (round, sql) in ["SELECT SLEEP(1)", "SELECT SLEEP(1)", "SELECT SLEEP(1)", "SELECT SLEEP(8)", "SELECT SLEEP(8)"].into_iter().enumerate() {
            let before = work(&n, &id).await;
            let mut tasks = vec![];
            for mut c in all.drain(..) {
                tasks.push(tokio::spawn(async move {
                    c.query_drop(sql).await.unwrap();
                    c
                }));
            }
            for t in tasks {
                all.push(t.await.unwrap());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            println!("beside {others} who compute, round {round}, 20 times {sql}: {} ms", work(&n, &id).await - before);
        }
        computes.iter().for_each(|c| c.abort());
        println!("(the busy ones have {} ms)", work(&n, &busy).await);
    }
}

/// Small commands one after the other, and twenty at once: what is counted, and what the whole process used, its clients too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement"]
async fn what_small_commands_count() {
    let shared = Shared::new("rv_work_small");
    let n = shared.node("test", None).await;
    let (id, url) = n.create("d").await;
    let mut all = vec![];
    for _ in 0..20 {
        all.push(n.connect(&url).await.unwrap());
    }
    for _ in 0..2 {
        for (at_once, times, sql) in [(1, 200, "SELECT 1 + 1"), (1, 100, "SELECT SLEEP(0.03)"), (20, 10, "SELECT 1 + 1"), (20, 10, "SELECT SLEEP(0.3)")] {
            let (before, used) = (work(&n, &id).await, cpu());
            let rest = all.split_off(at_once);
            let mut tasks = vec![];
            for mut c in all.drain(..) {
                tasks.push(tokio::spawn(async move {
                    for _ in 0..times {
                        c.query_drop(sql).await.unwrap();
                    }
                    c
                }));
            }
            for t in tasks {
                all.push(t.await.unwrap());
            }
            all.extend(rest);
            tokio::time::sleep(Duration::from_millis(100)).await;
            let (counted, used, commands) = (work(&n, &id).await - before, cpu() - used, at_once * times);
            println!("SMALL {at_once} at once, {commands} times {sql}: {counted} ms counted, {:.2} each; the process used {used} ms, {:.2} each", counted as f64 / commands as f64, used as f64 / commands as f64);
        }
    }
}
