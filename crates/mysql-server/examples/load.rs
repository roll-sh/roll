//! A dump's million rows as `mysql` sends them, and what they cost: rows a second, memory, and what goes
//! to object storage (in memory here, and not counted): `cargo run --release -p mysql-server --example load -- [rows] [bytes a statement] [bare] [once] [disk]`.
//! `disk`: the objects are files, so that the memory is the process's own.
//! `bare`: without the two indexes beside the primary key, to see what they cost. `once`: all in one
//! transaction, as `mysqldump --no-autocommit` has it. `at=127.0.0.1:3307`: into the MySQL there, to compare; its user
//! `app.my-1` has the password of `tests/common`, and has logged in since it started.

#[path = "../tests/common/mod.rs"]
mod common;

use common::*;
use mysql_server::{Config, Node};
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
static ALLOCATOR: thread_heap::Counting<Counting> = thread_heap::Counting(Counting);

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() {
    let bare = std::env::args().any(|a| a == "bare");
    let there = std::env::args().find_map(|a| a.strip_prefix("at=").map(|a| a.parse().expect("an address")));
    let mut args = std::env::args().skip(1).filter_map(|a| a.parse::<usize>().ok());
    let (rows, statement) = (args.next().unwrap_or(1_000_000), args.next().unwrap_or(1 << 20));
    let keys = if bare { "" } else { ", UNIQUE KEY email (email), KEY customer (customer, made)" };
    let table = format!("CREATE TABLE orders (id BIGINT NOT NULL AUTO_INCREMENT, customer INT UNSIGNED NOT NULL, total DECIMAL(10,2) NOT NULL, status ENUM('new','paid','sent') NOT NULL DEFAULT 'new', email VARCHAR(190) DEFAULT NULL, made DATETIME NOT NULL, note TEXT, PRIMARY KEY (id){keys})");
    let there_on_disk = tempfile::tempdir().unwrap();
    let on_disk = std::env::args().any(|a| a == "disk");
    let bucket = match on_disk {
        true => pg_storage::Objects::new(&pg_storage::StorageConfig::Local(there_on_disk.path().into())).unwrap(),
        false => pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory"),
    };
    let log = Log::start("load", bucket.clone(), LogConfig::default()).await.unwrap();
    let spill = tempfile::tempdir().unwrap();
    let store = kv_store::Store::new(log.clone(), kv_store::StoreOptions { spill_dir: Some(spill.path().into()), ..Default::default() }).unwrap();
    store.create("mysql/my-1", Duration::from_secs(3600)).await.unwrap();
    let users = Arc::new(Users::default());
    let config = Config::default();
    let counted = config.memory.clone();
    let node = Node::new(config, users.clone(), mysql(store.clone(), &users));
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
    // Looked at all the time: the most there was of each, and what there was when it was most in all. (Objects
    // in memory are left out as far as they are long: what their buffers have to spare is still in it.)
    let most = Arc::new(Mutex::new([[0i64; 4]; 2]));
    let watch = {
        let (most, log, store) = (most.clone(), log.clone(), store.clone());
        tokio::spawn(async move {
            loop {
                let s = store.stats();
                let now = [LIVE.load(Relaxed) - if on_disk { 0 } else { log.stats().bytes_put as i64 }, counted.held() as i64, s.unflushed_bytes as i64, s.cache.memory_bytes as i64];
                {
                    let [each, then] = &mut *most.lock().unwrap();
                    if now[0] > then[0] {
                        *then = now;
                    }
                    each.iter_mut().zip(now).filter(|(m, n)| n > m).for_each(|(m, n)| *m = n);
                }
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
    let [each, then] = most.lock().unwrap().map(|m| m.map(|b| b >> 20));
    println!("{} MB of memory at most; then {} MB counted for the database, {} MB written and not in tables yet, {} MB the node's cache; the most of each {} MB, {} MB, {} MB", then[0], then[1], then[2], then[3], each[1], each[2], each[3]);
    // A flush makes a small table of a memtable, a merge large ones of several.
    let kinds = ["the log", "tables under 4 MB (flushes)", "larger tables (merges)", "a tenant's frames and history", "what else is there"];
    let mut there = [(0u64, 0u64); 5];
    bucket.list_each("", |key, size| {
        let at = if key.starts_with("dblog/seg/") { 0 } else if key.contains("/h/") { 3 } else if !key.contains("/o/table-") { 4 } else if size < 4 << 20 { 1 } else { 2 };
        there[at] = (there[at].0 + 1, there[at].1 + size);
    }).await.unwrap();
    for (kind, (n, bytes)) in kinds.iter().zip(there) {
        println!("  {kind}: {n} objects, {:.1} MB", bytes as f64 / 1e6);
    }
    let (n, bytes) = there.iter().fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
    println!("  written over again (manifests): {} PUTs, {:.1} MB", after.puts.saturating_sub(n), after.bytes_put.saturating_sub(bytes) as f64 / 1e6);
    println!("{} PUTs of {:.0} MB, for {:.0} MB of SQL", after.puts - before.puts, (after.bytes_put - before.bytes_put) as f64 / 1e6, sent as f64 / 1e6);
    let at = Instant::now();
    let r = c.query("SELECT COUNT(*), COUNT(DISTINCT email), SUM(customer) FROM orders").await.unwrap();
    println!("counted in {:?}: {r:?}", at.elapsed());
}
