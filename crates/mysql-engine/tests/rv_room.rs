//! Review rv-engine: how many values fit in one IN list and in one INSERT of many rows where a database may hold little: 32 MB, which the
//! smallest plan has, and 96 MB, which a node of 8 GB gives. As a text and prepared, and what a small statement of another connection hears.
//!
//! `cargo test --profile fleet -p mysql-engine --test rv_room -- --nocapture`

#[allow(dead_code)]
#[path = "compat/target.rs"]
mod target;

use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Opts, OptsBuilder, Value};
use mysql_server::{Config, LocalUsers, Mysql, Node};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

const MB: usize = 1 << 20;

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

/// As rolld sets a node of 8 GB up (databases.rs), but for what the database may have.
async fn node(database: usize) -> (String, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let bucket = pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory");
    let log = tenant_log::Log::start("room", bucket, Default::default()).await.unwrap();
    let store = kv_store::Store::new(log, kv_store::StoreOptions { spill_dir: Some(dir.path().join("store")), ..Default::default() }).unwrap();
    store.create("mysql/one", Duration::from_secs(3600)).await.unwrap();
    let memory = budget::Budget::for_plans(budget::Share { node: 500 * MB, owner: database.max(32 * MB), database }, 32 * MB);
    let config = Config { default_database: Some("one".into()), memory, ..Config::default() };
    let work = mysql_engine::WorkOptions { statement_memory: 16 * MB, statement_most: 96 * MB, ..mysql_engine::WorkOptions::new(dir.path()) };
    let users = LocalUsers::new([("root", "root", false)]);
    let node = Node::new(config, users.clone(), Mysql { store, work: mysql_engine::Work::new(work).unwrap(), directory: Box::new(move |db| users.directory(db)) });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("mysql://root:root@{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = node.serve_listener(listener, None).await;
    });
    target::execute(&url, "CREATE DATABASE test").await.unwrap();
    (url, dir)
}

/// The same for a user that SQL made: the database's own may have a little more than what the database may.
async fn made_in_sql(url: &str) -> String {
    let mut c = connect(url).await;
    for q in ["CREATE USER app IDENTIFIED BY 'Long-enough-1234'", "GRANT ALL ON test.* TO app"] {
        c.query_drop(q).await.unwrap();
    }
    url.replace("root:root", "app:Long-enough-1234")
}

async fn connect(url: &str) -> Conn {
    let o = OptsBuilder::from_opts(Opts::from_url(url).unwrap()).prefer_socket(false).max_allowed_packet(Some(64 << 20)).stmt_cache_size(Some(0));
    let mut c = Conn::new(o).await.unwrap();
    c.query_drop("USE test").await.unwrap();
    c
}

fn uuid(n: usize) -> String {
    format!("{:08x}-1234-4abc-9def-{:012x}", n.wrapping_mul(2_654_435_761) & 0xffff_ffff, n)
}

/// The ten values of a row, as an ORM would have them.
fn row(n: usize) -> Vec<Value> {
    vec![(n as i64).into(), uuid(n).into(), format!("Customer number {n}").into(), format!("person{n}@example.com").into(), ((n % 90) as i64).into(),
        format!("{}.{:02}", n % 5000, n % 100).into(), ((n % 2) as i64).into(), "2026-12-31 01:40:00".into(), "2026-12-31 01:40:00".into(), Value::NULL]
}

fn written(v: &Value) -> String {
    v.as_sql(false)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum What {
    Numbers,
    Texts,
    Insert,
}

/// A statement with so many values: its text, and its parameters if it is to be prepared.
fn made(what: What, values: usize, prepared: bool) -> (String, Vec<Value>) {
    let all: Vec<Value> = match what {
        What::Numbers => (0..values).map(|n| (n as i64 * 37 + 1_000_000).into()).collect(),
        What::Texts => (0..values).map(|n| uuid(n * 3).into()).collect(),
        What::Insert => (0..values / 10).flat_map(row).collect(),
    };
    let one = |v: &Value| if prepared { "?".to_string() } else { written(v) };
    let list = |v: &[Value]| v.iter().map(one).collect::<Vec<_>>().join(", ");
    let sql = match what {
        What::Numbers => format!("SELECT COUNT(*) FROM b WHERE id IN ({})", list(&all)),
        What::Texts => format!("SELECT COUNT(*) FROM b WHERE u IN ({})", list(&all)),
        What::Insert => format!("INSERT INTO ten VALUES {}", all.chunks(10).map(|r| format!("({})", list(r))).collect::<Vec<_>>().join(", ")),
    };
    (sql, if prepared { all } else { vec![] })
}

async fn ask(c: &mut Conn, sql: &str, params: Vec<Value>, what: What) -> Result<(), String> {
    let said = if params.is_empty() { c.query_drop(sql).await } else { c.exec_drop(sql, params).await };
    if what == What::Insert {
        c.query_drop("DELETE FROM ten").await.map_err(|e| format!("DELETE: {e}"))?;
    }
    said.map_err(|e| e.to_string().chars().take(110).collect())
}

async fn tables(url: &str) {
    let mut c = connect(url).await;
    for q in ["SET cte_max_recursion_depth = 100000", "CREATE TABLE b (id BIGINT PRIMARY KEY, u CHAR(36), n INT, KEY (u))", "INSERT INTO b WITH RECURSIVE q AS (SELECT 1 n UNION ALL SELECT n + 1 FROM q WHERE n < 10000) SELECT n * 37 + 1000000, UUID(), n FROM q",
        "CREATE TABLE ten (id BIGINT PRIMARY KEY, u CHAR(36), name VARCHAR(100), mail VARCHAR(200), age INT, price DECIMAL(10,2), active TINYINT, made DATETIME, changed DATETIME, note TEXT)", "CREATE TABLE k (id INT PRIMARY KEY, n INT)", "INSERT INTO k VALUES (1, 0)"] {
        c.query_drop(q).await.unwrap();
    }
}

/// `sizes`: these, or doubling from 5,000 until one is refused.
async fn all_of(url: &str, megabytes: &str, sizes: &[usize]) {
    let mut c = connect(url).await;
    for (what, prepared) in [What::Numbers, What::Texts, What::Insert].into_iter().flat_map(|w| [(w, false), (w, true)]) {
        let mut values = sizes.first().copied().unwrap_or(5_000);
        loop {
            if c.ping().await.is_err() { c = connect(url).await; }
            let (sql, params) = made(what, values, prepared);
            let bytes = sql.len() + params.len() * if what == What::Texts { 37 } else { 9 };
            // Another connection asks something small all the while.
            let over = Arc::new(AtomicBool::new(false));
            let other = tokio::spawn({
                let (url, over) = (url.to_string(), over.clone());
                async move {
                    let mut c = connect(&url).await;
                    let (mut asked, mut refused, mut slowest) = (0, Vec::new(), Duration::ZERO);
                    while !over.load(Relaxed) {
                        let began = Instant::now();
                        let said = if asked % 2 == 0 { c.query_drop("SELECT n FROM k WHERE id = 1").await } else { c.query_drop("UPDATE k SET n = n + 1 WHERE id = 1").await };
                        slowest = slowest.max(began.elapsed());
                        asked += 1;
                        if let Err(e) = said { refused.push(e.to_string()); }
                        tokio::time::sleep(Duration::from_millis(2)).await;
                    }
                    (asked, refused, slowest)
                }
            });
            tokio::time::sleep(Duration::from_millis(50)).await;
            let mut wrong = None;
            let began = Instant::now();
            // (Three times: the first may find more room than the next.)
            for _ in 0..3 {
                if let Err(e) = ask(&mut c, &sql, params.clone(), what).await { wrong = Some(e); break; }
            }
            let took = began.elapsed();
            over.store(true, Relaxed);
            let (asked, refused, slowest) = other.await.unwrap();
            println!("ROOM {megabytes} | {what:?} {} | {values} values, {:.1} MB sent | {} in {took:.1?} | others: {} of {asked} refused, up to {slowest:.0?}{}", if prepared { "prepared" } else { "as text" }, bytes as f64 / MB as f64,
                wrong.as_deref().unwrap_or("done, 3 times"), refused.len(), refused.first().map_or(String::new(), |e| format!(": {}", &e[..e.len().min(100)])));
            if let Some(at) = sizes.iter().position(|s| *s == values) {
                let Some(next) = sizes.get(at + 1) else { break };
                values = *next;
                continue;
            }
            if wrong.is_some() || values >= 1_280_000 || prepared && values >= 65_000 { break; }
            values = if prepared { (values * 2).min(65_000) } else { values * 2 };
        }
    }
    if c.ping().await.is_err() { c = connect(url).await; }
    // The same from several at once, as an application does.
    for (what, values, prepared) in [(What::Numbers, 10_000, false), (What::Numbers, 10_000, true), (What::Numbers, 50_000, false), (What::Numbers, 50_000, true), (What::Texts, 10_000, true), (What::Insert, 10_000, true)] {
        let mut all = Vec::new();
        for _ in 0..8 {
            let mut c = connect(url).await;
            // (Rows of their own are not needed: IGNORE.)
            let (sql, params) = made(what, values, prepared);
            let sql = sql.replacen("INSERT INTO", "INSERT IGNORE INTO", 1);
            all.push(tokio::spawn(async move { if params.is_empty() { c.query_drop(sql).await } else { c.exec_drop(sql, params).await }.map_err(|e| e.to_string()) }));
        }
        let mut refused = Vec::new();
        for a in all { if let Err(e) = a.await.unwrap() { refused.push(e); } }
        c.query_drop("DELETE FROM ten").await.unwrap();
        println!("ROOM {megabytes} | eight at once, {what:?} of {values}{}: {} refused {}", if prepared { " prepared" } else { "" }, refused.len(), refused.first().map_or("", |e| &e[..e.len().min(110)]));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m1_doubling() {
    for megabytes in [32, 96] {
        let (url, _dir) = node(megabytes * MB).await;
        tables(&url).await;
        all_of(&url, &format!("{megabytes} MB"), &[]).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m3_with_32_mb_a_user_of_sql() {
    let (url, _dir) = node(32 * MB).await;
    tables(&url).await;
    let app = made_in_sql(&url).await;
    all_of(&app, "32 MB, a user of SQL", &[20_000, 30_000, 40_000, 50_000, 60_000]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m4_with_32_mb_the_own_user() {
    let (url, _dir) = node(32 * MB).await;
    tables(&url).await;
    all_of(&url, "32 MB, the own user", &[40_000, 50_000, 60_000]).await;
}
