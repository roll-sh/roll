//! rv-wire: whose processor it is, on a node with one: ways around the share, and the first question after a pause.

mod common;

use common::*;
use mysql_server::Config;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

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
            c.query(sql).await.unwrap_or_else(|e| panic!("{db}, {}: {e:?}", &sql[..sql.len().min(40)]));
        }
    }
    (One(Some(runtime)), addr)
}

const SUM: &str = "SELECT COUNT(*) FROM d.t a JOIN d.t b WHERE a.v + b.v = -1";

/// The other customer's many connections, which send the same again and again and read whatever comes.
async fn crowd(addr: SocketAddr, n: usize, body: &[u8], over: &Arc<AtomicBool>) -> Arc<AtomicUsize> {
    let read = Arc::new(AtomicUsize::new(0));
    let mut there = vec![];
    for k in 0..n {
        let began = Instant::now();
        let c = Client::with(tokio::net::TcpStream::connect(addr).await.unwrap(), CAPS, "app.my-1", Some("d")).await;
        there.push(c.unwrap_or_else(|e| panic!("login {k} of {n} was refused after {:?}: {:?}", began.elapsed(), error(&e))));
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

/// The node of these tests, made again and again, and 300 logins on it one after the other.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn a_fresh_node_lets_everybody_in() {
    let n = std::env::var("ROLL_TIMES").map_or(3, |n| n.parse().unwrap());
    for _ in 0..n {
        let (_node, addr) = one().await;
        let over = Arc::new(AtomicBool::new(false));
        crowd(addr, 300, b"\x03SELECT 1 + 1", &over).await;
        over.store(true, SeqCst);
    }
}

/// The only client of a database goes, and the next one comes while it is unloaded, at any moment of that.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_comes_while_a_database_is_unloaded_gets_in() {
    let mut all = vec![];
    let (began, lasts) = (Instant::now(), Duration::from_secs(std::env::var("ROLL_SECONDS").map_or(5, |n| n.parse().unwrap())));
    for k in 0..6u64 {
        let addr = two(quick()).await;
        for db in ["app.my-1", "app.my-2"] {
            all.push(tokio::spawn(async move {
                let mut c = Client::connect(addr, db).await;
                c.query("CREATE DATABASE d").await.unwrap();
                c.query("CREATE TABLE d.t (a INT)").await.unwrap();
                let (mut n, mut refused) = (0u64, vec![]);
                while began.elapsed() < lasts {
                    c.query("INSERT INTO d.t VALUES (1)").await.unwrap();
                    drop(c);
                    // (It is unloaded 40 ms after its last session, which ends a moment after its client.)
                    tokio::time::sleep(Duration::from_micros(38_000 + (n * 997 + k * 311) % 12_000)).await;
                    n += 1;
                    let asked = Instant::now();
                    c = loop {
                        match Client::with(tokio::net::TcpStream::connect(addr).await.unwrap(), CAPS, db, Some("d")).await {
                            Ok(c) => break c,
                            Err(e) => refused.push((n, asked.elapsed(), error(&e))),
                        }
                    };
                }
                (n, refused)
            }));
        }
    }
    let (mut times, mut refused) = (0, vec![]);
    for t in all {
        let (n, r) = t.await.unwrap();
        times += n;
        refused.extend(r);
    }
    println!("{times} logins beside an unloading, {} refused: {:?}", refused.len(), &refused[..refused.len().min(4)]);
    assert!(refused.is_empty());
}

/// Greeting, answer and check with ever new random numbers, without a server: all of them fit.
#[test]
fn every_nonce_and_number_lets_the_right_password_in() {
    use mysql_proto::auth;
    use mysql_proto::handshake::{Answer, Greeting};
    let rounds: u64 = std::env::var("ROLL_ROUNDS").map_or(20_000, |n| n.parse().unwrap());
    let all: Vec<_> = (0..4).map(|_| std::thread::spawn(move || {
        let (verifier, mut wrong) = (auth::verifier(PASSWORD), vec![]);
        let offered = mysql_proto::cap::SERVER;
        for _ in 0..rounds {
            let nonce = auth::nonce();
            let id = u32::from_le_bytes(roll_crypto::random_array()) >> 1 | 1;
            let mut w = mysql_proto::Writer::default();
            w.packet(|o| Greeting { version: "8.4.13", connection_id: id, nonce: &nonce, capabilities: offered, charset: 255 }.encode(o));
            let (its, seen) = greeting(&w.out[4..]);
            let sent = login(CAPS, "app.my-1", &scramble(PASSWORD, &seen), Some("d"), "caching_sha2_password");
            let fits = match Answer::decode(&sent, offered) {
                Ok(Answer::Login(l)) => its == id && l.user == "app.my-1" && l.database.as_deref() == Some("d") && auth::check(&verifier, &nonce, &l.auth),
                _ => false,
            };
            if !fits {
                wrong.push((id, nonce, sent));
            }
        }
        wrong
    })).collect();
    let wrong: Vec<_> = all.into_iter().flat_map(|t| t.join().unwrap()).collect();
    println!("{} of {} didn't fit: {:?}", wrong.len(), 4 * rounds, wrong.first());
    assert!(wrong.is_empty());
}

/// What somebody has just made is there for the next client, though the database is unloaded in between; on ever new nodes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_database_just_made_lets_the_next_client_in() {
    let lasts = Duration::from_secs(std::env::var("ROLL_SECONDS").map_or(5, |n| n.parse().unwrap()));
    let began = Instant::now();
    let all: Vec<_> = (0..8u64).map(|k| tokio::spawn(async move {
        let (mut n, mut refused) = (0u64, vec![]);
        while began.elapsed() < lasts {
            let addr = two(Config { cores: budget::cores::Cores::new(1), sleep_after: Duration::from_secs(600), ..quick() }).await;
            let mut c = Client::connect(addr, "app.my-1").await;
            let wide = (0..100).map(|n| format!("column_{n} VARCHAR(20) DEFAULT 'something {n}'")).collect::<Vec<_>>().join(", ");
            for sql in ["CREATE DATABASE d", "CREATE TABLE d.t (id INT PRIMARY KEY, v INT)", "INSERT INTO d.t VALUES (1, 1), (2, 2)", &format!("CREATE TABLE d.wide ({wide})")] {
                c.query(sql).await.unwrap();
            }
            drop(c);
            tokio::time::sleep(Duration::from_micros((n * 7919 + k * 1009) % 120_000)).await;
            for _ in 0..12 {
                let asked = Instant::now();
                if let Err(e) = Client::with(tokio::net::TcpStream::connect(addr).await.unwrap(), CAPS, "app.my-1", Some("d")).await {
                    refused.push((n, asked.elapsed(), error(&e)));
                }
            }
            n += 1;
        }
        (n, refused)
    })).collect();
    let (mut nodes, mut refused) = (0, vec![]);
    for t in all {
        let (n, r) = t.await.unwrap();
        nodes += n;
        refused.extend(r);
    }
    println!("{nodes} new nodes with 12 logins each, {} refused: {:?}", refused.len(), &refused[..refused.len().min(4)]);
    assert!(refused.is_empty());
}

/// As many sorts at once as the node has places, by one customer: they end, and another customer's join does too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn as_many_sorts_as_places_dont_stop_the_node() {
    let mut stuck = vec![];
    for places in [1usize, 4] {
        let addr = two(Config { cores: budget::cores::Cores::new(places), sleep_after: Duration::from_secs(600), ..quick() }).await;
        for db in ["app.my-1", "app.my-2"] {
            let mut c = Client::connect(addr, db).await;
            let rows = (1..=400).map(|n| format!("({n}, {n})")).collect::<Vec<_>>().join(", ");
            for sql in ["CREATE DATABASE d", "CREATE TABLE d.t (id INT PRIMARY KEY, v INT)", &format!("INSERT INTO d.t VALUES {rows}")] {
                c.query(sql).await.unwrap();
            }
        }
        let sort = "SELECT COUNT(*) FROM (SELECT a.id FROM d.t a JOIN d.t b ON b.id <= 50 ORDER BY REVERSE(CONCAT(a.id * 7919 % 1000, b.id)) LIMIT 15000) q";
        let mut sorts = vec![];
        for _ in 0..3 * places {
            let mut c = Client::connect(addr, "app.my-1").await;
            c.command(&[b"\x03", sort.as_bytes()].concat()).await;
            sorts.push(c);
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
        let mut other = Client::connect(addr, "app.my-2").await;
        other.command(&[b"\x03", SUM.as_bytes()].concat()).await;
        let began = Instant::now();
        let join = tokio::time::timeout(Duration::from_secs(15), other.io.peek(&mut [0; 1])).await.is_ok();
        let took = began.elapsed();
        let mut ended = 0;
        for c in &mut sorts {
            ended += tokio::time::timeout(Duration::from_millis(500), c.io.peek(&mut [0; 1])).await.is_ok() as usize;
        }
        println!("{places} places: {ended} of {} sorts have ended after {:?}; another customer's join: {join} after {took:?}", sorts.len(), began.elapsed() + Duration::from_secs(3));
        if !join || ended < sorts.len() {
            stuck.push(places);
        }
    }
    assert!(stuck.is_empty(), "the node stands still with so many places: {stuck:?}");
}

/// `connections` of `owners` customers in long calls on so many places, every so manieth sorts instead. Then the clients that wait, one of
/// another customer, and what its sort and its join take alone.
async fn beside_long_calls(places: usize, owners: usize, connections: usize, sorts: usize) -> (Vec<Client>, Client, [Duration; 2]) {
    let memory = budget::Budget::new(budget::Share { node: 6 << 30, owner: 2 << 30, database: 1 << 30 });
    let addr = several(Config { cores: budget::cores::Cores::new(places), memory, sleep_after: Duration::from_secs(600), ..quick() }, owners + 1).await;
    let rows = (1..=3000).map(|n| format!("({n}, {})", n * 7919 % 3001)).collect::<Vec<_>>().join(", ");
    for n in 1..=owners + 1 {
        let mut c = Client::connect(addr, &format!("app.my-{n}")).await;
        for sql in ["CREATE DATABASE d", "CREATE TABLE d.t (id INT PRIMARY KEY, v INT)", &format!("INSERT INTO d.t VALUES {rows}")] {
            c.query(sql).await.unwrap();
        }
    }
    let calls = format!("SELECT SUM(LENGTH({}CONCAT(id, '\\''){})) FROM d.t", "QUOTE(".repeat(18), ")".repeat(18));
    let mut other = Client::connect(addr, &format!("app.my-{}", owners + 1)).await;
    let mut alone = [Duration::MAX; 2];
    for (sql, least) in [SORT, JOIN].into_iter().zip(&mut alone) {
        for _ in 0..3 {
            let began = Instant::now();
            other.query(sql).await.unwrap();
            *least = began.elapsed().min(*least);
        }
    }
    let mut many = vec![];
    for k in 0..connections {
        let mut c = Client::connect(addr, &format!("app.my-{}", k % owners + 1)).await;
        c.command(&[&b"\x03"[..], if sorts > 0 && k % sorts == 0 { SORT.as_bytes() } else { calls.as_bytes() }].concat()).await;
        many.push(c);
    }
    tokio::time::sleep(Duration::from_secs(4)).await;
    (many, other, alone)
}

const SORT: &str = "SELECT COUNT(*) FROM (SELECT v FROM d.t ORDER BY v DESC, id LIMIT 2900) q";
const JOIN: &str = "SELECT COUNT(*) FROM d.t a JOIN d.t b ON b.id <= 40 WHERE a.v + b.v = -1";

/// Six hundred connections of six customers in long calls, and sorts beside: those hold a place while they look for a thread, and the
/// calls hold threads while they wait for a place. Another customer's sort and join still end. (How soon is the next test's.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn long_calls_dont_take_all_threads_from_sorts() {
    let (_many, mut other, alone) = beside_long_calls(2, 6, 600, 5).await;
    let threads = std::fs::read_dir("/proc/self/task").unwrap().count();
    for (sql, alone) in [SORT, JOIN].into_iter().zip(alone) {
        let began = Instant::now();
        other.command(&[b"\x03", sql.as_bytes()].concat()).await;
        assert!(tokio::time::timeout(Duration::from_secs(150), other.io.peek(&mut [0; 1])).await.is_ok(), "{threads} threads, and no answer: {sql}");
        other.result().await;
        println!("{threads} threads; alone {alone:?}, beside 600 connections {:?}: {sql}", began.elapsed());
    }
}

/// How much of the processors a customer gets who joins without a pause, beside others in long calls. To be run optimised:
/// `ROLL_PLACES=2 cargo test --release -p mysql-server --test review8 -- --ignored --exact who_joins_beside_long_calls_gets_a_fair_share --nocapture`
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement"]
async fn who_joins_beside_long_calls_gets_a_fair_share() {
    let places = std::env::var("ROLL_PLACES").map_or(2, |p| p.parse().unwrap());
    let mut less = vec![];
    for (owners, connections) in [(6, 12), (30, 60)] {
        let (_many, mut other, [_, alone]) = beside_long_calls(places, owners, connections, 0).await;
        let (began, mut took) = (Instant::now(), vec![]);
        while began.elapsed() < Duration::from_secs(20) {
            let one = Instant::now();
            // (The test's client itself waits 20 s for an answer.)
            other.command(&[b"\x03", JOIN.as_bytes()].concat()).await;
            assert!(tokio::time::timeout(Duration::from_secs(100), other.io.peek(&mut [0; 1])).await.is_ok(), "no answer within 100 s");
            other.result().await;
            took.push(one.elapsed());
        }
        let all: Duration = took.iter().sum();
        let (share, fair) = (alone.as_secs_f64() * took.len() as f64 / all.as_secs_f64(), (places as f64 / (owners + 1) as f64).min(1.0));
        took.sort();
        println!("{places} places, {owners} customers with {connections} connections in long calls: a join takes {alone:?} alone, beside them {:?} (median of {}, longest {:?}); {share:.3} of a processor, fair is {fair:.3}", took[took.len() / 2], took.len(), took[took.len() - 1]);
        if share < fair / 3.0 {
            less.push((owners, share, fair));
        }
    }
    assert!(less.is_empty(), "(customers in long calls, share, fair): {less:?}");
}

/// Six hundred connections of six customers call a function on a megabyte of text, again and again: that is never an error, however many
/// wait. They hold threads while they wait for a place, and a sort holds a place while it looks for a thread: another customer's sort and
/// join still end.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn short_calls_are_no_error_and_leave_threads_for_sorts() {
    let memory = budget::Budget::new(budget::Share { node: 6 << 30, owner: 2 << 30, database: 1 << 30 });
    let addr = several(Config { cores: budget::cores::Cores::new(2), memory, sleep_after: Duration::from_secs(600), ..quick() }, 7).await;
    let rows = (1..=3000).map(|n| format!("({n}, {})", n * 7919 % 3001)).collect::<Vec<_>>().join(", ");
    for n in 1..=7 {
        let mut c = Client::connect(addr, &format!("app.my-{n}")).await;
        for sql in ["CREATE DATABASE d", "CREATE TABLE d.t (id INT PRIMARY KEY, v INT)", &format!("INSERT INTO d.t VALUES {rows}")] {
            c.query(sql).await.unwrap();
        }
    }
    let (ended, errors, over) = (Arc::new(AtomicUsize::new(0)), Arc::new(std::sync::Mutex::new(vec![])), Arc::new(std::sync::atomic::AtomicBool::new(false)));
    let mut all = tokio::task::JoinSet::new();
    for k in 0..600 {
        let mut c = Client::connect(addr, &format!("app.my-{}", k % 6 + 1)).await;
        let (ended, errors, over) = (ended.clone(), errors.clone(), over.clone());
        all.spawn(async move {
            while !over.load(SeqCst) {
                c.command(b"\x03SELECT SUM(LENGTH(QUOTE(REPEAT(CHAR(97 + id % 2), 1100000)))) FROM d.t WHERE id <= 2").await;
                // (The test's client itself waits 20 s for an answer.)
                if tokio::time::timeout(Duration::from_secs(300), c.io.peek(&mut [0; 1])).await.is_err() {
                    return;
                }
                let r = c.result().await;
                ended.fetch_add(1, SeqCst);
                if let Some(e) = r.iter().find(|p| p[0] == 0xff) {
                    errors.lock().unwrap().push(error(e));
                }
            }
        });
    }
    tokio::time::sleep(Duration::from_secs(8)).await;
    let mut most = 0;
    let mut other = Client::connect(addr, "app.my-7").await;
    for sql in [SORT, JOIN, SORT, JOIN] {
        let began = Instant::now();
        other.command(&[b"\x03", sql.as_bytes()].concat()).await;
        let there = tokio::time::timeout(Duration::from_secs(60), other.io.peek(&mut [0; 1])).await.is_ok();
        most = most.max(std::fs::read_dir("/proc/self/task").unwrap().count());
        println!("another customer's {} beside them: {there} after {:.1?}; {most} threads", &sql[7..30], began.elapsed());
        assert!(there, "{most} threads, and no answer: {sql}");
        other.result().await;
    }
    // And what everybody does most.
    let (began, mut reads) = (Instant::now(), vec![]);
    while began.elapsed() < Duration::from_secs(50) {
        let one = Instant::now();
        other.query("SELECT v FROM d.t WHERE id = 7").await.unwrap();
        reads.push(one.elapsed());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    reads.sort();
    println!("{} point reads beside them: half under {:.1?}, 99% under {:.1?}, the longest {:.1?}", reads.len(), reads[reads.len() / 2], reads[reads.len() * 99 / 100], reads[reads.len() - 1]);
    over.store(true, SeqCst);
    let errors = errors.lock().unwrap();
    println!("{} of the calls' statements ended, {} with an error; {most} threads at most", ended.load(SeqCst), errors.len());
    assert!(errors.is_empty(), "{:?}", &errors[..errors.len().min(3)]);
    assert!(ended.load(SeqCst) > 20);
}

/// Of so many databases each so many are one customer's: `my-1` to `my-<n>` the first one's, and so on.
struct OfOne(Users, usize);

impl mysql_server::Catalog for OfOne {
    fn lookup<'a>(&'a self, db: &'a str, user: &'a str) -> futures::future::BoxFuture<'a, anyhow::Result<mysql_server::Known>> {
        self.0.lookup(db, user)
    }

    fn payer<'a>(&'a self, db: &'a str) -> futures::future::BoxFuture<'a, Option<budget::Who>> {
        let n: usize = db.trim_start_matches("my-").parse().unwrap();
        Box::pin(async move { Some(budget::Who::new(&format!("customer {}", (n - 1) / self.1), db)) })
    }
}

/// Some customers have sixteen statements in each of some databases that compute and wait for nothing, in calls that take long. Another
/// customer's statement with three such calls beside them: how long it takes, and alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement"]
async fn who_computes_long_calls_in_many_databases_leaves_turns_to_others() {
    let mut late = vec![];
    // (Each by itself, or what the one before leaves behind is measured too: `ROLL_CASE=2`.)
    let only: Option<usize> = std::env::var("ROLL_CASE").ok().map(|n| n.parse().unwrap());
    for (_, (customers, each)) in [(1, 4), (1, 10), (4, 4), (8, 4)].into_iter().enumerate().filter(|(n, _)| only.is_none_or(|o| o == *n)) {
        let databases = customers * each;
        let bucket = pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory");
        let store = kv_store::Store::new(tenant_log::Log::start("node", bucket, Default::default()).await.unwrap(), Default::default()).unwrap();
        for n in 1..=databases + 1 {
            store.create(&format!("mysql/my-{n}"), Duration::from_secs(3600)).await.unwrap();
        }
        let users = Users::default();
        let engine = mysql(store, &users);
        let memory = budget::Budget::new(budget::Share { node: 6 << 30, owner: 4 << 30, database: 1 << 30 });
        let node = mysql_server::Node::new(Config { cores: budget::cores::Cores::new(4), memory, sleep_after: Duration::from_secs(600), ..quick() }, Arc::new(OfOne(users, each)), engine);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let serves = tokio::spawn(node.serve_listener(listener, None));
        for n in 1..=databases + 1 {
            let mut c = Client::connect(addr, &format!("app.my-{n}")).await;
            for sql in ["CREATE DATABASE d", "CREATE TABLE d.s (n INT PRIMARY KEY)", "INSERT INTO d.s VALUES (1), (2), (3)"] {
                c.query(sql).await.unwrap();
            }
        }
        let long = format!("LENGTH({}CONCAT(a.n + b.n, '\\''){}) > 0", "QUOTE(".repeat(19), ")".repeat(19));
        let asks = format!("SELECT COUNT(*) FROM d.s a STRAIGHT_JOIN d.s b ON b.n < 2 AND {long}");
        let mut other = Client::connect(addr, &format!("app.my-{}", databases + 1)).await;
        let mut alone = Duration::MAX;
        for _ in 0..2 {
            let began = Instant::now();
            other.query(&asks).await.unwrap();
            alone = alone.min(began.elapsed());
        }
        let mut many = vec![];
        for k in 0..16 * databases {
            let mut c = Client::connect(addr, &format!("app.my-{}", k % databases + 1)).await;
            c.command(format!("\x03SELECT COUNT(*) FROM d.s a, d.s b, d.s c, d.s e, d.s f, d.s g WHERE {long}").as_bytes()).await;
            many.push(c);
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
        let began = Instant::now();
        // (What it says, too: an error would be a fast answer.)
        let answer = tokio::time::timeout(Duration::from_secs(150), PATIENCE.scope(Duration::from_secs(160), other.query(&asks))).await;
        let there = matches!(&answer, Ok(Ok(rows)) if *rows == ["3"]);
        let took = began.elapsed();
        println!("TURNS {customers} customers with {} statements in {each} databases each: another's takes {alone:.1?} alone, {took:.1?} beside them (the right answer: {there}, {answer:?})", 16 * each);
        if !there || took > alone * 8 + Duration::from_secs(3) {
            late.push((customers, each, alone, took));
        }
        drop(many);
        serves.abort();
    }
    assert!(late.is_empty(), "(customers, databases of each, alone, beside): {late:?}");
}

/// One customer's statements in calls of minutes (`databases`, statements in each), after so many seconds: another customer's with three
/// calls of a third of a second beside them, one that can begin again, one that can't, and one in a transaction with a lock.
async fn beside_calls_of_minutes(databases: usize, each: usize, after: u64, sql: &str) -> Vec<(&'static str, Result<Vec<String>, String>, Duration, Duration)> {
    let bucket = pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory");
    let store = kv_store::Store::new(tenant_log::Log::start("node", bucket, Default::default()).await.unwrap(), Default::default()).unwrap();
    for n in 1..=databases + 1 {
        store.create(&format!("mysql/my-{n}"), Duration::from_secs(3600)).await.unwrap();
    }
    let users = Users::default();
    let engine = mysql(store, &users);
    let memory = budget::Budget::new(budget::Share { node: 6 << 30, owner: 4 << 30, database: 1 << 30 });
    let node = mysql_server::Node::new(Config { cores: budget::cores::Cores::new(4), memory, sleep_after: Duration::from_secs(600), ..quick() }, Arc::new(OfOne(users, databases)), engine);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(node.serve_listener(listener, None));
    for n in 1..=databases + 1 {
        let mut c = Client::connect(addr, &format!("app.my-{n}")).await;
        for sql in ["CREATE DATABASE d", "CREATE TABLE d.s (n INT PRIMARY KEY, v INT)", "INSERT INTO d.s VALUES (1, 0), (2, 0), (3, 0)"] {
            c.query(sql).await.unwrap();
        }
    }
    let long = format!("LENGTH({}CONCAT(a.n, '\\''){})", "QUOTE(".repeat(19), ")".repeat(19));
    let asks = [
        ("can begin again", format!("SELECT COUNT(*) FROM d.s a WHERE {long} > 0")),
        ("can't", format!("SELECT @x := a.n, IF(a.n = 1, 1, {long} > 0) FROM d.s a")),
        ("changes, in a transaction with a lock", format!("UPDATE d.s a SET a.v = {long} > 0")),
    ];
    let mut other = Client::connect(addr, &format!("app.my-{}", databases + 1)).await;
    let mut alone = vec![];
    for (_, ask) in &asks {
        let began = Instant::now();
        other.query(ask).await.unwrap();
        alone.push(began.elapsed());
    }
    other.query("UPDATE d.s SET v = 0").await.unwrap();
    let mut many = vec![];
    for k in 0..each * databases {
        many.push(Client::connect(addr, &format!("app.my-{}", k % databases + 1)).await);
    }
    // One that has had a turn when they come.
    let mut before = Client::connect(addr, &format!("app.my-{}", databases + 1)).await;
    // (Of all three tables' columns, or it's computed three times and not twenty-seven.)
    let calls = format!("SELECT COUNT(*) FROM d.s a JOIN d.s b JOIN d.s c WHERE {} > 0", long.replace("a.n", "a.n + b.n + c.n"));
    let began = Instant::now();
    before.query(&calls).await.unwrap();
    let (alone_before, began) = (began.elapsed(), Instant::now());
    let had = tokio::spawn(async move {
        let answer = tokio::time::timeout(Duration::from_secs(150), PATIENCE.scope(Duration::from_secs(200), before.query(&calls))).await;
        (answer.map_or_else(|_| Err("no answer".into()), |a| a.map_err(|e| format!("{e:?}"))), began.elapsed())
    });
    tokio::time::sleep(Duration::from_secs(1)).await;
    for c in &mut many {
        c.command(format!("\x03{sql}").as_bytes()).await;
    }
    tokio::time::sleep(Duration::from_secs(after)).await;
    let mut out = vec![];
    let mut errors = vec![];
    for _ in 0..if each > 32 { 20 } else { 0 } {
        errors.extend(PATIENCE.scope(Duration::from_secs(120), other.query(&asks[1].1)).await.err());
    }
    println!("MINUTES of twenty that can't begin again {} have an error: {:?}", errors.len(), errors.first());
    for ((what, ask), alone) in asks.iter().zip(alone) {
        if what.starts_with("changes") {
            other.query("BEGIN").await.unwrap();
            other.query("UPDATE d.s SET v = 1 WHERE n = 1").await.unwrap();
        }
        let began = Instant::now();
        let answer = match tokio::time::timeout(Duration::from_secs(100), PATIENCE.scope(Duration::from_secs(120), other.query(ask))).await {
            Ok(answer) => answer.map_err(|e| format!("{e:?}")),
            Err(_) => {
                // (It isn't asked again while it computes.)
                out.push((*what, Err("no answer".into()), alone, began.elapsed()));
                break;
            }
        };
        out.push((*what, answer, alone, began.elapsed()));
    }
    // Whether there were as many as may wait: the rest has heard so.
    let mut refused = 0;
    for c in &mut many {
        if tokio::time::timeout(Duration::from_millis(1), c.io.peek(&mut [0; 1])).await.is_ok() {
            refused += matches!(c.result().await.last(), Some(p) if p[0] == 0xff && error(p).0 == 1041) as usize;
        }
    }
    println!("MINUTES {refused} of the {} have heard 1041", many.len());
    let (answer, took) = had.await.unwrap();
    out.push(("had a turn before they came, with 27 calls", answer, alone_before, took));
    out
}

/// A call that takes a fifth of a second for the first row, and minutes for others.
fn minutes(first: usize) -> String {
    let list = |v: u8| format!("CONCAT('[', REPEAT('[{v}],', IF(a.n = 1, {first}, 20000)), '[{v}]]')");
    format!("JSON_OVERLAPS({}, {})", list(1), list(2))
}

fn told(case: &str, out: Vec<(&'static str, Result<Vec<String>, String>, Duration, Duration)>) {
    let mut bad = vec![];
    for (what, answer, alone, took) in out {
        println!("MINUTES {case}, another's that {what}: {alone:.1?} alone, {took:.1?} beside them: {}", answer.as_ref().map_or_else(|e| e.clone(), |_| "ok".into()));
        if answer.is_err() || took > alone * 8 + Duration::from_secs(3) {
            bad.push(what);
        }
    }
    assert!(bad.is_empty(), "{case}: {bad:?}");
}

/// A customer has all of the node's turns, in calls that don't end for minutes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement"]
async fn calls_of_minutes_leave_others_a_turn() {
    told("80 in 5 databases", beside_calls_of_minutes(5, 16, 15, &format!("SELECT COUNT(*) FROM d.s a WHERE {}", minutes(1500))).await);
}

/// The same with more of them, who have waited for a turn in vain and hold the threads for calls without one too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement"]
async fn calls_of_minutes_that_got_no_turn_leave_others_a_thread() {
    told("256 in 8 databases", beside_calls_of_minutes(8, 32, 70, &format!("SELECT COUNT(*) FROM d.s a WHERE {}", minutes(1500))).await);
}

/// And with first calls that take minutes, of statements that can't begin again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement"]
async fn first_calls_of_minutes_leave_others_a_thread() {
    // (The first row has shown something before the second one's call: it can't begin again.)
    told("288 first calls in 3 databases", beside_calls_of_minutes(3, 96, 15, &format!("SELECT @x := a.n, {} FROM d.s a", minutes(10))).await);
}
