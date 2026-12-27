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
    let node = Node::new(Config { memory: memory.clone(), sleep_after, turn: Config::default().turn, ..quick() }, Arc::new(Two(users)), engine);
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

/// What comes until nothing more does.
async fn all_of(c: &mut Client) -> Vec<Vec<u8>> {
    let mut all = vec![];
    while let Ok(Some(p)) = tokio::time::timeout(Duration::from_millis(if all.is_empty() { 15_000 } else { 400 }), c.recv()).await {
        all.push(p);
    }
    all
}

async fn prepare(c: &mut Client, sql: &str) -> u32 {
    c.command(&[b"\x16", sql.as_bytes()].concat()).await;
    let all = all_of(c).await;
    assert_eq!(all[0][0], 0, "{sql}: {:?}", error(&all[0]));
    u32::from_le_bytes(all[0][1..5].try_into().unwrap())
}

/// COM_STMT_EXECUTE with these texts, but for those that were sent ahead.
fn execute(id: u32, cursor: bool, params: &[Option<&[u8]>]) -> Vec<u8> {
    let mut body = [&[0x17][..], &id.to_le_bytes(), &[cursor as u8, 1, 0, 0, 0, 0, 1]].concat();
    params.iter().for_each(|_| body.extend([0xfd, 0]));
    params.iter().flatten().for_each(|p| mysql_proto::wire::put_lenenc_bytes(&mut body, p));
    body
}

async fn ahead(c: &mut Client, id: u32, param: u16, value: &[u8]) {
    for piece in value.chunks(MB) {
        c.command(&[&[0x18][..], &id.to_le_bytes(), &param.to_le_bytes(), piece].concat()).await;
    }
}

/// As on a node of 8 GB.
fn eight() -> Arc<Budget> {
    Budget::new(Share { node: 512 * MB, owner: 128 * MB, database: 96 * MB })
}

/// Large values in many connections: all of it is given back, however it ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn large_values_are_given_back_however_it_ends() {
    let dir = tempfile::tempdir().unwrap();
    let memory = eight();
    let addr = node(&memory, Duration::from_secs(60), dir.path()).await;
    let mut admin = Client::connect(addr, "app.my-1").await;
    admin.query("SELECT 1").await.unwrap();
    let value = vec![b'x'; 6 * MB];
    let mut kept = vec![];
    for early in [false, true] {
        for how in ["error", "refused", "kill", "leave", "reset", "close", "reset connection", "leave in a packet", "kill in a packet"] {
            let (held, before) = (memory.held(), LIVE.load(SeqCst));
            let mut all = vec![];
            for _ in 0..4 {
                let mut c = Client::connect(addr, "app.my-1").await;
                let id = prepare(&mut c, if how == "error" { "SELECT LENGTH(?), (SELECT 1 UNION SELECT 2)" } else { "SELECT SLEEP(20), LENGTH(?)" }).await;
                if early {
                    ahead(&mut c, id, 0, &value).await;
                }
                let run = execute(if how == "refused" { id + 9 } else { id }, false, &[(!early).then_some(&value[..])]);
                match how {
                    "error" | "refused" | "kill" | "leave" => c.command(&run).await,
                    "leave in a packet" | "kill in a packet" => {
                        let half = [&(run.len().max(6 * MB) as u32).to_le_bytes()[..3], &[0], &value[..3 * MB]].concat();
                        tokio::io::AsyncWriteExt::write_all(&mut c.io, &half).await.unwrap();
                    }
                    "reset" => c.command(&[&[0x1a][..], &id.to_le_bytes()].concat()).await,
                    "close" => c.command(&[&[0x19][..], &id.to_le_bytes()].concat()).await,
                    _ => c.command(b"\x1f").await,
                }
                all.push(c);
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
            let most = memory.held() / MB;
            for c in &mut all {
                match how {
                    "error" | "refused" => assert!(all_of(c).await.iter().any(|p| p[0] == 0xff)),
                    "kill" | "kill in a packet" => drop(admin.query(&format!("KILL {}", c.id)).await.unwrap()),
                    _ => {}
                }
            }
            // (What was sent ahead for a statement stays until it runs or goes.)
            if how.starts_with("leave") || (early && how == "refused") {
                all.clear();
            }
            let mut left = (0, 0);
            for _ in 0..60 {
                left = (memory.held() as isize - held as isize, LIVE.load(SeqCst) - before);
                if left.0 < MB as isize && left.1 < 2 * MB as isize {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            println!("ahead: {early}, {how}: {most} MB counted, {} KB and {} KB there afterwards", left.0 >> 10, left.1 >> 10);
            if left.0 >= MB as isize || left.1 >= 2 * MB as isize {
                kept.push((early, how, left));
            }
        }
    }
    assert!(kept.is_empty(), "{kept:?}");
}

/// What outlives an EXECUTE has a few bytes of it, not its packet.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nothing_of_an_execute_keeps_its_packet() {
    let dir = tempfile::tempdir().unwrap();
    let memory = eight();
    let addr = node(&memory, Duration::from_secs(60), dir.path()).await;
    let mut c = Client::connect(addr, "app.my-1").await;
    for sql in ["CREATE DATABASE d", "USE d", "CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, s VARCHAR(100), n INT)", "CREATE TEMPORARY TABLE u (s VARCHAR(100), n INT)", "CREATE PROCEDURE p(x TEXT, y LONGTEXT) SET @p = x, @q = LENGTH(y)"] {
        c.query(sql).await.unwrap();
    }
    let large = vec![b'x'; 15 * MB];
    let mut kept = vec![];
    for early in [false, true] {
        for (sql, cursor) in [
            ("SET @a = ?, @n = LENGTH(?)", false), ("CALL p(?, ?)", false), ("SELECT GET_LOCK(?, 0), LENGTH(?)", false), ("INSERT INTO u VALUES (?, LENGTH(?))", false),
            ("SELECT s, ?, LENGTH(?) FROM t", true), ("SELECT ?, LEFT(?, 5)", true), ("BEGIN", false), ("INSERT INTO t (s, n) VALUES (?, LENGTH(?))", false), ("INSERT INTO t (s, n) VALUES (LEFT(?, 3), LENGTH(?))", false),
            ("UPDATE t SET s = ? WHERE s <> ?", false), ("SELECT * FROM t WHERE s = ? OR s = ? FOR UPDATE", false),
        ] {
            if sql == "BEGIN" {
                c.query(sql).await.unwrap();
                continue;
            }
            let id = prepare(&mut c, sql).await;
            let (held, before) = (memory.held(), LIVE.load(SeqCst));
            if early {
                ahead(&mut c, id, 1, &large).await;
            }
            c.command(&execute(id, cursor, &[Some(b"small"), (!early).then_some(&large[..])])).await;
            let said = all_of(&mut c).await;
            assert!(!said.is_empty() && said.iter().all(|p| p.first() != Some(&0xff)), "{sql}: {:?}", said.iter().find(|p| p[0] == 0xff).map(|p| error(p)));
            let (counted, there) = (memory.held() as isize - held as isize, LIVE.load(SeqCst) - before);
            println!("ahead: {early}, {sql}: {} KB there, {} KB counted", there >> 10, counted >> 10);
            if there > 2 * MB as isize {
                kept.push((early, sql, there >> 20, counted >> 20));
            }
        }
        c.query("ROLLBACK").await.unwrap();
    }
    assert!(kept.is_empty(), "{kept:?}");
}

/// Clients that say a large packet comes, and send next to nothing of it: how long others of the database wait.
async fn stopped(clients: usize, says: u32, trickle: bool) -> (Duration, Duration, Result<Vec<String>, (u16, String)>, usize) {
    let dir = tempfile::tempdir().unwrap();
    let memory = eight();
    let addr = node(&memory, Duration::from_secs(60), dir.path()).await;
    let (mut own, mut other) = (Client::connect(addr, "app.my-1").await, Client::connect(addr, "app.my-2").await);
    let large = format!("SELECT LENGTH('{}')", "x".repeat(100 << 10));
    for c in [&mut own, &mut other] {
        c.query(&large).await.unwrap();
    }
    let mut stay = vec![];
    for _ in 0..clients {
        let mut c = Client::connect(addr, "app.my-1").await;
        let header = [&says.to_le_bytes()[..3], &[0, 3]].concat();
        tokio::io::AsyncWriteExt::write_all(&mut c.io, &header).await.unwrap();
        stay.push(tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(200)).await;
                if trickle && tokio::io::AsyncWriteExt::write_all(&mut c.io, b"x").await.is_err() {
                    return;
                }
            }
        }));
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let counted = memory.held() / MB;
    let began = std::time::Instant::now();
    let said = own.query(&large).await;
    let its = began.elapsed();
    // Each of them, not only the first.
    let again = std::time::Instant::now();
    own.query(&large).await.unwrap();
    println!("and the next one {:?}", again.elapsed());
    let began = std::time::Instant::now();
    other.query(&large).await.unwrap();
    let others = began.elapsed();
    println!("{clients} clients say {says} bytes come (trickling: {trickle}): {counted} MB counted; their database's 100 KB took {its:?} ({said:?}), another customer's {others:?}");
    stay.iter().for_each(|t| t.abort());
    (its, others, said, counted)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_that_stops_in_a_packet_doesnt_hold_up_the_others() {
    let (its, others, said, _) = stopped(1, 0xff_ffff, false).await;
    assert!(others < Duration::from_secs(1), "another customer waited {others:?}");
    assert!(said.is_ok() && its < Duration::from_secs(2), "{its:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_that_sends_a_byte_now_and_then_doesnt_hold_up_the_others() {
    let (its, others, said, _) = stopped(1, 0xff_ffff, true).await;
    assert!(others < Duration::from_secs(1), "another customer waited {others:?}");
    assert!(said.is_ok() && its < Duration::from_secs(2), "{its:?}");
}

/// Headers aren't memory.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn headers_dont_use_up_the_databases_memory() {
    let dir = tempfile::tempdir().unwrap();
    let memory = eight();
    let addr = node(&memory, Duration::from_secs(60), dir.path()).await;
    let (mut own, mut other) = (Client::connect(addr, "app.my-1").await, Client::connect(addr, "app.my-2").await);
    for sql in ["CREATE DATABASE d", "CREATE TABLE d.t (id INT AUTO_INCREMENT PRIMARY KEY, s TEXT)"] {
        own.query(sql).await.unwrap();
    }
    let mut stay = vec![];
    for n in 0..24 {
        let mut c = Client::connect(addr, "app.my-1").await;
        let says: &[u8] = if n < 5 { &[0xf0, 0xff, 0xff, 0, 3] } else { &[0, 0, 15, 0, 3] };
        tokio::io::AsyncWriteExt::write_all(&mut c.io, says).await.unwrap();
        stay.push(c);
    }
    let mut said = vec![];
    for at in [1u64, 11, 14] {
        tokio::time::sleep(Duration::from_secs(at) - Duration::from_secs(said.last().map_or(0, |s: &(u64, _, _, _)| s.0))).await;
        let small = own.query("INSERT INTO d.t (s) SELECT 'a'").await.and(own.query("SELECT LENGTH(REPEAT('x', 3000000))").await).err();
        said.push((at, memory.held() / MB, small, other.query("SELECT 1").await.is_ok()));
    }
    println!("24 clients sent 5 bytes each. After s, MB counted, a small INSERT and a SELECT of 3 MB fail with, another customer goes on: {said:#?}");
    assert!(said.iter().all(|s| s.1 < 24 && s.2.is_none() && s.3), "{said:?}");
}

/// User and system time of this process in ms.
fn cpu() -> u64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
    let of: Vec<&str> = stat.rsplit_once(')').unwrap().1.split_whitespace().collect();
    (of[11].parse::<u64>().unwrap() + of[12].parse::<u64>().unwrap()) * 10
}

/// As many connections as a database may have wait for their turn, for 9 KB each (less doesn't get in line), behind one whose
/// statement runs: what that costs the node.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_that_wait_for_their_turn_cost_next_to_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let memory = eight();
    let addr = node(&memory, Duration::from_secs(60), dir.path()).await;
    let mut other = Client::connect(addr, "app.my-2").await;
    let mut took = vec![];
    let mut first = Client::connect(addr, "app.my-1").await;
    first.command(&[b"\x03SELECT SLEEP(25), LENGTH('", &vec![b'x'; 16 * MB - 200][..], b"')"].concat()).await;
    let mut second = Client::connect(addr, "app.my-1").await;
    second.command(&[b"\x03SELECT SLEEP(25), LENGTH('", &vec![b'x'; 7 * MB + 900_000][..], b"')"].concat()).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let said = [&[0u8, 0, 2, 0, 3][..], &[b'x'; 9000]].concat();
    for clients in [150, 850] {
        let mut stay = vec![];
        for _ in 0..clients {
            stay.push(Client::connect(addr, "app.my-1").await);
        }
        let (idle, began) = (cpu(), std::time::Instant::now());
        tokio::time::sleep(Duration::from_secs(1)).await;
        let idle = (cpu() - idle) as f64 / began.elapsed().as_millis() as f64;
        for c in &mut stay {
            tokio::io::AsyncWriteExt::write_all(&mut c.io, &said).await.unwrap();
        }
        let (busy, began, mut slowest) = (cpu(), std::time::Instant::now(), Duration::ZERO);
        while began.elapsed() < Duration::from_secs(6) {
            let asked = std::time::Instant::now();
            other.query("SELECT 1 + 1").await.unwrap();
            slowest = slowest.max(asked.elapsed());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // They do wait: one more of the same is held up too.
        let mut last = Client::connect(addr, "app.my-1").await;
        let waits = tokio::time::timeout(Duration::from_secs(1), last.query(&format!("SELECT LENGTH('{}')", "x".repeat(100 << 10)))).await.is_err();
        assert!(waits, "nobody waits, so this measures nothing");
        took.push((clients, idle, (cpu() - busy) as f64 / began.elapsed().as_millis() as f64, slowest));
        drop(stay);
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    println!("connections, cores while they are silent, cores while they wait, another customer's slowest SELECT: {took:#?}");
    assert!(took.iter().all(|t| t.2 < 0.3), "{took:?}");
}

/// Half of `says` bytes or so arrive at once, and then nothing: `(clients, arrive)`.
async fn half_sent(addr: std::net::SocketAddr, clients: usize, arrive: usize) -> Vec<Client> {
    let mut stay = vec![];
    for _ in 0..clients {
        let mut c = Client::connect(addr, "app.my-1").await;
        tokio::io::AsyncWriteExt::write_all(&mut c.io, &[&[0xf0, 0xff, 0xff, 0, 3][..], &vec![b'x'; arrive]].concat()).await.unwrap();
        stay.push(c);
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    stay
}

/// Two uploads whose line broke in the middle: the others' large commands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn uploads_that_broke_off_dont_hold_up_the_others() {
    let dir = tempfile::tempdir().unwrap();
    let memory = eight();
    let addr = node(&memory, Duration::from_secs(60), dir.path()).await;
    let mut own = Client::connect(addr, "app.my-1").await;
    own.query("SELECT 1").await.unwrap();
    let _stay = half_sent(addr, 2, 13 * MB).await;
    let mut took = vec![];
    for _ in 0..2 {
        let began = std::time::Instant::now();
        own.query(&format!("SELECT LENGTH('{}')", "x".repeat(100 << 10))).await.unwrap();
        took.push(began.elapsed());
    }
    println!("beside 2 that stopped after 13 MB ({} MB counted), 100 KB took {took:?}", memory.held() / MB);
    assert!(took.iter().all(|t| *t < Duration::from_secs(2)), "{took:?}");
}

/// Many of them: what is left for statements.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn uploads_that_broke_off_and_the_databases_memory() {
    let dir = tempfile::tempdir().unwrap();
    let memory = eight();
    let addr = node(&memory, Duration::from_secs(60), dir.path()).await;
    let (mut own, mut other) = (Client::connect(addr, "app.my-1").await, Client::connect(addr, "app.my-2").await);
    own.query("SELECT 1").await.unwrap();
    let _stay = half_sent(addr, 8, 15 * MB).await;
    let mut said = vec![];
    for at in 0..3 {
        let began = std::time::Instant::now();
        let r = tokio::time::timeout(Duration::from_secs(18), own.query("SELECT LENGTH(REPEAT('x', 3000000))")).await;
        said.push((at, memory.held() / MB, r, began.elapsed()));
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    other.query("SELECT LENGTH(REPEAT('x', 3000000))").await.unwrap();
    println!("beside 8 that stopped after 15 MB: MB counted, a SELECT that needs 3 MB: {said:#?}");
    assert!(said.iter().all(|s| matches!(s.2, Ok(Ok(_)))), "{said:?}");
}

/// 16 MB over a line of 1.3 MB/s, beside clients that never stop sending 1 MB; then eight such lines.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_but_steady_sender_gets_through() {
    let dir = tempfile::tempdir().unwrap();
    let memory = eight();
    let addr = node(&memory, Duration::from_secs(60), dir.path()).await;
    let slow = move |n: u8| async move {
        let mut c = Client::connect(addr, "app.my-1").await;
        let text = [b"\x03SELECT LENGTH('", &vec![b'x'; 15 * MB][..], b"')"].concat();
        let sent = [&(text.len() as u32).to_le_bytes()[..3], &[0], &text[..]].concat();
        let began = std::time::Instant::now();
        for piece in sent.chunks(128 << 10) {
            if tokio::io::AsyncWriteExt::write_all(&mut c.io, piece).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(95)).await;
        }
        c.seq = 1;
        let said = tokio::time::timeout(Duration::from_secs(18), c.recv()).await.ok().flatten();
        (n, said.map(|p| if p[0] == 0xff { Err(error(&p)) } else { Ok(()) }), began.elapsed())
    };
    let over = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let others: Vec<_> = (0..8).map(|_| {
        let over = over.clone();
        tokio::spawn(async move {
            let mut c = Client::connect(addr, "app.my-1").await;
            let sql = format!("SELECT LENGTH('{}')", "x".repeat(MB));
            let (mut n, mut slowest) = (0, Duration::ZERO);
            while !over.load(SeqCst) {
                let began = std::time::Instant::now();
                c.query(&sql).await.unwrap();
                (n, slowest) = (n + 1, slowest.max(began.elapsed()));
            }
            (n, slowest)
        })
    }).collect();
    let one = slow(0).await;
    over.store(true, SeqCst);
    let mut beside = vec![];
    for t in others {
        beside.push(t.await.unwrap());
    }
    println!("one slow sender: {one:?}; beside it (commands, the slowest): {beside:?}");
    let mut eight = vec![];
    for t in (1..=8).map(|n| tokio::spawn(slow(n))).collect::<Vec<_>>() {
        eight.push(t.await.unwrap());
    }
    println!("eight slow senders, 120 MB where there are 96: {eight:#?}");
    assert!(matches!(one.1, Some(Ok(()))) && beside.iter().all(|b| b.1 < Duration::from_secs(3)), "{one:?} {beside:?}");
}

/// How long a client is kept that sent 15 of 16 MB at once and then nothing more. (The clock runs ahead while all wait.)
#[tokio::test(start_paused = true)]
async fn a_client_that_fell_silent_in_a_packet_isnt_kept_for_long() {
    let s = server(Config { memory: eight(), ..quick() }, None).await;
    let (client, theirs) = tokio::io::duplex(MB);
    let node = s.node.clone();
    let over = tokio::spawn(async move {
        let (io, resume) = node.accept(Box::new(theirs), "10.1.2.3:1000".parse().unwrap(), None).await.unwrap();
        node.serve(io, resume, Default::default()).await;
        tokio::time::Instant::now()
    });
    let mut c = Client::with(client, CAPS, "app.my-1", None).await.unwrap();
    tokio::io::AsyncWriteExt::write_all(&mut c.io, &[&[0xf0, 0xff, 0xff, 0, 3][..], &vec![b'x'; 15 * MB]].concat()).await.unwrap();
    let silent = tokio::time::Instant::now();
    let kept = over.await.unwrap() - silent;
    println!("silent after 15 of 16 MB: kept for {kept:?}");
    assert!(kept <= Duration::from_secs(150), "{kept:?}");
}
