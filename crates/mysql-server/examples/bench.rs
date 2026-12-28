//! What a statement costs through the socket, and where the time goes:
//! `cargo run --release -p mysql-server --example bench`. Everything is in this process and object
//! storage is in memory, so there is no network in the times; a commit waits for the log's upload.
//! Under a minute; with arguments, only the lines that contain one of them.

#[path = "../tests/common/mod.rs"]
mod common;

use common::*;
use mysql_engine::{Access, Column, Done, Login, Options, Param, Sink};
use mysql_server::{Config, Mysql, Node};
use mysql_types::{Kind, Type, Value};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tenant_log::{Log, LogConfig};
use tokio::net::TcpListener;

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

const ROWS: usize = 100_000;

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

fn say(what: &str, mut took: Vec<Duration>, all: Duration) {
    took.sort();
    let at = |p: f64| took[(took.len() as f64 * p) as usize].as_secs_f64() * 1e6;
    println!("{what:<46} {:>9.0}/s   p50 {:>8.1} us   p99 {:>8.1} us", took.len() as f64 / all.as_secs_f64(), at(0.5), at(0.99));
}

fn some(i: usize) -> usize {
    i * 7_368_787 % ROWS
}

/// Only the lines that contain one of the arguments, if there are any.
fn wanted(what: &str) -> bool {
    std::env::args().len() == 1 || std::env::args().skip(1).any(|a| what.contains(&a))
}

/// Point reads by `sessions` of the engine at once, without a socket. `woken`: each on a task that
/// waits for the one that asks, as a connection's does.
async fn engine_reads(what: &str, engine: &Arc<mysql_engine::Engine>, sessions: usize, n: usize, prepared: bool, woken: bool) {
    if !wanted(what) {
        return;
    }
    let mut tasks = Vec::new();
    let began = Instant::now();
    for c in 0..sessions {
        let mut s = engine.connect(login(c as u32 + 10)).await.unwrap();
        let id = s.prepare(POINT.as_bytes()).await.unwrap().id;
        tasks.push(tokio::spawn(async move {
            let (ask, mut asked) = tokio::sync::mpsc::channel::<usize>(1);
            let (answer, mut answered) = tokio::sync::mpsc::channel::<()>(1);
            let mut one = async move |i: usize| match prepared {
                true => s.execute_prepared(id, vec![Param { value: Value::Int(some(i) as i64), ty: Type::int(Kind::BigInt, false) }], &mut Nobody).await.unwrap(),
                false => s.execute(format!("SELECT n, s FROM t WHERE id = {}", some(i)).as_bytes(), &mut Nobody).await.unwrap(),
            };
            let mut took = Vec::with_capacity(n);
            if !woken {
                for i in 0..n {
                    let t = Instant::now();
                    one(c * n + i).await;
                    took.push(t.elapsed());
                }
                return took;
            }
            let serves = tokio::spawn(async move {
                while let Some(i) = asked.recv().await {
                    one(i).await;
                    answer.send(()).await.unwrap();
                }
            });
            for i in 0..n {
                let t = Instant::now();
                ask.send(c * n + i).await.unwrap();
                answered.recv().await.unwrap();
                took.push(t.elapsed());
            }
            drop(ask);
            serves.await.unwrap();
            took
        }));
    }
    let took: Vec<_> = futures::future::join_all(tasks).await.into_iter().flat_map(|t| t.unwrap()).collect();
    say(what, took, began.elapsed());
}

const POINT: &str = "SELECT n, s FROM t WHERE id = ?";

fn login(id: u32) -> Login {
    Login { connection_id: id, user: "app".into(), access: Access::Full, database: Some("bench".into()), collation: 255, ..Login::default() }
}

/// `n` commands each by `clients` connections, one after the other on each.
async fn socket(what: &str, addr: SocketAddr, clients: usize, n: usize, prepare: Option<&str>, command: impl Fn(usize) -> Vec<u8> + Send + Sync + 'static) {
    if !wanted(what) {
        return;
    }
    let command = Arc::new(command);
    let mut all = Vec::new();
    for c in 0..clients {
        // Buffered, as every driver reads: else the client's reads are most of what is measured.
        let io = tokio::net::TcpStream::connect(addr).await.unwrap();
        io.set_nodelay(true).unwrap();
        let mut client = Client::with(tokio::io::BufStream::new(io), CAPS, "app.my-1", None).await.unwrap();
        client.ask(b"\x02bench").await;
        if let Some(sql) = prepare {
            client.command(&[b"\x16", sql.as_bytes()].concat()).await;
            let head = client.recv().await.unwrap();
            for _ in 0..head[5] + head[7] {
                client.recv().await.unwrap();
            }
        }
        all.push((c, client, command.clone()));
    }
    let began = Instant::now();
    let tasks = all.into_iter().map(|(c, mut client, command)| {
        tokio::spawn(async move {
            let mut took = Vec::with_capacity(n);
            for i in 0..n {
                let sent = command(c * n + i);
                let t = Instant::now();
                client.command(&sent).await;
                let r = client.result().await;
                assert_ne!(r[0][0], 0xff, "{:?}", error(&r[0]));
                took.push(t.elapsed());
            }
            took
        })
    });
    let took: Vec<_> = futures::future::join_all(tasks).await.into_iter().flat_map(|t| t.unwrap()).collect();
    say(&format!("{what}, {clients} connection{}", if clients == 1 { "" } else { "s" }), took, began.elapsed());
}

fn execute(id: usize) -> Vec<u8> {
    [&b"\x17\x01\0\0\0\0\x01\0\0\0\0\x01\x08\0"[..], &(id as u64).to_le_bytes()].concat()
}

/// A node on object storage in memory, and its address.
async fn node(log: LogConfig) -> (Arc<Node<Mysql>>, Arc<kv_store::Store>, SocketAddr) {
    let bucket = pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory");
    let store = kv_store::Store::new(Log::start("bench", bucket, log).await.unwrap(), Default::default()).unwrap();
    store.create("mysql/my-1", Duration::from_secs(3600)).await.unwrap();
    let users = Arc::new(Users::default());
    let node = Node::new(Config { sleep_after: Duration::from_secs(60), ..Config::default() }, users.clone(), mysql(store.clone(), &users));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(node.clone().serve_listener(listener, None));
    (node, store, addr)
}

async fn fill(addr: SocketAddr) {
    let mut c = Client::connect(addr, "app.my-1").await;
    for sql in ["CREATE DATABASE bench", "CREATE TABLE bench.t (id INT PRIMARY KEY, n INT NOT NULL, s VARCHAR(100) NOT NULL, KEY (n))", "CREATE TABLE bench.w (id INT AUTO_INCREMENT PRIMARY KEY, n INT NOT NULL, s VARCHAR(100) NOT NULL, KEY (n))"] {
        c.query(sql).await.unwrap();
    }
    for from in (0..ROWS).step_by(1000) {
        let rows: Vec<String> = (from..from + 1000).map(|i| format!("({i}, {}, '{:0>60}')", i % 977, i)).collect();
        c.query(&format!("INSERT INTO bench.t VALUES {}", rows.join(","))).await.unwrap();
    }
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() {
    let (_node, _store, addr) = node(LogConfig::default()).await;
    fill(addr).await;
    let n = 10_000;
    println!("-- through the socket");
    socket("COM_PING", addr, 1, n, None, |_| b"\x0e".to_vec()).await;
    socket("SELECT 1 + 1", addr, 1, n, None, |_| b"\x03SELECT 1 + 1".to_vec()).await;
    let point = |i| format!("\x03SELECT n, s FROM t WHERE id = {}", some(i)).into_bytes();
    let prepared = |i| execute(some(i));
    for clients in [1, 16, 16] {
        socket("point read, text", addr, clients, n / if clients == 1 { 1 } else { 4 }, None, point).await;
        socket("point read, prepared", addr, clients, n / if clients == 1 { 1 } else { 4 }, Some(POINT), prepared).await;
    }
    let insert = |i| format!("\x03INSERT INTO w (n, s) VALUES ({i}, 'a row that is written')").into_bytes();
    for clients in [1, 64] {
        socket("insert", addr, clients, 60, None, insert).await;
    }

    println!("-- the engine alone, and its parts");
    let (_node, store, addr) = node(LogConfig { min_gap: Duration::ZERO, ..LogConfig::default() }).await;
    fill(addr).await;
    socket("insert, the log without a gap", addr, 1, 2000, None, insert).await;
    drop(_node.open("my-1").await.unwrap());
    _node.evict("my-1").await;
    let engine = mysql_engine::Engine::open(Options { store, tenant: "mysql/my-1".into(), work: mysql_engine::Work::new(mysql_engine::WorkOptions::new(std::env::temp_dir())).unwrap(), directory: None, sleepers: None, room: None }).await.unwrap();
    let mut s = engine.connect(login(1)).await.unwrap();
    for _ in 0..2 {
        engine_reads("engine: point reads, text, each after a wake-up", &engine, 1, n, false, true).await;
        engine_reads("engine: point reads, text, 16 sessions", &engine, 16, n / 4, false, false).await;
        engine_reads("engine: point reads, prepared, 16 sessions", &engine, 16, n / 4, true, false).await;
    }
    let texts: Vec<Vec<u8>> = (0..n).map(|i| point(i)[1..].to_vec()).collect();
    let timed = |what: &str, f: &mut dyn FnMut(usize)| {
        let began = Instant::now();
        let took = (0..n).map(|i| { let t = Instant::now(); f(i); t.elapsed() }).collect();
        say(what, took, began.elapsed());
    };
    timed("parse the point read", &mut |i| drop(mysql_parser::parse(&texts[i], &Default::default()).unwrap()));
    let id = s.prepare(POINT.as_bytes()).await.unwrap().id;
    for (what, kind) in [("SELECT 1 + 1", 0), ("point read, text", 1), ("point read, prepared", 2), ("insert", 3)] {
        if !wanted(&format!("engine: {what}")) {
            continue;
        }
        let began = Instant::now();
        let mut took = Vec::with_capacity(n);
        for (i, text) in texts.iter().enumerate().take(if kind == 3 { 2000 } else { n }) {
            let sql = if kind == 3 { insert(i)[1..].to_vec() } else { text.clone() };
            let t = Instant::now();
            match kind {
                0 => s.execute(b"SELECT 1 + 1", &mut Nobody).await.unwrap(),
                2 => s.execute_prepared(id, vec![Param { value: Value::Int(some(i) as i64), ty: Type::int(Kind::BigInt, false) }], &mut Nobody).await.unwrap(),
                _ => s.execute(&sql, &mut Nobody).await.unwrap(),
            }
            took.push(t.elapsed());
        }
        say(&format!("engine: {what}"), took, began.elapsed());
    }
}
