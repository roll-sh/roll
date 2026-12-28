//! rv-wire: whose processor it is, on a node with one: ways around the share, and the first question after a pause.

mod common;

use common::*;
use mysql_server::Config;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// One worker and one place, on a runtime of its own: the clients here don't take its time.
struct One(Option<tokio::runtime::Runtime>);

impl Drop for One {
    fn drop(&mut self) {
        self.0.take().unwrap().shutdown_background();
    }
}

async fn one() -> (One, SocketAddr) {
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let addr = runtime.spawn(two(Config { cores: budget::cores::Cores::new(1), sleep_after: Duration::from_secs(600), ..quick() })).await.unwrap();
    for db in ["app.my-1", "app.my-2"] {
        let mut c = Client::connect(addr, db).await;
        let rows = (1..=400).map(|n| format!("({n}, {n})")).collect::<Vec<_>>().join(", ");
        let wide = (0..600).map(|n| format!("column_{n} VARCHAR(20) DEFAULT 'something {n}'")).collect::<Vec<_>>().join(", ");
        for sql in ["CREATE DATABASE d", "CREATE TABLE d.t (id INT PRIMARY KEY, v INT)", &format!("INSERT INTO d.t VALUES {rows}"), &format!("CREATE TABLE d.wide ({wide}) ENGINE=InnoDB ROW_FORMAT=DYNAMIC")] {
            c.query(sql).await.unwrap_or_else(|e| panic!("{}: {e:?}", &sql[..40]));
        }
    }
    (One(Some(runtime)), addr)
}

const SUM: &str = "SELECT COUNT(*) FROM d.t a JOIN d.t b WHERE a.v + b.v = -1";

/// The other customer's many connections, which send the same again and again and read whatever comes.
async fn crowd(addr: SocketAddr, n: usize, body: &[u8], over: &Arc<AtomicBool>) -> Arc<AtomicUsize> {
    let read = Arc::new(AtomicUsize::new(0));
    let mut there = vec![];
    for _ in 0..n {
        there.push(Client::with(tokio::net::TcpStream::connect(addr).await.unwrap(), CAPS, "app.my-1", Some("d")).await.unwrap());
    }
    for mut c in there {
        let (over, read) = (over.clone(), read.clone());
        let mut w = mysql_proto::Writer::default();
        w.packet(|o| o.extend_from_slice(body));
        tokio::spawn(async move {
            // (Two are always on their way.)
            c.io.write_all(&w.out).await.unwrap();
            let mut buf = vec![0; 256 << 10];
            while !over.load(SeqCst) {
                c.io.write_all(&w.out).await.unwrap();
                let Ok(Ok(got)) = tokio::time::timeout(Duration::from_secs(5), c.io.read(&mut buf)).await else { return };
                read.fetch_add(got, SeqCst);
            }
        });
    }
    tokio::time::sleep(Duration::from_millis(1500)).await;
    read
}

/// What a customer computes takes about twice as long beside another one, whatever that one's commands are.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn no_command_is_a_way_around_the_share() {
    let mut all = vec![];
    for (name, body) in [
        ("a join", [b"\x03", SUM.as_bytes()].concat()),
        ("SELECT 1 + 1", b"\x03SELECT 1 + 1".to_vec()),
        ("COM_FIELD_LIST", b"\x04wide\0%".to_vec()),
        ("COM_RESET_CONNECTION", b"\x1f".to_vec()),
        ("COM_INIT_DB", b"\x02d".to_vec()),
        ("COM_STATISTICS", b"\x09".to_vec()),
    ] {
        // (One of them alone: ROLL_ONLY.)
        if std::env::var("ROLL_ONLY").is_ok_and(|only| !name.contains(&only)) {
            continue;
        }
        let (_node, addr) = one().await;
        let mut c = Client::connect(addr, "app.my-2").await;
        let mut alone = Duration::MAX;
        for _ in 0..3 {
            let began = Instant::now();
            c.query(SUM).await.unwrap();
            alone = alone.min(began.elapsed());
        }
        let mut took = vec![];
        for n in [4, 60] {
            let over = Arc::new(AtomicBool::new(false));
            let read = crowd(addr, n, &body, &over).await;
            let (began, before) = (Instant::now(), read.load(SeqCst));
            // (The client that waits here gives up after 20 s.)
            let mut most = Duration::ZERO;
            for _ in 0..2 {
                let one = Instant::now();
                c.command(&[b"\x03", SUM.as_bytes()].concat()).await;
                // The first of its answer comes when all is computed.
                let there = tokio::time::timeout(Duration::from_secs(30), c.io.peek(&mut [0; 1])).await.is_ok();
                most = most.max(one.elapsed());
                if !there {
                    println!("{name}, {n} connections: no answer in 30 s");
                    break;
                }
                c.result().await;
            }
            took.push((n, most.as_secs_f64() / alone.as_secs_f64(), (read.load(SeqCst) - before) / 1024 / began.elapsed().as_millis().max(1) as usize));
            println!("{name}, {n} connections: {:.1} times as long as alone ({alone:?})", took.last().unwrap().1);
            over.store(true, SeqCst);
            if most > Duration::from_secs(29) {
                break;
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        println!("{name}: a join of {alone:?} takes, beside so many connections, so many times as long (and they read MB/s): {took:.1?}");
        all.push((name, took));
    }
    let round: Vec<_> = all.iter().filter(|(_, t)| t.iter().any(|t| t.1 > 5.0)).collect();
    assert!(round.is_empty(), "{round:.1?}");
}

/// A point read by a customer who asks every eleven seconds, beside another one's many connections with short statements.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn a_read_after_a_pause_beside_many_short_statements() {
    let (_node, addr) = one().await;
    let mut c = Client::connect(addr, "app.my-2").await;
    c.query("SELECT v FROM d.t WHERE id = 7").await.unwrap();
    let over = Arc::new(AtomicBool::new(false));
    let _read = crowd(addr, 300, b"\x03SELECT COUNT(*) FROM d.t a JOIN d.t b ON b.id <= 3 WHERE a.v + b.v = -1", &over).await;
    let mut took = vec![];
    for silent in [11_000, 200, 200, 11_000, 200] {
        tokio::time::sleep(Duration::from_millis(silent)).await;
        let began = Instant::now();
        c.query("SELECT v FROM d.t WHERE id = 7").await.unwrap();
        took.push((silent, began.elapsed()));
    }
    over.store(true, SeqCst);
    println!("beside 300 connections: (ms silent before, a point read) {took:?}");
}

/// `my-1` to `my-4` are one customer's, `my-5` another's.
struct Five(Users);

impl mysql_server::Catalog for Five {
    fn lookup<'a>(&'a self, db: &'a str, user: &'a str) -> futures::future::BoxFuture<'a, anyhow::Result<mysql_server::Known>> {
        self.0.lookup(db, user)
    }

    fn payer<'a>(&'a self, db: &'a str) -> futures::future::BoxFuture<'a, Option<budget::Who>> {
        Box::pin(async move { Some(budget::Who::new(if db == "my-5" { "b" } else { "a" }, db)) })
    }
}

/// Rows that are long calls: one customer has sixteen such statements in each of four databases, and another one has one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn long_calls_in_many_databases_of_one_customer_dont_stop_anothers() {
    let bucket = pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory");
    let store = kv_store::Store::new(tenant_log::Log::start("node", bucket, Default::default()).await.unwrap(), Default::default()).unwrap();
    for n in 1..=5 {
        store.create(&format!("mysql/my-{n}"), Duration::from_secs(3600)).await.unwrap();
    }
    let users = Users::default();
    let engine = mysql(store, &users);
    let memory = budget::Budget::new(budget::Share { node: 4 << 30, owner: 2 << 30, database: 1 << 30 });
    let node = mysql_server::Node::new(Config { memory, sleep_after: Duration::from_secs(600), ..quick() }, Arc::new(Five(users)), engine);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(node.serve_listener(listener, None));
    let numbers = (1..=2000).map(|n| format!("({n})")).collect::<Vec<_>>().join(", ");
    for n in 1..=5 {
        let mut c = Client::connect(addr, &format!("app.my-{n}")).await;
        for sql in ["CREATE DATABASE d", "CREATE TABLE d.s (n INT PRIMARY KEY)", &format!("INSERT INTO d.s VALUES {numbers}")] {
            c.query(sql).await.unwrap();
        }
    }
    let calls = |rows: usize| format!("SELECT SUM(LENGTH({}CONCAT(n, '\\''){})) FROM d.s WHERE n <= {rows}", "QUOTE(".repeat(18), ")".repeat(18));
    let mut b = Client::connect(addr, "app.my-5").await;
    let began = Instant::now();
    b.query(&calls(4)).await.unwrap();
    let alone = began.elapsed();
    let mut took = vec![];
    let mut many = vec![];
    for (databases, each) in [(1, 16), (4, 16)] {
        for n in 1..=databases {
            for _ in 0..each {
                let mut c = Client::connect(addr, &format!("app.my-{n}")).await;
                c.command(&[b"\x03", calls(2000).as_bytes()].concat()).await;
                many.push(c);
            }
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
        let began = Instant::now();
        b.command(&[b"\x03", calls(4).as_bytes()].concat()).await;
        let mut head = [0; 5];
        let first = tokio::time::timeout(Duration::from_secs(45), b.io.read_exact(&mut head)).await;
        took.push((databases * each, began.elapsed(), first.is_ok()));
        if databases == 1 {
            many.clear();
            tokio::time::sleep(Duration::from_secs(3)).await;
            b = Client::connect(addr, "app.my-5").await;
        }
    }
    println!("four rows of long calls: alone {alone:?}; beside another customer's (statements, how long, answered): {took:?}");
    assert!(took.iter().all(|t| t.1 < alone * 12 + Duration::from_secs(3)), "{took:?}");
}

/// A statement that waits for its turn, in a customer's own crowd: KILL, its time and its client's leaving end it, and its row is free.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn who_waits_for_a_turn_hears_all_that_ends_it() {
    let (_node, addr) = one().await;
    let long = "SELECT COUNT(*) FROM d.t a JOIN d.t b JOIN d.t c JOIN d.t e WHERE a.v + b.v + c.v + e.v = -1";
    let mut looks = Client::connect(addr, "app.my-1").await;
    let mut many = vec![];
    for _ in 0..100 {
        let mut c = Client::connect(addr, "app.my-1").await;
        c.command(&[b"\x03", long.as_bytes()].concat()).await;
        many.push(c);
    }
    let mut late = vec![];
    for how in ["KILL QUERY", "KILL", "its time", "close", "reset"] {
        let mut c = Client::connect(addr, "app.my-1").await;
        c.query("BEGIN").await.unwrap();
        c.query("SELECT v FROM d.t WHERE id = 1 FOR UPDATE").await.unwrap();
        if how == "its time" {
            c.query("SET max_execution_time = 1000").await.unwrap();
        }
        c.command(&[b"\x03", long.as_bytes()].concat()).await;
        tokio::time::sleep(Duration::from_millis(700)).await;
        let began = Instant::now();
        let id = c.id;
        let ended = match how {
            "KILL QUERY" | "KILL" => {
                looks.query(&format!("{how} {id}")).await.unwrap();
                let told = began.elapsed();
                let all = tokio::time::timeout(Duration::from_secs(15), c.recv()).await.unwrap();
                println!("{how}: said after {told:?}, and it ended after {:?} with {:?}", began.elapsed(), all.map(|p| p[0]));
                began.elapsed() - told
            }
            "its time" => {
                let mut last = vec![];
                while last.first() != Some(&0xff) {
                    last = c.recv().await.unwrap();
                }
                assert_eq!(error(&last).0, 3024);
                began.elapsed()
            }
            _ => {
                if how == "reset" {
                    socket2::SockRef::from(&c.io).set_linger(Some(Duration::ZERO)).unwrap();
                }
                drop(c);
                while looks.query("SELECT v FROM d.t WHERE id = 1 FOR UPDATE NOWAIT").await.is_err() {
                    assert!(began.elapsed() < Duration::from_secs(20));
                }
                began.elapsed()
            }
        };
        println!("{how}: {ended:?}");
        if ended > Duration::from_secs(3) {
            late.push((how, ended));
        }
        // (Its row is the next one's.)
        while looks.query("SELECT v FROM d.t WHERE id = 1 FOR UPDATE NOWAIT").await.is_err() && how != "KILL QUERY" && how != "its time" {}
    }
    assert!(late.is_empty(), "{late:?}");
}
