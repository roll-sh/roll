//! What a small query of one owner waits beside another owner's many connections, how soon the node says that it is
//! well meanwhile, and what one owner alone gets done. Two processes, for the clients not to take the node's cores:
//!
//! `taskset -c 0,1 shares serve 5190 2` says where it listens; `taskset -c 2,3 shares ask <that> beside "1000 long"` asks.

#[path = "../tests/common/mod.rs"]
mod common;

use common::*;
use mysql_server::Config;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

const POINT: &str = "SELECT v FROM d.t WHERE id = 7";
/// About 5 ms, 25 ms and for ever.
const SHORT: &str = "SELECT COUNT(*) FROM d.t a JOIN d.t b ON b.id <= 12 WHERE a.v + b.v = -1";
const MIDDLE: &str = "SELECT COUNT(*) FROM d.t a JOIN d.t b ON b.id <= 60 WHERE a.v + b.v = -1";
/// Not a statement: COM_FIELD_LIST of a table with 600 columns.
const FIELDS: &str = "";
const LONG: &str = "SELECT COUNT(*) FROM d.t a JOIN d.t b JOIN d.t c JOIN d.t d WHERE a.v + b.v + c.v + d.v = -1";

fn sql(of: &str) -> (usize, &'static str) {
    let (n, what) = of.split_once(' ').expect("how many of what");
    let sql = match what {
        "points" => POINT,
        "short" => SHORT,
        "middle" => MIDDLE,
        "long" => LONG,
        "fields" => FIELDS,
        _ => panic!("points, short, middle, long or fields"),
    };
    (n.parse().unwrap(), sql)
}

/// The first owner's database or both, and on the next port what a load balancer asks. (Who has nobody beside them has
/// more: the second one's isn't touched for what is measured of one alone.)
async fn serve(port: u16, databases: usize) {
    let from = two(Config { sleep_after: Duration::from_secs(600), ..Config::default() }).await;
    let health = TcpListener::bind(("127.0.0.1", port + 1)).await.unwrap();
    tokio::spawn(async move {
        loop {
            let (mut io, _) = health.accept().await.unwrap();
            tokio::spawn(async move {
                let mut asked = [0; 256];
                let _ = io.read(&mut asked).await;
                let _ = io.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok").await;
            });
        }
    });
    for db in &["app.my-1", "app.my-2"][..databases] {
        let mut c = Client::connect(from, db).await;
        let wide = (0..600).map(|n| format!("column_{n} VARCHAR(20) DEFAULT 'something {n}'")).collect::<Vec<_>>().join(", ");
        let rows = (1..=2000).map(|n| format!("({n}, {n})")).collect::<Vec<_>>().join(", ");
        for sql in ["CREATE DATABASE d", "CREATE TABLE d.t (id INT PRIMARY KEY, v INT)", &format!("INSERT INTO d.t VALUES {rows}"), &format!("CREATE TABLE d.wide ({wide})")] {
            c.query(sql).await.unwrap();
        }
    }
    // Where it listens is the first line, for whoever starts it.
    println!("{from} {}", port + 1);
    std::future::pending().await
}

fn at(all: &mut [Duration], part: f64) -> f64 {
    all.sort();
    all[((all.len() - 1) as f64 * part) as usize].as_secs_f64() * 1000.0
}

/// Ask `sql`, and wait for its answer of one row, however long it takes.
async fn asks(c: &mut Client, sql: &str) {
    if sql == FIELDS {
        c.command(b"\x04wide\0%").await;
        while c.recv().await.expect("a column")[0] != 0xfe {}
        return;
    }
    c.command(&[b"\x03", sql.as_bytes()].concat()).await;
    // The number of columns, one column, the row, the end.
    for packet in 0..4 {
        let mut head = [0; 5];
        c.io.read_exact(&mut head).await.unwrap();
        assert!(packet > 0 || head[4] == 1, "not an answer of one column");
        c.io.read_exact(&mut vec![0; u32::from_le_bytes([head[0], head[1], head[2], 0]) as usize - 1]).await.unwrap();
    }
}

/// Many connections of the first owner that ask the same again and again; how many were answered.
async fn crowd(addr: SocketAddr, n: usize, sql: &'static str) -> Arc<AtomicU64> {
    // (All are there before the first one asks: to log in takes several turns.)
    let mut there = Vec::new();
    for _ in 0..n {
        let mut c = Client::connect(addr, "app.my-1").await;
        assert_eq!(c.ask(b"\x02d").await[0], 0);
        there.push(c);
    }
    let done = Arc::new(AtomicU64::new(0));
    for mut c in there {
        let done = done.clone();
        tokio::spawn(async move {
            loop {
                asks(&mut c, sql).await;
                done.fetch_add(1, Relaxed);
            }
        });
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    done
}

/// Each line: what was measured, a tab, the number.
async fn ask(addr: SocketAddr, health: u16, how: &str, of: &str) {
    let lasts = Duration::from_secs(if of.contains("1000") { 8 } else { 4 });
    match how {
        "alone" => {
            let (n, sql) = sql(of);
            let done = crowd(addr, n, sql).await;
            let (began, before) = (Instant::now(), done.load(Relaxed));
            tokio::time::sleep(lasts).await;
            println!("alone, {of}: answers a second\t{:.1}", (done.load(Relaxed) - before) as f64 / began.elapsed().as_secs_f64());
        }
        // (All that take the same time are done at the same time: so much work, and how long it takes.)
        "work" => {
            let (n, sql) = sql(of);
            let each = (128 / n).max(1);
            let mut there = Vec::new();
            for _ in 0..n {
                there.push(Client::connect(addr, "app.my-1").await);
            }
            let began = Instant::now();
            let all: Vec<_> = there.into_iter().map(|mut c| tokio::spawn(async move {
                for _ in 0..each {
                    asks(&mut c, sql).await;
                }
            })).collect();
            for t in all {
                t.await.unwrap();
            }
            println!("work, {of}: answers a second\t{:.2}", (n * each) as f64 / began.elapsed().as_secs_f64());
        }
        "beside" => {
            let mut b = Client::connect(addr, "app.my-2").await;
            let (n, sql) = sql(of);
            let done = crowd(addr, n, sql).await;
            let (began, before) = (Instant::now(), done.load(Relaxed));
            let well = tokio::spawn(async move {
                let mut took = Vec::new();
                while began.elapsed() < lasts {
                    let t = Instant::now();
                    let mut io = TcpStream::connect(("127.0.0.1", health)).await.unwrap();
                    io.write_all(b"GET /healthz HTTP/1.1\r\nhost: node\r\n\r\n").await.unwrap();
                    let mut answer = Vec::new();
                    io.read_to_end(&mut answer).await.unwrap();
                    assert!(answer.ends_with(b"ok"));
                    took.push(t.elapsed());
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                took
            });
            let mut took = Vec::new();
            while began.elapsed() < lasts {
                let t = Instant::now();
                asks(&mut b, POINT).await;
                took.push(t.elapsed());
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            println!("beside {of}: A's answers a second\t{:.1}", (done.load(Relaxed) - before) as f64 / began.elapsed().as_secs_f64());
            for (what, mut took) in [("B's read", took), ("the node is well", well.await.unwrap())] {
                for (name, part) in [("half under, ms", 0.5), ("99% under, ms", 0.99), ("longest, ms", 1.0)] {
                    println!("beside {of}: {what}, {name}\t{:.2}", at(&mut took, part));
                }
            }
        }
        // One connection and nobody else.
        "one" => {
            let mut c = Client::connect(addr, "app.my-1").await;
            let mut took = Vec::new();
            let began = Instant::now();
            while began.elapsed() < lasts {
                let t = Instant::now();
                asks(&mut c, POINT).await;
                took.push(t.elapsed());
            }
            println!("one connection's point read, half under, µs\t{:.2}", at(&mut took, 0.5) * 1000.0);
        }
        _ => panic!("alone, work, beside or one"),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(|a| &a[..]).collect();
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    runtime.block_on(async {
        match args[..] {
            ["serve", port, databases] => serve(port.parse().unwrap(), databases.parse().unwrap()).await,
            ["ask", addr, health, how, of] => ask(addr.parse().unwrap(), health.parse().unwrap(), how, of).await,
            _ => panic!("serve <port> 1|2, or ask <addr> <health's port> alone|work|beside|one <how many> points|short|middle|long|fields"),
        }
    });
    std::process::exit(0);
}
