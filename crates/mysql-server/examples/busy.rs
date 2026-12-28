//! A database at work, through the socket and in the engine: `cargo run --release -p mysql-server
//! --example busy -- alter|mixed|holds [rows]`. Object storage is in memory and answers a write after 30 ms.
//!
//! - `alter`: what changing a large table takes, uploads and disk included, while others write to it;
//! - `mixed [rows] [connections] [reads]`: connections (64) that read and write for a minute, or only read;
//! - `holds`: how long statements keep a thread without letting anybody else have it.

#[path = "../tests/common/mod.rs"]
mod common;

use common::*;
use mysql_engine::{Access, Column, Done, Login, Options, Session, Sink, Work, WorkOptions};
use mysql_server::{Config, Mysql, Node};
use mysql_types::Value;
use object_store::memory::InMemory;
use object_store::throttle::{ThrottleConfig, ThrottledStore};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};
use tenant_log::{Log, LogConfig};
use tokio::net::TcpListener;

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

/// So long the mixed load runs, in seconds.
const MINUTE: u64 = 60;

struct Nobody;

#[async_trait::async_trait]
impl Sink for Nobody {
    async fn columns(&mut self, _: &[Column]) -> mysql_types::Result<()> {
        Ok(())
    }
    async fn rows(&mut self, _: &[Vec<Value>]) -> mysql_types::Result<()> {
        Ok(())
    }
    async fn done(&mut self, _: &Done) -> mysql_types::Result<()> {
        Ok(())
    }
}

struct Place {
    store: Arc<kv_store::Store>,
    work: Arc<Work>,
    log: Arc<Log>,
    spill: PathBuf,
}

async fn place() -> Place {
    let slow = ThrottledStore::new(InMemory::new(), ThrottleConfig { wait_put_per_call: Duration::from_millis(30), ..Default::default() });
    let log = Log::start("load", pg_storage::Objects::over(Arc::new(slow), "memory"), LogConfig::default()).await.unwrap();
    let spill = std::env::temp_dir().join(format!("load-{}", std::process::id()));
    std::fs::create_dir_all(&spill).unwrap();
    let store = kv_store::Store::new(log.clone(), kv_store::StoreOptions { spill_dir: Some(spill.clone()), ..Default::default() }).unwrap();
    store.create("mysql/my-1", Duration::from_secs(3600)).await.unwrap();
    Place { store, work: Work::new(WorkOptions::new(std::env::temp_dir())).unwrap(), log, spill }
}

async fn run(s: &mut Session, sql: &str) {
    s.execute(sql.as_bytes(), &mut Nobody).await.unwrap_or_else(|e| panic!("{sql}: {e:?}"));
}

fn login(id: u32) -> Login {
    Login { connection_id: id, user: "app".into(), access: Access::Full, database: None, collation: 255, ..Login::default() }
}

/// `t` with `rows` rows of about 120 bytes.
async fn fill(p: &Place, rows: usize) -> Arc<mysql_engine::Engine> {
    let engine = mysql_engine::Engine::open(Options { store: p.store.clone(), tenant: "mysql/my-1".into(), work: p.work.clone(), directory: None, sleepers: None, room: None }).await.unwrap();
    let mut s = engine.connect(login(1)).await.unwrap();
    for sql in ["CREATE DATABASE bench", "USE bench", "CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, n INT NOT NULL, m INT, s VARCHAR(100) NOT NULL, KEY (n))"] {
        run(&mut s, sql).await;
    }
    for from in (0..rows).step_by(5000) {
        let list: Vec<String> = (from..(from + 5000).min(rows)).map(|i| format!("({}, {}, {}, 'row {:0>80}')", i + 1, i % 9973, i * 7919 % rows, i * 31 % 1000)).collect();
        run(&mut s, &format!("INSERT INTO t VALUES {}", list.join(","))).await;
    }
    engine
}

fn at(took: &[Duration], p: f64) -> f64 {
    took.get(((took.len() as f64 * p) as usize).min(took.len().max(1) - 1)).map_or(0.0, |d| d.as_secs_f64() * 1e3)
}

async fn alter(rows: usize) {
    let p = place().await;
    let engine = fill(&p, rows).await;
    let mut s = engine.connect(login(2)).await.unwrap();
    run(&mut s, "USE bench").await;
    println!("{rows} rows");
    for sql in [
        "ALTER TABLE t ADD c0 INT NOT NULL DEFAULT 3",
        "ALTER TABLE t ADD KEY k1 (m)",
        "ALTER TABLE t ADD UNIQUE k2 (m, id)",
        "ALTER TABLE t ADD KEY k3 (m), LOCK=EXCLUSIVE",
        "ALTER TABLE t MODIFY m BIGINT",
        "DROP INDEX k1 ON t",
    ] {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let stop = Arc::new(AtomicBool::new(false));
        let most = Arc::new(AtomicU64::new(0));
        let mut writers = Vec::new();
        for w in 0..8usize {
            let mut c = engine.connect(login(10 + w as u32)).await.unwrap();
            let stop = stop.clone();
            writers.push(tokio::spawn(async move {
                run(&mut c, "USE bench").await;
                let mut took = Vec::new();
                for i in 0.. {
                    if stop.load(Relaxed) {
                        break;
                    }
                    let t = Instant::now();
                    run(&mut c, &format!("UPDATE t SET m = m + 1 WHERE id = {}", (i * 7_368_787 + w * 104_729) % rows + 1)).await;
                    took.push(t.elapsed());
                }
                took
            }));
        }
        let disk = {
            let (stop, most, spill) = (stop.clone(), most.clone(), p.spill.clone());
            tokio::spawn(async move {
                while !stop.load(Relaxed) {
                    let now = std::fs::read_dir(&spill).unwrap().flatten().filter_map(|f| f.metadata().ok()).map(|m| m.len()).sum();
                    most.fetch_max(now, Relaxed);
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
        };
        tokio::time::sleep(Duration::from_millis(300)).await;
        let before = p.log.stats();
        let began = Instant::now();
        run(&mut s, sql).await;
        let all = began.elapsed();
        let after = p.log.stats();
        stop.store(true, Relaxed);
        let mut took: Vec<Duration> = futures::future::join_all(writers).await.into_iter().flat_map(|t| t.unwrap()).collect();
        disk.await.unwrap();
        took.sort();
        println!(
            "{sql:<46} {:>7.0} ms   {:>4} uploads {:>6.1} MB   disk {:>6.1} MB   updates beside it {:>6}: p50 {:>5.1} ms, longest {:>7.1} ms",
            all.as_secs_f64() * 1e3, after.puts - before.puts, (after.bytes_put - before.bytes_put) as f64 / 1e6, most.load(Relaxed) as f64 / 1e6, took.len(), at(&took, 0.5), at(&took, 1.0),
        );
    }
    let _ = std::fs::remove_dir_all(&p.spill);
}

async fn mixed(rows: usize, clients: usize, reads: bool) {
    let p = place().await;
    fill(&p, rows).await.close().await.unwrap();
    let users = Arc::new(Users::default());
    let node = Node::new(Config::default(), users.clone(), Mysql { work: p.work.clone(), ..mysql(p.store.clone(), &users) });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr: SocketAddr = listener.local_addr().unwrap();
    tokio::spawn(node.clone().serve_listener(listener, None));
    let end = Instant::now() + Duration::from_secs(MINUTE);
    let all = (0..clients).map(|c| {
        tokio::spawn(async move {
            let io = tokio::net::TcpStream::connect(addr).await.unwrap();
            io.set_nodelay(true).unwrap();
            let mut client = Client::with(tokio::io::BufStream::new(io), CAPS, "app.my-1", None).await.unwrap();
            client.ask(b"\x02bench").await;
            let mut took: BTreeMap<&str, Vec<Duration>> = BTreeMap::new();
            let mut n = c as u64 * 7919 + 1;
            while Instant::now() < end {
                n = n * 48_271 % 2_147_483_647;
                let id = n as usize % rows + 1;
                // Reads alone show what the writes hold up.
                let (what, sql) = match if reads { n % 72 } else { n % 100 } {
                    0..50 => ("point read", format!("SELECT n, s FROM t WHERE id = {id}")),
                    50..65 => ("100 rows by an index, sorted", format!("SELECT id, m, s FROM t WHERE n = {} ORDER BY m DESC LIMIT 20", id % 9973)),
                    65..70 => ("join of 100 rows", format!("SELECT a.id, b.s FROM t a JOIN t b ON b.id = a.m + 1 WHERE a.n = {}", id % 9973)),
                    70..72 => ("aggregate of 5000 rows", format!("SELECT n % 10, COUNT(*), SUM(m) FROM t WHERE id BETWEEN {id} AND {} GROUP BY n % 10", id + 5000)),
                    72..88 => ("update by key", format!("UPDATE t SET m = m + 1, s = 'changed' WHERE id = {id}")),
                    88..96 => ("insert", format!("INSERT INTO t (n, m, s) VALUES ({}, {id}, 'a new row')", id % 9973)),
                    _ => ("delete", format!("DELETE FROM t WHERE id = {id}")),
                };
                let t = Instant::now();
                client.command(&[b"\x03", sql.as_bytes()].concat()).await;
                let r = client.result().await;
                assert_ne!(r[0][0], 0xff, "{sql}: {:?}", error(&r[0]));
                took.entry(what).or_default().push(t.elapsed());
            }
            took
        })
    });
    let done = futures::future::join_all(all).await;
    let mut all: BTreeMap<&str, Vec<Duration>> = BTreeMap::new();
    for t in done {
        for (what, mut t) in t.unwrap() {
            all.entry(what).or_default().append(&mut t);
        }
    }
    let total: usize = all.values().map(Vec::len).sum();
    println!("{rows} rows, {clients} connections, {:.0} statements a second", total as f64 / MINUTE as f64);
    for (what, mut t) in all {
        t.sort();
        println!("{what:<30} {:>8}   p50 {:>7.2} ms   p99 {:>7.2} ms   p99.9 {:>7.2} ms   longest {:>7.1} ms", t.len(), at(&t, 0.5), at(&t, 0.99), at(&t, 0.999), at(&t, 1.0));
    }
    let _ = std::fs::remove_dir_all(&p.spill);
}

/// On one thread, with somebody who only wants to have it: the longest it ever waited.
async fn holds(rows: usize) {
    let p = place().await;
    let engine = fill(&p, rows).await;
    let mut s = engine.connect(login(2)).await.unwrap();
    run(&mut s, "USE bench").await;
    run(&mut s, "CREATE TABLE u AS SELECT id, m, s FROM t LIMIT 50000").await;
    let most = Arc::new(AtomicU64::new(0));
    let seen = most.clone();
    tokio::spawn(async move {
        let mut last = Instant::now();
        loop {
            tokio::task::yield_now().await;
            seen.fetch_max(last.elapsed().as_micros() as u64, Relaxed);
            last = Instant::now();
        }
    });
    let list: Vec<String> = (0..20_000).map(|i| (i * 7).to_string()).collect();
    let many: Vec<String> = (0..20_000).map(|i| format!("({i}, {i}, 'x')")).collect();
    let list = format!("SELECT COUNT(*) FROM t WHERE m IN ({})", list.join(","));
    let many = format!("INSERT INTO u VALUES {}", many.join(","));
    for sql in [
        "SELECT COUNT(*) FROM t WHERE s LIKE '%nothing%'",
        "SELECT COUNT(*), SUM(m), MIN(s) FROM t",
        "SELECT m % 100000 g, COUNT(*), MAX(s) FROM t GROUP BY g ORDER BY 2 DESC LIMIT 3",
        "SELECT * FROM t ORDER BY s, m DESC LIMIT 10",
        "SELECT * FROM t ORDER BY s, m DESC",
        "SELECT DISTINCT m, s FROM t",
        "SELECT COUNT(*) FROM t a JOIN t b ON a.m = b.m",
        "SELECT COUNT(*) FROM u a JOIN u b ON a.id < 300 AND b.m > a.m",
        "SELECT COUNT(*) FROM t WHERE m IN (SELECT m FROM u)",
        "SELECT id, ROW_NUMBER() OVER (PARTITION BY n ORDER BY m) r FROM t ORDER BY r DESC LIMIT 5",
        "SELECT GROUP_CONCAT(s) FROM u",
        "SELECT COUNT(*) FROM t WHERE s REGEXP '(a|b|0)+9$'",
        "WITH RECURSIVE r AS (SELECT 1 n UNION ALL SELECT n + 1 FROM r WHERE n < 900) SELECT COUNT(*) FROM r a, r b",
        "SELECT LENGTH(REPEAT(MD5('a'), 1000000)), MD5(REPEAT('a', 50000000))",
        "SELECT * FROM information_schema.COLUMNS",
        &list,
        &many,
        "UPDATE t SET m = m + 1",
        "INSERT INTO u SELECT id + 1000000, m, s FROM t LIMIT 200000",
        "DELETE FROM u",
        "ALTER TABLE t ADD KEY k1 (m)",
        "ALTER TABLE t MODIFY m BIGINT",
        "ALTER TABLE t ADD FULLTEXT ft (s)",
        "SELECT COUNT(*) FROM t WHERE MATCH(s) AGAINST('row')",
        "ANALYZE TABLE t",
        "CHECK TABLE t",
    ] {
        tokio::task::yield_now().await;
        most.store(0, Relaxed);
        let t = Instant::now();
        let r = s.execute(sql.as_bytes(), &mut Nobody).await;
        let all = t.elapsed();
        tokio::task::yield_now().await;
        println!("{:>9.1} ms   held {:>8.2} ms   {}{}", all.as_secs_f64() * 1e3, most.load(Relaxed) as f64 / 1e3, sql.chars().take(90).collect::<String>(), r.err().map_or(String::new(), |e| format!("   ({} {})", e.code, e.message.chars().take(80).collect::<String>())));
    }
    let _ = std::fs::remove_dir_all(&p.spill);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let rows = args.get(2).map_or(1_000_000, |n| n.parse().expect("how many rows"));
    let many = || tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap();
    match args.get(1).map(String::as_str) {
        Some("alter") => many().block_on(alter(rows)),
        Some("mixed") => many().block_on(mixed(rows, args.get(3).map_or(64, |n| n.parse().expect("how many connections")), args.get(4).is_some_and(|a| a == "reads"))),
        Some("holds") => tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(holds(rows)),
        _ => eprintln!("alter, mixed or holds, and how many rows"),
    }
}
