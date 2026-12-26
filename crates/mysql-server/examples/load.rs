//! A dump's million rows as `mysql` sends them, and what they cost: rows a second, memory, and what goes
//! to object storage (in memory here, and not counted): `cargo run --release -p mysql-server --example load -- [rows] [bytes a statement] [bare] [once]`.
//! `bare`: without the two indexes beside the primary key, to see what they cost. `once`: all in one
//! transaction, as `mysqldump --no-autocommit` has it. `at=127.0.0.1:3307`: into the MySQL there, to compare; its user
//! `app.my-1` has the password of `tests/common`, and has logged in since it started.

#[path = "../tests/common/mod.rs"]
#[allow(dead_code)]
mod common;

use common::*;
use mysql_server::{Config, Mysql, Node};
use std::alloc::{GlobalAlloc, Layout};
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tenant_log::{Log, LogConfig};
use tokio::net::TcpListener;

/// rolld's allocator, which counts what is there.
struct Counting;
static LIVE: AtomicI64 = AtomicI64::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size() as i64, Relaxed);
        unsafe { mimalloc::MiMalloc.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as i64, Relaxed);
        unsafe { mimalloc::MiMalloc.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, size: usize) -> *mut u8 {
        LIVE.fetch_add(size as i64 - l.size() as i64, Relaxed);
        unsafe { mimalloc::MiMalloc.realloc(p, l, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() {
    let bare = std::env::args().any(|a| a == "bare");
    let there = std::env::args().find_map(|a| a.strip_prefix("at=").map(|a| a.parse().expect("an address")));
    let mut args = std::env::args().skip(1).filter_map(|a| a.parse::<usize>().ok());
    let (rows, statement) = (args.next().unwrap_or(1_000_000), args.next().unwrap_or(1 << 20));
    let keys = if bare { "" } else { ", UNIQUE KEY email (email), KEY customer (customer, made)" };
    let table = format!("CREATE TABLE orders (id BIGINT NOT NULL AUTO_INCREMENT, customer INT UNSIGNED NOT NULL, total DECIMAL(10,2) NOT NULL, status ENUM('new','paid','sent') NOT NULL DEFAULT 'new', email VARCHAR(190) DEFAULT NULL, made DATETIME NOT NULL, note TEXT, PRIMARY KEY (id){keys})");
    let bucket = pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory");
    let log = Log::start("load", bucket, LogConfig::default()).await.unwrap();
    let spill = tempfile::tempdir().unwrap();
    let store = kv_store::Store::new(log.clone(), kv_store::StoreOptions { spill_dir: Some(spill.path().into()), ..Default::default() }).unwrap();
    store.create("mysql/my-1", Duration::from_secs(3600)).await.unwrap();
    let config = Config::default();
    let counted = config.memory.clone();
    let node = Node::new(config, Arc::new(Users::default()), Mysql { store: store.clone(), work: mysql_engine::Work::new(mysql_engine::WorkOptions::new(std::env::temp_dir())).unwrap() });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(node.clone().serve_listener(listener, None));
    let mut c = Client::connect(there.unwrap_or(addr), "app.my-1").await;
    for sql in [
        "DROP DATABASE IF EXISTS shop", "CREATE DATABASE shop", "USE shop", "SET unique_checks = 0, foreign_key_checks = 0, sql_mode = 'NO_AUTO_VALUE_ON_ZERO'",
        &table,
        "LOCK TABLES orders WRITE", "ALTER TABLE orders DISABLE KEYS",
    ] {
        c.query(sql).await.unwrap();
    }
    if std::env::args().any(|a| a == "once") {
        c.query("SET autocommit = 0").await.unwrap();
    }
    let before = log.stats();
    let (began, mut sent, mut statements, mut slowest) = (Instant::now(), 0usize, 0, Duration::ZERO);
    let mut id = 1;
    // Looked at all the time: the most there was of each. The objects are left out: none of them is deleted
    // this soon.
    let most = Arc::new(Mutex::new([0i64; 4]));
    let watch = {
        let (most, log, store) = (most.clone(), log.clone(), store.clone());
        tokio::spawn(async move {
            loop {
                let s = store.stats();
                let now = [LIVE.load(Relaxed) - log.stats().bytes_put as i64, counted.held() as i64, s.unflushed_bytes as i64, s.cache.memory_bytes as i64];
                most.lock().unwrap().iter_mut().zip(now).filter(|(m, n)| n > m).for_each(|(m, n)| *m = n);
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
    };
    while id <= rows {
        let mut sql = String::with_capacity(statement + 512);
        sql += "INSERT INTO `orders` VALUES ";
        while id <= rows && sql.len() < statement {
            // Values as they come in a shop: customers and addresses in no order.
            let x = (id as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 20;
            let comma = if sql.ends_with(')') { "," } else { "" };
            let _ = std::fmt::Write::write_fmt(&mut sql, format_args!(
                "{comma}({id},{},{}.{:02},'{}','{x:x}@example.com','2024-{:02}-{:02} {:02}:{:02}:00','a note about order {id}, which has some length')",
                x % 100_000, x % 900, x % 100, ["new", "paid", "sent"][x as usize % 3], x % 12 + 1, x % 28 + 1, x % 24, x % 60,
            ));
            id += 1;
        }
        sent += sql.len();
        statements += 1;
        let at = Instant::now();
        c.query(&sql).await.unwrap();
        slowest = slowest.max(at.elapsed());
        if statements % 32 == 0 {
            println!("{id:>9} rows, {:>6.1} s", began.elapsed().as_secs_f64());
        }
    }
    c.query("COMMIT").await.unwrap();
    c.query("ALTER TABLE orders ENABLE KEYS").await.unwrap();
    c.query("UNLOCK TABLES").await.unwrap();
    let took = began.elapsed().as_secs_f64();
    let after = log.stats();
    println!("{rows} rows in {took:.1} s: {:.0} rows/s, {:.1} MB/s of SQL; {statements} statements, the slowest {slowest:?}", rows as f64 / took, sent as f64 / 1e6 / took);
    watch.abort();
    let most = most.lock().unwrap().map(|b| b >> 20);
    println!("{} MB of memory at most; of it {} MB counted for the database, {} MB written and not in tables yet, {} MB the node's cache", most[0], most[1], most[2], most[3]);
    println!("{} PUTs of {:.0} MB, for {:.0} MB of SQL", after.puts - before.puts, (after.bytes_put - before.bytes_put) as f64 / 1e6, sent as f64 / 1e6);
    let at = Instant::now();
    let r = c.query("SELECT COUNT(*), COUNT(DISTINCT email), SUM(customer) FROM orders").await.unwrap();
    println!("counted in {:?}: {r:?}", at.elapsed());
}
