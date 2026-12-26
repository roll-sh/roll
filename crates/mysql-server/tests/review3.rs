//! rv-wire's third look: what is kept and isn't counted, and what is counted and shouldn't be. (A counting
//! allocator; one at a time.)

mod common;

use common::*;
use mysql_proto::compress::{self, Algorithm};
use mysql_proto::{Writer, cap};
use mysql_server::{Config, Mysql, Node};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering::SeqCst};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};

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

const MB: isize = 1 << 20;

fn alone(test: impl Future<Output = ()>) {
    static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(test);
    drop(rt);
}

async fn real(memory_bytes: u64) -> std::net::SocketAddr {
    let bucket = pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory");
    let log = tenant_log::Log::start("node", bucket, Default::default()).await.unwrap();
    let store = kv_store::Store::new(log, Default::default()).unwrap();
    store.create("mysql/my-1", Duration::from_secs(3600)).await.unwrap();
    let cfg = Config { memory_bytes, sleep_after: Duration::from_secs(60), ..quick() };
    let node = Node::new(cfg, Arc::new(Users::default()), Mysql { store });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(node.serve_listener(listener, None));
    addr
}

/// One character of a long value keeps all of it: LEFT, SUBSTRING and their like answer a slice.
#[test]
fn a_variable_counts_the_buffer_it_holds() {
    alone(async {
        let addr = real(8 << 20).await;
        let mut c = Client::connect(addr, "app.my-1").await;
        c.query("SELECT 1 + 1").await.unwrap();
        let before = LIVE.load(SeqCst);
        for i in 0..16 {
            c.query(&format!("SET @v{i} = LEFT(REPEAT('x', 8000000), 1)")).await.unwrap();
        }
        let kept = (LIVE.load(SeqCst) - before) / MB;
        println!("16 variables of one character keep {kept} MB");
        assert!(kept < 16, "{kept} MB, where the database's connections may hold 8 MB");
    });
}

/// A small command behind a large one in the same frame holds the frame for as long as it runs.
#[test]
fn a_small_command_counts_the_buffer_it_holds() {
    alone(async {
        let s = server(Config { memory_bytes: 64 << 20, ..quick() }, None).await;
        let mut plain = Writer::default();
        plain.packet(|o| {
            o.extend_from_slice(b"\x03ok ");
            o.resize(15 << 20, b'x');
        });
        plain.seq = 0;
        plain.packet(|o| o.extend_from_slice(b"\x03sleep 15000"));
        let mut frame = Vec::new();
        compress::encode(Algorithm::Zstd { level: 3 }, &mut 0, &plain.out, &mut frame);
        drop(plain);
        let before = LIVE.load(SeqCst);
        let mut all = Vec::new();
        for _ in 0..20 {
            let mut c = Client::with(TcpStream::connect(s.addr).await.unwrap(), CAPS | cap::ZSTD, "app.my-1", None).await.unwrap();
            c.io.write_all(&frame).await.unwrap();
            all.push(c);
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let (kept, open) = ((LIVE.load(SeqCst) - before) / MB, s.node.connections("my-1"));
        println!("{open} connections that each sent {} bytes and run a statement of 11 hold {kept} MB", frame.len());
        assert!(kept < 100, "{kept} MB, where the database's connections may hold 64 MB");
    });
}

/// A transaction of many statements on one table: a bulk load.
#[test]
fn a_long_transaction_doesnt_use_up_the_database() {
    alone(async {
        let addr = real(1 << 20).await;
        let mut c = Client::connect(addr, "app.my-1").await;
        let mut other = Client::connect(addr, "app.my-1").await;
        c.query("CREATE DATABASE d").await.unwrap();
        c.query("CREATE TABLE d.t (a INT PRIMARY KEY)").await.unwrap();
        let before = LIVE.load(SeqCst);
        c.query("BEGIN").await.unwrap();
        for i in 0..5000 {
            c.query(&format!("INSERT INTO d.t VALUES ({i})")).await.unwrap();
        }
        let kept = LIVE.load(SeqCst) - before;
        let got = other.query("SET @a = 'x'").await;
        println!("a transaction of 5,000 inserts holds {kept} bytes; another connection's SET: {got:?}");
        c.query("COMMIT").await.unwrap();
        assert!(got.is_ok(), "{got:?} (memory_bytes is 1 MB; 1,000,000 inserts do the same to 256 MB)");
    });
}

/// What waits for a client that doesn't read.
#[test]
fn rows_waiting_for_their_client_are_counted() {
    alone(async {
        let addr = real(8 << 20).await;
        let before = LIVE.load(SeqCst);
        let mut all = Vec::new();
        for _ in 0..6 {
            let mut c = Client::connect(addr, "app.my-1").await;
            c.command(b"\x03SELECT REPEAT('x', 30000000)").await;
            all.push(c);
        }
        tokio::time::sleep(Duration::from_secs(4)).await;
        let kept = (LIVE.load(SeqCst) - before) / MB;
        println!("6 clients that don't read their 30 MB row hold {kept} MB");
        assert!(kept < 40, "{kept} MB, where the database's connections may hold 8 MB");
    });
}

/// Nobody else on this thread runs while LOCK TABLES compares its names with each other.
#[test]
fn lock_tables_of_many_names_doesnt_hold_the_thread() {
    alone(async {
        let addr = real(256 << 20).await;
        let mut c = Client::connect(addr, "app.my-1").await;
        c.query("CREATE DATABASE d").await.unwrap();
        c.query("CREATE TABLE d.t (a INT PRIMARY KEY)").await.unwrap();
        let mut took = Vec::new();
        for n in [5_000, 10_000, 20_000] {
            let list: Vec<String> = (0..n).map(|i| format!("d.t a{i} READ")).collect();
            let sql = format!("LOCK TABLES {}", list.join(", "));
            let began = Instant::now();
            c.query(&sql).await.unwrap();
            took.push((n, sql.len(), began.elapsed()));
            c.query("UNLOCK TABLES").await.unwrap();
        }
        println!("LOCK TABLES of n names: {took:?}");
        assert!(took[2].2 < 3 * took[1].2, "twice the names take over three times as long: {took:?}");
    });
}
