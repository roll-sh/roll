//! rv-wire's fifth look at memory: the findings of the fourth in other shapes than those shown. (A counting
//! allocator: each test in a process of its own.)

mod common;

use budget::{Budget, Share};
use common::*;
use futures::future::BoxFuture;
use mysql_server::{Catalog, Config, Known, Node};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering::SeqCst};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;

struct Counting;
static LIVE: AtomicIsize = AtomicIsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size() as isize, SeqCst);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, SeqCst);
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

const MB: usize = 1 << 20;

/// Each database is another customer's.
struct Two(Users);

impl Catalog for Two {
    fn lookup<'a>(&'a self, db: &'a str, user: &'a str) -> BoxFuture<'a, anyhow::Result<Known>> {
        self.0.lookup(db, user)
    }

    fn payer<'a>(&'a self, db: &'a str) -> BoxFuture<'a, Option<budget::Who>> {
        Box::pin(async move { Some(budget::Who::new(&format!("owner of {db}"), db)) })
    }
}

/// As rolld has it: with a directory for what doesn't fit.
async fn node(memory: &Arc<Budget>, sleep_after: Duration, spill: &std::path::Path) -> std::net::SocketAddr {
    let bucket = pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory");
    let log = tenant_log::Log::start("node", bucket, Default::default()).await.unwrap();
    let store = kv_store::Store::new(log, kv_store::StoreOptions { spill_dir: Some(spill.into()), ..Default::default() }).unwrap();
    for db in ["mysql/my-1", "mysql/my-2"] {
        store.create(db, Duration::from_secs(3600)).await.unwrap();
    }
    let users = Users::default();
    let engine = mysql(store, &users);
    let node = Node::new(Config { memory: memory.clone(), sleep_after, ..quick() }, Arc::new(Two(users)), engine);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(node.serve_listener(listener, None));
    addr
}

fn live() -> isize {
    LIVE.load(SeqCst) / MB as isize
}

/// Many transactions that wait, by INSERT, by UPDATE, and by many small statements: what they hold is
/// counted, it goes to disk, and another customer goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn open_transactions_in_any_shape_stay_within_their_part() {
    let dir = tempfile::tempdir().unwrap();
    let memory = Budget::new(Share { node: 64 * MB, owner: 16 * MB, database: 16 * MB });
    let addr = node(&memory, Duration::from_secs(60), dir.path()).await;
    let mut lock = Client::connect(addr, "app.my-1").await;
    let mut other = Client::connect(addr, "app.my-2").await;
    for sql in ["CREATE DATABASE d", "CREATE TABLE d.t (a INT PRIMARY KEY, s MEDIUMTEXT)", "CREATE TABLE d.u (a INT PRIMARY KEY, s MEDIUMTEXT)"] {
        lock.query(sql).await.unwrap();
    }
    for i in 0..24 {
        let rows: Vec<String> = (0..200).map(|n| format!("({}, '')", i * 1000 + n)).collect();
        lock.query(&format!("INSERT INTO d.u VALUES {}", rows.join(", "))).await.unwrap();
    }
    assert_eq!(other.query("SET @a = 'x'").await, Ok(vec![]));
    let mut report = Vec::new();
    for shape in ["INSERT", "UPDATE", "small"] {
        lock.query("BEGIN").await.unwrap();
        let locked: Vec<String> = (0..24).map(|i| format!("({}, '')", 1_000_000 + i)).collect();
        lock.query(&format!("INSERT INTO d.t VALUES {}", locked.join(", "))).await.unwrap();
        lock.query(&format!("UPDATE d.u SET s = 'l' WHERE a IN ({})", (0..24).map(|i| (i * 1000 + 199).to_string()).collect::<Vec<_>>().join(", "))).await.unwrap();
        let before = live();
        let mut all = Vec::new();
        let mut refused = 0;
        for i in 0..24 {
            let mut c = Client::connect(addr, "app.my-1").await;
            c.query("BEGIN").await.unwrap();
            match shape {
                "INSERT" => {
                    let rows: Vec<String> = (0..7).map(|n| format!("({}, REPEAT('x', 1000000))", i * 10 + n)).collect();
                    c.command(format!("\x03INSERT INTO d.t VALUES {}, ({}, '')", rows.join(", "), 1_000_000 + i).as_bytes()).await;
                }
                "UPDATE" => c.command(format!("\x03UPDATE d.u SET s = REPEAT('y', 40000) WHERE a >= {} AND a < {}", i * 1000, i * 1000 + 200).as_bytes()).await,
                _ => for n in 0..60 {
                    refused += c.query(&format!("INSERT INTO d.t VALUES ({}, REPEAT('z', 60000))", i * 100 + n)).await.is_err() as usize;
                },
            }
            all.push(c);
        }
        tokio::time::sleep(Duration::from_secs(4)).await;
        let (kept, counted) = (live() - before, memory.held() / MB);
        let got = other.query("SET @a = 'xy'").await;
        report.push((shape, kept, counted, refused, got.is_ok()));
        println!("{shape}: 24 transactions hold {kept} MB, counted {counted} MB of 16, {refused} small statements refused; another customer: {got:?}");
        lock.query("ROLLBACK").await.unwrap();
        drop(all);
        let began = std::time::Instant::now();
        while memory.held() > 3 * MB && began.elapsed() < Duration::from_secs(8) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        println!("  let go: {} KB counted, {} MB held", memory.held() >> 10, live() - before);
        assert!(memory.held() <= 3 * MB, "{shape}: {} KB are counted for nobody", memory.held() >> 10);
    }
    assert!(report.iter().all(|r| r.1 < 48 && r.4), "{report:?}");
}

/// Nothing is counted for a connection whose rows are gone: refused in either form, fetched, or cut off
/// by an error, a KILL or a client that left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rows_that_are_gone_arent_counted_however_they_went() {
    let dir = tempfile::tempdir().unwrap();
    let memory = Budget::new(bytes(16 * MB));
    let addr = node(&memory, Duration::from_millis(60), dir.path()).await;
    let mut admin = Client::connect(addr, "app.my-1").await;
    admin.query("CREATE DATABASE d").await.unwrap();
    admin.query("CREATE TABLE d.t (a INT PRIMARY KEY, s MEDIUMTEXT)").await.unwrap();
    admin.query("INSERT INTO d.t VALUES (1, REPEAT('x', 2000000)), (2, REPEAT('x', 2000000)), (3, REPEAT('x', 2000000))").await.unwrap();
    let mut worst = Vec::new();
    for how in ["text", "binary", "second row", "two results", "error", "cursor", "kill", "leave"] {
        tokio::time::sleep(Duration::from_millis(400)).await;
        let before = memory.held();
        let mut c = Client::connect(addr, "app.my-1").await;
        let (id, big) = (c.id, "SELECT REPEAT('x', 12000000)");
        match how {
            "text" => assert_eq!(c.query(big).await.unwrap_err().0, 1041),
            "binary" | "cursor" => {
                c.command(&[b"\x16", big.as_bytes()].concat()).await;
                for _ in 0..2 {
                    c.recv().await.unwrap();
                }
                c.command(&[0x17, 1, 0, 0, 0, (how == "cursor") as u8, 1, 0, 0, 0]).await;
                assert!(c.result().await.iter().any(|p| p[0] == 0xff));
            }
            "second row" => assert!(c.query("SELECT REPEAT(s, a * 2) FROM d.t ORDER BY a").await.is_err()),
            "two results" => {
                c.command(format!("\x03SELECT s FROM d.t WHERE a = 1; {big}").as_bytes()).await;
                assert!(c.result().await.len() > 2);
                assert_eq!(error(c.result().await.last().unwrap()).0, 1041);
            }
            "error" => assert!(c.query("SELECT s, (SELECT a FROM d.t WHERE a >= x.a - 1) FROM d.t x ORDER BY a").await.is_err()),
            "kill" => {
                c.command(b"\x03SELECT s FROM d.t").await;
                tokio::time::sleep(Duration::from_millis(300)).await;
                admin.query(&format!("KILL {id}")).await.unwrap();
            }
            _ => {
                c.command(b"\x03SELECT s FROM d.t").await;
                c.io.read_u8().await.unwrap();
            }
        }
        if how == "leave" {
            drop(c);
        } else {
            std::mem::forget(c);
        }
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let left = memory.held().saturating_sub(before);
        println!("{how}: {left} bytes are counted afterwards");
        worst.push((how, left));
    }
    assert!(worst.iter().all(|w| w.1 < 200_000), "{worst:?}");
}
