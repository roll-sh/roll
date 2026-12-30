//! A client that goes away while its statement only computes: nothing is sent that could fail. The statement ends, its
//! locks are free and its memory is given back, and whoever shares the worker has it meanwhile. (MySQL 8.4.13 goes on
//! until somebody uses KILL; only SLEEP and GET_LOCK look, every five seconds.)

use crate::common::*;
use mysql_server::{Config, Node};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// Those with long calls want all processors there are, and say how long something takes: one at a time.
pub static ALONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone, Copy, Debug)]
enum Way {
    Close,
    Reset,
    /// It says that it sends nothing more, and still listens.
    Half,
}

/// A node with one worker of its own, and what its clients make it keep.
struct Alone {
    runtime: Option<tokio::runtime::Runtime>,
    addr: SocketAddr,
    memory: Arc<budget::Budget>,
}

impl Drop for Alone {
    fn drop(&mut self) {
        self.runtime.take().unwrap().shutdown_background();
    }
}

async fn alone(tls: Option<tokio_rustls::TlsAcceptor>) -> Alone {
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let memory = budget::Budget::new(bytes(256 << 20));
    let cfg = Config { memory: memory.clone(), sleep_after: Duration::from_secs(60), ..quick() };
    let started = runtime.spawn(async move {
        let bucket = pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory");
        let store = kv_store::Store::new(tenant_log::Log::start("node", bucket, Default::default()).await.unwrap(), Default::default()).unwrap();
        store.create("mysql/my-1", Duration::from_secs(3600)).await.unwrap();
        let users = Arc::new(Users::default());
        let node = Node::new(cfg, users.clone(), mysql(store, &users));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(node.serve_listener(listener, tls));
        addr
    });
    Alone { addr: started.await.unwrap(), runtime: Some(runtime), memory }
}

const COMPUTE: [(&str, &str); 5] = [
    ("SELECT", "SELECT COUNT(*) FROM d.s a JOIN d.s b JOIN d.s c JOIN d.s e WHERE a.n + b.n + c.n + e.n = -1"),
    ("SELECT that keeps much", "SELECT COUNT(DISTINCT a.n, b.n, c.n, REPEAT('x', 100)) FROM d.s a JOIN d.s b JOIN d.s c"),
    ("UPDATE", "UPDATE d.t SET v = v + 1 WHERE id >= 1 AND (SELECT COUNT(*) FROM d.s a JOIN d.s b JOIN d.s c JOIN d.s e WHERE a.n + b.n + c.n + e.n = -t.id) = 0"),
    ("CALL", "CALL d.p()"),
    ("sixty tables", "sixty"),
];

/// How long after its client went a statement ended, its row was free and its memory back, and the longest that another
/// connection waited for a row meanwhile. `None`: not in `most`.
async fn goes<S: AsyncRead + AsyncWrite + Unpin>(node: &Alone, mut c: Client<S>, tcp: impl Fn(&S) -> &TcpStream, sql: &str, way: Way, most: Duration) -> ([Option<Duration>; 3], Duration) {
    let (mut looks, mut locks) = (Client::connect(node.addr, "app.my-1").await, Client::connect(node.addr, "app.my-1").await);
    looks.query("SELECT v FROM d.t WHERE id = 3").await.unwrap();
    let before = node.memory.held();
    let id = c.id;
    let there = format!("SELECT COUNT(*) FROM performance_schema.processlist WHERE ID = {id} AND COMMAND <> 'Sleep'");
    c.query("BEGIN").await.unwrap();
    c.query("SELECT v FROM d.t WHERE id = 1 FOR UPDATE").await.unwrap();
    c.command(&[b"\x03", sql.as_bytes()].concat()).await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(looks.query(&there).await.unwrap(), ["1"], "it is over already: {sql}");
    let held = node.memory.held();
    if let Way::Reset = way {
        socket2::SockRef::from(tcp(&c.io)).set_linger(Some(Duration::ZERO)).unwrap();
    }
    let began = Instant::now();
    let mut half = None;
    match way {
        Way::Half => {
            c.io.shutdown().await.unwrap();
            half = Some(c);
        }
        _ => drop(c),
    }
    let (mut after, mut longest) = ([None; 3], Duration::ZERO);
    while after.contains(&None) && began.elapsed() < most {
        let asked = Instant::now();
        looks.query("SELECT v FROM d.t WHERE id = 3").await.unwrap();
        longest = longest.max(asked.elapsed());
        if after[0].is_none() && looks.query(&there).await.unwrap() == ["0"] {
            after[0] = Some(began.elapsed());
        }
        if after[1].is_none() && locks.query("SELECT v FROM d.t WHERE id = 1 FOR UPDATE NOWAIT").await.is_ok() {
            after[1] = Some(began.elapsed());
        }
        if after[2].is_none() && node.memory.held() <= before + (64 << 10) {
            after[2] = Some(began.elapsed());
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    println!("{way:?}: it ended after {:?}, its row was free after {:?}, and its {} KB back after {:?}; another waited {longest:?} at most", after[0], after[1], held.saturating_sub(before) >> 10, after[2]);
    if after.contains(&None) {
        // The next one needs its row.
        let _ = looks.query(&format!("KILL {id}")).await;
        while looks.query(&there).await.unwrap() == ["1"] {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    if let Some(mut c) = half {
        // Nothing comes any more, not half an answer either.
        if after[0].is_some() {
            assert_eq!(c.recv().await, None);
        }
    }
    (after, longest)
}

async fn prepared(node: &Alone) {
    let mut c = Client::connect(node.addr, "app.my-1").await;
    let numbers: Vec<String> = (1..=300).map(|n| format!("({n})")).collect();
    for sql in ["CREATE DATABASE d", "CREATE TABLE d.t (id INT PRIMARY KEY, v BIGINT)", "INSERT INTO d.t VALUES (1, 0), (2, 0), (3, 0)", "CREATE TABLE d.s (n INT PRIMARY KEY)", &format!("INSERT INTO d.s VALUES {}", numbers.join(", ")), "CREATE PROCEDURE d.p() BEGIN SET @x = 0; WHILE 1 DO SET @x = @x + 1; END WHILE; END"] {
        c.query(sql).await.unwrap();
    }
}

/// Those that ended later than `soon` after their client went, or held up others for a second.
async fn all(texts: &[(&str, &str)], soon: Duration) -> Vec<String> {
    let (acceptor, connector) = tls_ends();
    let node = alone(Some(acceptor)).await;
    prepared(&node).await;
    let sixty = format!("SELECT COUNT(*) FROM d.s z {}", (0..60).map(|i| format!("JOIN d.s a{i}")).collect::<Vec<_>>().join(" "));
    let mut late = Vec::new();
    for (name, sql) in texts {
        let sql = if *sql == "sixty" { &sixty } else { *sql };
        for way in [Way::Close, Way::Reset, Way::Half] {
            for tls in [false, true] {
                print!("{name}, TLS {tls}, ");
                let most = soon * 2;
                let (after, longest) = if tls {
                    let c = with_tls(TcpStream::connect(node.addr).await.unwrap(), connector.clone(), "app.my-1", None).await;
                    goes(&node, c, |io| io.get_ref().0, sql, way, most).await
                } else {
                    goes(&node, Client::connect(node.addr, "app.my-1").await, |io| io, sql, way, most).await
                };
                if after.iter().any(|a| a.is_none_or(|a| a > soon)) || longest > Duration::from_secs(1) {
                    late.push(format!("{name}, TLS {tls}, {way:?}: {after:?}, others {longest:?}"));
                }
            }
        }
    }
    late
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_statement_that_computes_ends_with_its_client() {
    let _alone = ALONE.lock().await;
    let late = all(&COMPUTE, Duration::from_secs(2)).await;
    assert!(late.is_empty(), "{late:#?}");
}

/// Rows whose texts double: each is some long calls.
fn long_calls(from: &str) -> String {
    format!("SELECT SUM(LENGTH({}CONCAT(n, '\\''){})) FROM {from}", "QUOTE(".repeat(20), ")".repeat(20))
}

/// So soon one of those has ended when its client went: after the call it is in, which takes a debug build on a slow machine up to a
/// second, and what else has the processors. By itself it would go on for much longer.
const CALLS_SOON: Duration = Duration::from_secs(8);

/// Rows that are one long call after the other: such a statement keeps its thread, and others go on on another one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_statement_in_long_calls_ends_with_its_client() {
    let _alone = ALONE.lock().await;
    let changes = format!("UPDATE d.t SET v = ({}) WHERE id >= 1", long_calls("d.s WHERE n > t.id"));
    let late = all(&[("SELECT of long calls", &long_calls("d.s")), ("UPDATE of long calls", &changes)], CALLS_SOON).await;
    assert!(late.is_empty(), "{late:#?}");
}

/// And one that waits for a row somebody has locked, to write there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_statement_that_waits_to_write_ends_with_its_client() {
    let node = alone(None).await;
    prepared(&node).await;
    let mut has = Client::connect(node.addr, "app.my-1").await;
    has.query("BEGIN").await.unwrap();
    has.query("SELECT v FROM d.t WHERE id = 2 FOR UPDATE").await.unwrap();
    for way in [Way::Close, Way::Reset, Way::Half] {
        let c = Client::connect(node.addr, "app.my-1").await;
        let (after, _) = goes(&node, c, |io| io, "INSERT INTO d.t VALUES (9, 0), (2, 0)", way, Duration::from_secs(5)).await;
        assert!(after.iter().all(|a| a.is_some_and(|a| a < Duration::from_secs(2))), "{way:?}: {after:?}");
        assert_eq!(Client::connect(node.addr, "app.my-1").await.query("SELECT COUNT(*) FROM d.t WHERE id = 9").await.unwrap(), ["0"]);
    }
}

/// What such a client had committed stays, and the rest is undone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_a_client_that_went_had_committed_stays() {
    let _alone = ALONE.lock().await;
    let node = alone(None).await;
    prepared(&node).await;
    let mut looks = Client::connect(node.addr, "app.my-1").await;
    looks.query(&format!("CREATE PROCEDURE d.q() BEGIN START TRANSACTION; INSERT INTO d.t VALUES (10, 0); COMMIT; START TRANSACTION; INSERT INTO d.t VALUES (11, 0); {} INTO @x; COMMIT; END", long_calls("d.s"))).await.unwrap();
    let mut c = Client::connect(node.addr, "app.my-1").await;
    c.command(b"\x03CALL d.q()").await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(looks.query("SELECT v FROM d.t WHERE id = 11 FOR UPDATE NOWAIT").await.unwrap_err().0, 3572);
    drop(c);
    until("its memory is back", || node.memory.held() < 1 << 20).await;
    // (Its rows are free a little later than that.)
    let began = Instant::now();
    let left = loop {
        match looks.query("SELECT GROUP_CONCAT(id ORDER BY id) FROM d.t FOR UPDATE NOWAIT").await {
            Err((3572, _)) if began.elapsed() < Duration::from_secs(5) => tokio::time::sleep(Duration::from_millis(5)).await,
            left => break left.unwrap(),
        }
    };
    assert_eq!(left, ["1,2,3,10"]);
}

/// Who says nothing for as long as a call takes, or has sent more, or doesn't read its answer yet, is there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn who_waits_for_long_calls_or_sends_ahead_isnt_taken_for_gone() {
    let _alone = ALONE.lock().await;
    let (acceptor, connector) = tls_ends();
    let node = alone(Some(acceptor)).await;
    prepared(&node).await;
    async fn waits<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(mut c: Client<S>) {
        // (More than the server reads ahead, and than its socket takes.)
        let ahead = format!("SELECT LENGTH('{}')", "x".repeat(8 << 20));
        c.command(&[b"\x03", long_calls("d.s WHERE n < 12").as_bytes()].concat()).await;
        let mut sent = mysql_proto::Writer::default();
        sent.packet(|o| o.extend_from_slice(&[b"\x03", ahead.as_bytes()].concat()));
        let (mut r, mut w) = tokio::io::split(c.io);
        // (TLS keeps the end of it to itself until it is told to send.)
        let sends = tokio::spawn(async move { w.write_all(&sent.out).await.unwrap(); w.flush().await.unwrap(); w });
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let (mut raw, mut seen) = (Vec::new(), 0);
        // Two results of a column's count, its definition, a row and the end.
        while seen < 8 {
            // (Its calls alone take a debug build 12 to 15 s on a slow machine.)
            let n = tokio::time::timeout(Duration::from_secs(60), tokio::io::AsyncReadExt::read_buf(&mut r, &mut raw)).await.expect("an answer in time").unwrap();
            assert!(n > 0, "it was taken for gone after {seen} packets");
            let (mut at, mut all) = (0, 0);
            while raw.len() >= at + 4 && raw.len() >= at + 4 + u32::from_le_bytes([raw[at], raw[at + 1], raw[at + 2], 0]) as usize {
                assert_ne!(raw[at + 4], 0xff, "an error: {:?}", String::from_utf8_lossy(&raw[at + 5..]));
                at += 4 + u32::from_le_bytes([raw[at], raw[at + 1], raw[at + 2], 0]) as usize;
                all += 1;
            }
            seen = all;
        }
        assert!(raw.windows(7).any(|w| w == (8 << 20).to_string().as_bytes()));
        sends.await.unwrap();
    }
    let tls = with_tls(TcpStream::connect(node.addr).await.unwrap(), connector, "app.my-1", None).await;
    tokio::join!(waits(Client::connect(node.addr, "app.my-1").await), waits(tls));
}

/// Somebody waits in the middle of a statement for more memory than there is, and there is some: another one's command of 1 MB is
/// read all the same and answered. It stands in the same queue, but isn't one that begins again with a larger place.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_large_command_is_read_while_a_statement_waits_for_memory() {
    let _alone = ALONE.lock().await;
    let node = alone(None).await;
    let mut c = [(); 3].map(|()| None);
    for one in &mut c {
        *one = Some(Client::connect(node.addr, "app.my-1").await);
    }
    let [a, b, s] = c.map(Option::unwrap);
    let (mut a, mut b, mut s) = (a, b, s);
    let list = (0..70_000).map(|n| n.to_string()).collect::<Vec<_>>().join(",");
    for sql in ["CREATE DATABASE d".to_string(), "CREATE TABLE d.plain (id INT PRIMARY KEY, s LONGTEXT)".into(), "CREATE TABLE d.fires (id INT PRIMARY KEY, s INT)".into(), format!("CREATE TRIGGER d.fires_i BEFORE INSERT ON d.fires FOR EACH ROW SET NEW.s = NEW.id IN ({list})")] {
        s.query(&sql).await.unwrap();
    }
    // 12 MB are left for all, and the trigger needs twice that.
    let mut others = node.memory.nothing(&budget::Who::new("others", "others"));
    others.must_grow(node.memory.share().node - node.memory.held() - (12 << 20));
    let waits = tokio::spawn(async move { a.query("INSERT INTO d.fires VALUES (1, 0)").await });
    let began = Instant::now();
    while !s.query("SELECT COUNT(*) FROM information_schema.processlist WHERE state = 'Waiting for memory'").await.unwrap().contains(&"1".to_string()) {
        if waits.is_finished() {
            panic!("it doesn't wait: {:?}", waits.await);
        }
        assert!(began.elapsed() < Duration::from_secs(5), "it isn't in the list");
    }
    let began = Instant::now();
    b.query(&format!("INSERT INTO d.plain VALUES (1, '{}')", "x".repeat(1 << 20))).await.unwrap();
    let took = began.elapsed();
    assert!(!waits.is_finished() && took < Duration::from_secs(3), "the command was read and answered after {took:?}");
    drop(others);
    waits.await.unwrap().unwrap();
}
