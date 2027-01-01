//! What one connection may make the node hold, however it asks (a counting allocator; one at a time).

mod common;

use budget::{Budget, Share};
use common::*;
use mysql_proto::compress::{self, Algorithm};
use mysql_proto::{Writer, cap};
use futures::future::BoxFuture;
use mysql_server::{Config, Node, Owner, Refused, Tenure};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering::SeqCst};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};

struct Counting;
static LIVE: AtomicIsize = AtomicIsize::new(0);
static PEAK: AtomicIsize = AtomicIsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        PEAK.fetch_max(LIVE.fetch_add(l.size() as isize, SeqCst) + l.size() as isize, SeqCst);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, SeqCst);
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static COUNTING: thread_heap::Counting<Counting> = thread_heap::Counting(Counting);

const MB: isize = 1 << 20;

/// Run `test` while no other runs: its runtime, and what its server holds, are gone before the next starts.
fn alone(test: impl Future<Output = ()>) {
    static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _alone = ALONE.lock().unwrap_or_else(|e| e.into_inner());
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(test);
    drop(rt);
}

/// 24 frames that say 16 MB each and are 16 MB each, in one read of the server's.
#[test]
fn a_few_kilobytes_dont_become_hundreds_of_megabytes() {
    alone(async {
    let s = server(quick(), None).await;
    let mut io = Client::with(TcpStream::connect(s.addr).await.unwrap(), CAPS | cap::ZSTD, "app.my-1", None).await.unwrap().io;
    let body = zstd::bulk::compress(&vec![0u8; 0xff_ffff], 19).unwrap();
    let mut sent = Vec::new();
    for seq in 0..24u8 {
        sent.extend_from_slice(&(body.len() as u32).to_le_bytes()[..3]);
        sent.push(seq);
        sent.extend_from_slice(&[0xff, 0xff, 0xff]);
        sent.extend_from_slice(&body);
    }
    let before = LIVE.load(SeqCst);
    PEAK.store(before, SeqCst);
    io.write_all(&sent).await.unwrap();
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if PEAK.load(SeqCst) - before > 300 * MB {
            break;
        }
    }
    let peak = (PEAK.load(SeqCst) - before) / MB;
    println!("{} bytes sent, {peak} MB allocated", sent.len());
    assert!(peak < 100, "{} bytes of one connection became {peak} MB (max_allowed_packet is 64 MB)", sent.len());
    });
}

/// The types of a query's attributes stay with the statement, and aren't counted when it sleeps.
#[test]
fn attributes_dont_stay_in_a_sleeping_connection() {
    alone(async {
    let s = server(Config { asleep: bytes(200_000), ..quick() }, None).await;
    let mut c = Client::with(TcpStream::connect(s.addr).await.unwrap(), CAPS | cap::QUERY_ATTRIBUTES, "app.my-1", None).await.unwrap();
    c.command(b"\x16echo ?").await;
    for _ in 0..3 {
        c.recv().await.unwrap();
    }
    let before = LIVE.load(SeqCst);
    // As many as a command may bring.
    let count = 65_535u32;
    let mut body = vec![0x17, 1, 0, 0, 0, 8, 1, 0, 0, 0, 0xfd];
    body.extend_from_slice(&count.to_le_bytes()[..3]);
    body.extend(std::iter::repeat_n(0xff, count.div_ceil(8) as usize));
    body.push(1);
    body.extend(std::iter::repeat_n([0xfd, 0, 0], count as usize).flatten());
    c.command(&body).await;
    drop(body);
    assert_ne!(c.recv().await.unwrap()[0], 0xff);
    until("it sleeps", || s.node.loaded() == 0).await;
    let kept = LIVE.load(SeqCst) - before;
    println!("one statement of a sleeping connection keeps {kept} bytes; {} connections open", s.node.connections("my-1"));
    assert!(kept < MB, "{kept} bytes, counted among what its database's sleeping sessions hold");
    });
}

/// `max_allowed_packet` bounds the long data of one statement; a database may have 16,382 of them.
#[test]
fn long_data_of_many_statements_is_bounded() {
    alone(async {
    let s = server(quick(), None).await;
    let mut c = Client::connect(s.addr, "app.my-1").await;
    c.query("set packet=1048576").await.unwrap();
    let before = LIVE.load(SeqCst);
    let megabyte = vec![b'x'; 1_000_000];
    for id in 1..=64u8 {
        c.command(b"\x16echo ?").await;
        for _ in 0..3 {
            c.recv().await.unwrap();
        }
        c.command(&[&[0x18, id, 0, 0, 0, 0, 0][..], &megabyte].concat()).await;
    }
    assert_eq!(c.ask(b"\x0e").await[0], 0);
    // The execute hears of what was too long. That's the client's own doing, though its number is that of a fault of roll's.
    c.command(&[&[0x18, 1, 0, 0, 0, 0, 0][..], &megabyte].concat()).await;
    let told = mysql_server::told_so_far();
    assert_eq!(error(&c.ask(&[0x17, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0xfc, 0]).await).0, 1105);
    assert_eq!(mysql_server::told_so_far(), told);
    let kept = (LIVE.load(SeqCst) - before) / MB;
    println!("64 statements of one connection hold {kept} MB of long data");
    assert!(kept < 8, "{kept} MB held by one connection whose max_allowed_packet is 1 MB");
    });
}

/// A cursor over 256 KB keeps a file open, and the buffer it was written from.
#[test]
fn cursors_dont_take_a_file_and_a_buffer_each() {
    alone(async {
    let files = || std::fs::read_dir("/proc/self/fd").unwrap().count();
    let s = server(quick(), None).await;
    let mut c = Client::connect(s.addr, "app.my-1").await;
    let (before, open) = (LIVE.load(SeqCst), files());
    for id in 1..=100u8 {
        c.command(b"\x16rows 270 1000").await;
        for _ in 0..2 {
            c.recv().await.unwrap();
        }
        c.command(&[0x17, id, 0, 0, 0, 1, 1, 0, 0, 0]).await;
        for _ in 0..3 {
            assert_ne!(c.recv().await.unwrap()[0], 0xff);
        }
    }
    let (each, more) = ((LIVE.load(SeqCst) - before) / 100, files() - open);
    println!("100 cursors of 270 KB: {more} more open files, {each} bytes of memory each");
    assert!(more < 20 && each < 64 << 10, "{more} more open files, {each} bytes each; a database may have about 3,900 such cursors (1 GB)");
    });
}

/// So many bytes for the only database, and no session sleeps.
fn only(n: usize) -> Config {
    // (What doesn't fit is refused at once.)
    Config { turn: Duration::ZERO, memory: Budget::new(bytes(n)), sleep_after: Duration::from_secs(60), ..quick() }
}

/// The real engine with one database.
async fn real(cfg: Config) -> std::net::SocketAddr {
    let bucket = pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory");
    let log = tenant_log::Log::start("node", bucket, Default::default()).await.unwrap();
    let store = kv_store::Store::new(log, Default::default()).unwrap();
    store.create("mysql/my-1", Duration::from_secs(3600)).await.unwrap();
    let users = Arc::new(Users::default());
    let node = Node::new(cfg, users.clone(), mysql(store, &users));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(node.serve_listener(listener, None));
    addr
}

/// Connections, each running one 20 MB statement, under a limit of 128 MB: how many run. (Who is refused
/// has a second to read why, and is still a connection until then.)
async fn running(byte: bool) -> usize {
    let s = server(Config { turn: Duration::ZERO, memory: Budget::new(bytes(128 << 20)), ..quick() }, None).await;
    let mut all = Vec::new();
    for _ in 0..12 {
        let mut c = Client::connect(s.addr, "app.my-1").await;
        let mut sent = Writer::default();
        sent.packet(|o| {
            o.extend_from_slice(b"\x03sleep 90000 ");
            o.resize(20 << 20, b'x');
        });
        // Who is refused is closed before all of it is sent.
        let _ = c.io.write_all(&sent.out).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        if byte {
            // The first of the next command.
            let _ = c.io.write_all(&[1]).await;
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        all.push(c);
    }
    until("who was refused is gone", || s.node.connections("my-1") == s.counts.running.lock().len()).await;
    s.counts.running.lock().len()
}

/// A command counts for as long as it is held, not until the next byte comes.
#[test]
fn a_running_statements_text_stays_counted() {
    alone(async {
        let (plain, byte) = (running(false).await, running(true).await);
        println!("20 MB statements that run at once under 128 MB: {plain}; with one more byte sent each: {byte}");
        for n in [plain, byte] {
            assert!((3..=6).contains(&n), "{n} of them, {} MB", n * 20);
        }
    });
}

/// An execute that fails after its types were read leaves them behind, counted.
#[test]
fn types_of_a_refused_execute_are_counted() {
    alone(async {
        let s = server(Config { turn: Duration::ZERO, memory: Budget::new(bytes(1 << 20)), ..quick() }, None).await;
        let mut c = Client::with(TcpStream::connect(s.addr).await.unwrap(), CAPS | cap::QUERY_ATTRIBUTES, "app.my-1", None).await.unwrap();
        let before = LIVE.load(SeqCst);
        // Small commands: a large one needs room itself, which these leave none of.
        for id in 1..=600u16 {
            c.command(b"\x16echo ?").await;
            for _ in 0..3 {
                c.recv().await.unwrap();
            }
            let count = 2_000u32;
            let mut body = vec![0x17, id as u8, (id >> 8) as u8, 0, 0, 8, 1, 0, 0, 0, 0xfd];
            body.extend_from_slice(&count.to_le_bytes()[..3]);
            // Not NULL, and then no values.
            body.extend(std::iter::repeat_n(0, count.div_ceil(8) as usize));
            body.push(1);
            body.extend(std::iter::repeat_n([0xfd, 0, 0], count as usize).flatten());
            // In two pieces now and then, as a network brings them.
            if id % 7 == 0 {
                let mut sent = Writer::default();
                sent.packet(|o| o.extend_from_slice(&body));
                c.seq = 1;
                c.io.write_all(&sent.out[..1000]).await.unwrap();
                tokio::time::sleep(Duration::from_millis(2)).await;
                c.io.write_all(&sent.out[1000..]).await.unwrap();
                assert_eq!(error(&c.recv().await.unwrap()).0, 1835);
            } else {
                assert_eq!(error(&c.ask(&body).await).0, 1835);
            }
        }
        let kept = LIVE.load(SeqCst) - before;
        println!("600 refused executes leave {kept} bytes; their types take 2,400,000");
        assert!(kept < 3 * MB / 2, "{kept} bytes, where the database may hold 1 MB");
    });
}

/// Long data in many small parameters.
#[test]
fn long_data_counts_what_it_takes() {
    // Where there is room for them, and where there isn't.
    for mb in [16, 1] {
    alone(async move {
        let s = server(Config { turn: Duration::ZERO, memory: Budget::new(bytes(mb << 20)), ..quick() }, None).await;
        let mut c = Client::connect(s.addr, "app.my-1").await;
        let params = 60_000u32;
        c.command(&[b"\x16echo ".as_slice(), &vec![b'?'; params as usize]].concat()).await;
        for _ in 0..1 + 2 * params {
            let mut h = [0; 4];
            tokio::io::AsyncReadExt::read_exact(&mut c.io, &mut h).await.unwrap();
            let mut p = vec![0; u32::from_le_bytes([h[0], h[1], h[2], 0]) as usize];
            tokio::io::AsyncReadExt::read_exact(&mut c.io, &mut p).await.unwrap();
        }
        let before = LIVE.load(SeqCst);
        let mut all = Vec::new();
        for p in 0..params as u16 {
            all.extend_from_slice(&[8, 0, 0, 0, 0x18, 1, 0, 0, 0]);
            all.extend_from_slice(&p.to_le_bytes());
            all.push(b'x');
        }
        c.io.write_all(&all).await.unwrap();
        drop(all);
        assert_eq!(c.ask(b"\x0e").await[0], 0);
        let kept = LIVE.load(SeqCst) - before;
        println!("60,000 parameters of one byte take {kept} bytes, counted as 60,000");
        assert!(kept < if mb == 1 { MB } else { 16 * MB }, "{kept} bytes, counted as 60,000");

        // The execute finds each of them, and none by looking through all.
        let mut body = vec![0x17, 1, 0, 0, 0, 0, 1, 0, 0, 0];
        body.extend(std::iter::repeat_n(0, params.div_ceil(8) as usize));
        body.push(1);
        body.extend(std::iter::repeat_n([0xfc, 0], params as usize).flatten());
        let (began, told) = (Instant::now(), mysql_server::told_so_far().no_memory);
        c.command(&body).await;
        let said = c.recv().await.unwrap();
        if mb == 1 {
            assert_eq!((error(&said).0, mysql_server::told_so_far().no_memory), (1041, told + 1), "whoever runs the node hears of it too");
            return;
        }
        assert_ne!(said[0], 0xff, "{:?}", error(&said));
        println!("60,000 parameters sent ahead are found in {:?}", began.elapsed());
        assert!(began.elapsed() < Duration::from_secs(if cfg!(debug_assertions) { 10 } else { 1 }), "{:?}", began.elapsed());
    });
    }
}

/// The statements an awake session has prepared.
#[test]
fn prepared_statements_texts_are_bounded() {
    alone(async {
        let cfg = only(8 << 20);
        let memory = cfg.memory.clone();
        let addr = real(cfg).await;
        let mut c = Client::connect(addr, "app.my-1").await;
        c.query("SELECT 1 + 1").await.unwrap();
        let text = [b"\x16SELECT 1 /* ".as_slice(), &vec![b'x'; 1 << 20], b" */"].concat();
        let before = LIVE.load(SeqCst);
        let mut done = 0;
        for _ in 0..16 {
            let answer = c.ask(&text).await;
            if answer[0] == 0xff {
                assert_eq!(error(&answer).0, 1041);
                break;
            }
            c.recv().await.unwrap();
            done += 1;
            if done == 2 {
                // Closing one makes room.
                let two = memory.held();
                c.command(&[0x19, 1, 0, 0, 0]).await;
                assert_eq!(c.ask(b"\x0e").await[0], 0);
                assert!(memory.held() + (1 << 20) <= two);
                done = 1;
                c.ask(&text).await;
                c.recv().await.unwrap();
                done += 1;
            }
            let kept = (LIVE.load(SeqCst) - before) / MB;
            assert!(kept < 9, "{kept} MB, where the database's connections may hold 8 MB");
        }
        println!("{done} prepared statements of 1 MB found room in 8 MB");
        assert!((3..8).contains(&done), "{done} statements");
        drop(c);
        until("all is given back", || memory.held() < 100_000).await;
    });
}

/// And its variables, for which the client sends nothing.
#[test]
fn user_variables_are_bounded() {
    alone(async {
        let addr = real(only(8 << 20)).await;
        let mut c = Client::connect(addr, "app.my-1").await;
        let before = LIVE.load(SeqCst);
        for i in 0..16 {
            if c.query(&format!("SET @v{i} = REPEAT('x', 8000000)")).await.is_err() {
                break;
            }
        }
        let kept = (LIVE.load(SeqCst) - before) / MB;
        println!("16 statements of 35 bytes keep {kept} MB");
        assert!(kept < 16, "{kept} MB, where the database's connections may hold 8 MB");
    });
}

/// How long a KILL (or SHOW STATUS, or the process list) holds a thread of the node's.
#[test]
fn a_look_at_the_connections_doesnt_read_every_sleeping_session() {
    alone(async {
        let addr = real(quick()).await;
        let mut a = Client::connect(addr, "app.my-1").await;
        let mut b = Client::connect(addr, "app.my-1").await;
        let time = async |b: &mut Client| {
            let mut best = Duration::MAX;
            for _ in 0..5 {
                let began = Instant::now();
                assert_eq!(b.query("KILL 2").await.unwrap_err().0, 1094);
                best = best.min(began.elapsed());
            }
            best
        };
        let empty = time(&mut b).await;
        a.query("SET @v = REPEAT('x', 12000000)").await.unwrap();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let full = time(&mut b).await;
        println!("KILL of nobody: {empty:?}, and {full:?} beside one sleeping session of 12 MB");
        assert!(full < Duration::from_millis(100), "{full:?}");
    });
}

/// Nor can one statement keep what is refused afterwards, or many small things what a large one can't.
#[test]
fn one_statement_cant_keep_more_than_there_is_room_for() {
    alone(async {
        let addr = real(only(4 << 20)).await;
        let mut c = Client::connect(addr, "app.my-1").await;
        c.query("SELECT 1 + 1").await.unwrap();
        let before = LIVE.load(SeqCst);
        let many: Vec<String> = (0..64).map(|i| format!("@v{i} = REPEAT('x', 1000000)")).collect();
        let locks = "WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1000) SELECT COUNT(GET_LOCK(CONCAT('a lock of the application ', a.i, ' ', b.i), 0)) FROM n a, n b WHERE b.i <= 30";
        for sql in [&format!("SET {}", many.join(", ")), locks] {
            PEAK.store(LIVE.load(SeqCst), SeqCst);
            assert_eq!(c.query(sql).await.unwrap_err().0, 1041, "{}", &sql[..40]);
            let kept = (LIVE.load(SeqCst) - before) / MB;
            assert!(kept < 8, "{kept} MB kept");
        }
        // It goes on, and with room again so do the others.
        let went_on = c.query("SELECT LENGTH(@v0), RELEASE_ALL_LOCKS()").await.unwrap();
        println!("one statement kept a variable of {} and {} locks before it was refused", went_on[0], went_on[1]);
        assert!(went_on[0] == "1000000" && went_on[1].parse::<u32>().unwrap() > 10, "{went_on:?}");
        assert_eq!(c.ask(b"\x1f").await[0], 0);
        c.query("SET @v = REPEAT('x', 3000000)").await.unwrap();
    });
}

/// Who has many databases gets no more of the node with them than with one, and others go on.
#[test]
fn an_owners_databases_share_a_part_of_the_node() {
    alone(async {
        let share = Share { node: 256 << 20, owner: 32 << 20, database: 24 << 20 };
        let s = server(Config { turn: Duration::ZERO, memory: Budget::new(share), ..quick() }, None).await;
        *s.users.owner.lock() = Some("one".into());
        let mut all = Vec::new();
        for i in 0..20 {
            let mut c = Client::connect(s.addr, &format!("app.my-{i}")).await;
            let mut sent = Writer::default();
            sent.packet(|o| {
                o.extend_from_slice(b"\x03sleep 15000 ");
                o.resize(6 << 20, b'x');
            });
            let _ = c.io.write_all(&sent.out).await;
            all.push(c);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        let held = s.node.cfg.memory.held() / MB as usize;
        let running = s.counts.running.lock().len();
        println!("20 databases of one owner run {running} statements of 6 MB and hold {held} MB of the node's 256");
        assert!((2..=5).contains(&running) && held <= 32);
        *s.users.owner.lock() = Some("another".into());
        let mut c = Client::connect(s.addr, "app.my-99").await;
        assert_eq!(c.query(&format!("set {}", "x".repeat(6 << 20))).await.unwrap(), Vec::<String>::new());
        drop(all);
        until("all is given back", || s.node.cfg.memory.held() < 100_000).await;
    });
}

/// What a statement of a long text takes while it runs is about what is counted for it.
#[test]
fn a_statement_takes_about_what_is_counted() {
    alone(async {
        let memory = Budget::new(bytes(1 << 30));
        let addr = real(Config { memory: memory.clone(), sleep_after: Duration::from_secs(60), ..quick() }).await;
        let mut c = Client::connect(addr, "app.my-1").await;
        c.query("CREATE DATABASE d").await.unwrap();
        c.query("CREATE TABLE d.t (a INT PRIMARY KEY, b INT, s VARCHAR(100))").await.unwrap();
        let rows = |n: usize, row: &dyn Fn(usize) -> String| format!("INSERT INTO d.t VALUES {}", (0..n).map(row).collect::<Vec<_>>().join(","));
        for (what, sql) in [
            ("small rows", rows(3_000, &|i| format!("({i},1,'')"))),
            ("rows of 100", rows(3_000, &|i| format!("({},1,'{}')", 100_000 + i, "x".repeat(80)))),
            ("IN", format!("SELECT COUNT(*) FROM d.t WHERE b IN ({})", (0..20_000).map(|i| i.to_string()).collect::<Vec<_>>().join(","))),
            ("OR", format!("SELECT COUNT(*) FROM d.t WHERE b = 0{}", " OR b = 1".repeat(1_500))),
            ("columns", format!("SELECT 1{}", ", 1 + 1".repeat(1_500))),
        ] {
            let (before, held) = (LIVE.load(SeqCst), memory.held());
            PEAK.store(before, SeqCst);
            let most = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let (watching, of) = (most.clone(), memory.clone());
            let watch = std::thread::spawn(move || {
                while Arc::strong_count(&watching) > 1 {
                    watching.fetch_max(of.held(), SeqCst);
                    std::thread::sleep(Duration::from_micros(200));
                }
            });
            let began = Instant::now();
            c.query(&sql).await.unwrap();
            let took = began.elapsed();
            let peak = (PEAK.load(SeqCst) - before) as usize;
            let counted = most.load(SeqCst) - held;
            drop(most);
            watch.join().unwrap();
            println!("{what}: a text of {} KB takes {} KB at most, counted {} KB, {took:?}", sql.len() >> 10, peak >> 10, counted >> 10);
            assert!(peak < 3 * counted, "{what}");
        }
    });
}

/// One character of a long value keeps all of it: LEFT, SUBSTRING and their like answer a slice.
#[test]
fn a_variable_counts_the_buffer_it_holds() {
    alone(async {
        let addr = real(only(8 << 20)).await;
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
        let s = server(Config { memory: Budget::new(bytes(64 << 20)), ..quick() }, None).await;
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
        let addr = real(only(1 << 20)).await;
        let mut c = Client::connect(addr, "app.my-1").await;
        let mut other = Client::connect(addr, "app.my-1").await;
        c.query("CREATE DATABASE d").await.unwrap();
        c.query("CREATE TABLE d.t (a INT PRIMARY KEY)").await.unwrap();
        let before = LIVE.load(SeqCst);
        c.query("BEGIN").await.unwrap();
        // Few changes, which count until they are committed; the table is used again and again.
        for i in 0..5000 {
            let sql = if i % 50 == 0 { format!("INSERT INTO d.t VALUES ({i})") } else { "SELECT COUNT(*) FROM d.t WHERE a = 1".into() };
            c.query(&sql).await.unwrap();
        }
        let kept = LIVE.load(SeqCst) - before;
        let got = other.query("SET @a = 'x'").await;
        println!("a transaction of 5,000 statements holds {kept} bytes; another connection's SET: {got:?}");
        c.query("COMMIT").await.unwrap();
        assert!(got.is_ok(), "{got:?}");
    });
}

/// What waits for a client that doesn't read.
#[test]
fn rows_waiting_for_their_client_are_counted() {
    alone(async {
        let addr = real(only(8 << 20)).await;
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
        let addr = real(only(256 << 20)).await;
        let mut c = Client::connect(addr, "app.my-1").await;
        c.query("CREATE DATABASE d").await.unwrap();
        c.query("CREATE TABLE d.t (a INT PRIMARY KEY)").await.unwrap();
        let mut took = Vec::new();
        for n in [1_000, 10_000] {
            let list: Vec<String> = (0..n).map(|i| format!("d.t a{i} READ")).collect();
            let sql = format!("LOCK TABLES {}", list.join(", "));
            // The least of a few: a busy machine makes any one of them long.
            let mut least = Duration::MAX;
            for _ in 0..4 {
                let began = Instant::now();
                c.query(&sql).await.unwrap();
                least = least.min(began.elapsed());
                c.query("UNLOCK TABLES").await.unwrap();
            }
            took.push((n, sql.len(), least));
        }
        println!("LOCK TABLES of n names: {took:?}");
        assert!(took[1].2 < 35 * took[0].2, "ten times the names: ten times as long, not a hundred: {took:?}");
    });
}

/// What transactions changed and didn't commit is the database's memory too.
#[test]
fn open_transactions_changes_are_counted() {
    alone(async {
        let addr = real(only(16 << 20)).await;
        let mut c = Client::connect(addr, "app.my-1").await;
        c.query("CREATE DATABASE d").await.unwrap();
        c.query("CREATE TABLE d.t (a INT PRIMARY KEY, s MEDIUMTEXT)").await.unwrap();
        let before = LIVE.load(SeqCst);
        let mut all = Vec::new();
        let mut refused = 0;
        for i in 0..12 {
            let mut c = Client::connect(addr, "app.my-1").await;
            c.query("BEGIN").await.unwrap();
            for n in 0..4 {
                match c.query(&format!("INSERT INTO d.t VALUES ({}, REPEAT('x', 60000)), ({}, REPEAT('y', 1000000))", i * 10 + n, i * 10 + n + 1000)).await {
                    Ok(_) => {}
                    Err(e) => {
                        assert_eq!(e.0, 1041, "{e:?}");
                        refused += 1;
                    }
                }
            }
            all.push(c);
        }
        let kept = (LIVE.load(SeqCst) - before) / MB;
        println!("12 open transactions of up to 4 MB keep {kept} MB of 16; {refused} of 48 statements refused");
        assert!(kept < 40 && refused > 0, "{kept} MB, {refused} refused");
        drop(all);
        until("their room is given back", || LIVE.load(SeqCst) - before < 8 * MB).await;
        c.query("INSERT INTO d.t VALUES (1, 'x')").await.unwrap();
    });
}

/// Who gives back, who is counted late, and what is said without the lease.
mod given_back {
    use super::*;

    const MB: usize = 1 << 20;

    pub async fn two(memory: &Arc<Budget>, sleep_after: Duration) -> std::net::SocketAddr {
        common::two(Config { turn: Duration::ZERO, memory: memory.clone(), sleep_after, ..quick() }).await
    }

    /// A row that finds no room is refused; its bytes are gone, and so is what was counted for them.
    #[test]
    fn a_refused_row_isnt_counted_afterwards() {
        alone(async {
            let mut worst = (0, 0);
            for size in [3, 4, 5, 6, 7, 8, 9, 10, 12, 14] {
                let memory = Budget::new(bytes(16 * MB));
                let addr = two(&memory, Duration::from_millis(60)).await;
                let mut c = Client::connect(addr, "app.my-1").await;
                let before = memory.held();
                let got = c.query(&format!("SELECT REPEAT('x', {})", size * MB)).await.map(|r| r[0].len());
                assert_eq!(c.ask(b"\x0e").await[0], 0);
                // Long asleep.
                tokio::time::sleep(Duration::from_millis(500)).await;
                let held = memory.held().saturating_sub(before);
                println!("a row of {size} MB of 16: {:?}; the sleeping connection is counted for {held} bytes", got.map_err(|e| e.0));
                worst = worst.max((held, size));
            }
            assert!(worst.0 < MB, "a sleeping connection that holds nothing is counted for {} MB", worst.0 / MB);
        });
    }

    /// What a statement writes is counted when it is over: many at a time that wait for a lock hold it before.
    #[test]
    fn what_running_statements_wrote_is_counted() {
        alone(async {
            let memory = Budget::new(Share { node: 64 * MB, owner: 16 * MB, database: 16 * MB });
            let addr = two(&memory, Duration::from_secs(60)).await;
            let mut lock = Client::connect(addr, "app.my-1").await;
            let mut other = Client::connect(addr, "app.my-2").await;
            lock.query("CREATE DATABASE d").await.unwrap();
            lock.query("CREATE TABLE d.t (a INT PRIMARY KEY, s MEDIUMTEXT)").await.unwrap();
            assert_eq!(other.query("SET @a = 'x'").await, Ok(vec![]));
            lock.query("BEGIN").await.unwrap();
            let locked: Vec<String> = (0..24).map(|i| format!("({}, '')", 1_000_000 + i)).collect();
            lock.query(&format!("INSERT INTO d.t VALUES {}", locked.join(", "))).await.unwrap();
            let before = LIVE.load(SeqCst);
            let mut all = Vec::new();
            for i in 0..24 {
                let mut c = Client::connect(addr, "app.my-1").await;
                c.query("BEGIN").await.unwrap();
                let rows: Vec<String> = (0..7).map(|n| format!("({}, REPEAT('x', 1000000))", i * 10 + n)).collect();
                // Its last row waits for the lock's holder, who takes its own back later.
                c.command(format!("\x03INSERT INTO d.t VALUES {}, (1000000 + {}, '')", rows.join(", "), i).as_bytes()).await;
                all.push(c);
            }
            tokio::time::sleep(Duration::from_secs(3)).await;
            let kept = (LIVE.load(SeqCst) - before) / MB as isize;
            let held = memory.held() / MB;
            println!("24 statements of one database that wait for a lock hold {kept} MB, counted {held} MB of 16");
            // They go on: each has its transaction, and its changes, still.
            lock.query("ROLLBACK").await.unwrap();
            tokio::time::sleep(Duration::from_secs(2)).await;
            let (after, counted) = ((LIVE.load(SeqCst) - before) / MB as isize, memory.held() / MB);
            let got = other.query("SET @a = 'xy'").await;
            println!("afterwards {after} MB, counted {counted} MB; another customer's SET: {got:?}");
            assert!(kept < 40 && got.is_ok(), "{kept} MB, where the database may hold 16 MB; another customer: {got:?}");
        });
    }

    /// The node has nothing left for anybody. Whoever is connected sees what runs, whether their session is asleep or not, and ends it.
    #[test]
    fn on_a_full_node_what_runs_can_be_seen_and_ended() {
        alone(async {
            let memory = Budget::for_plans(Share { node: 64 * MB, owner: 32 * MB, database: 32 * MB }, 16 * MB);
            let addr = super::real(Config { turn: Duration::ZERO, memory: memory.clone(), sleep_after: Duration::from_millis(300), ..quick() }).await;
            let mut awake = Client::connect(addr, "app.my-1").await;
            let mut asleep = Client::connect(addr, "app.my-1").await;
            asleep.query("SELECT 1").await.unwrap();
            let mut long = Vec::new();
            for _ in 0..4 {
                let mut c = Client::connect(addr, "app.my-1").await;
                let id = c.query("SELECT CONNECTION_ID()").await.unwrap()[0].clone();
                c.command(format!("\x03SELECT SLEEP(100), '{}'", "x".repeat(200_000)).as_bytes()).await;
                long.push((id, c));
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
            let mut others = memory.nothing(&budget::Who::new("others", "others"));
            others.must_grow(64 * MB);
            for (who, c) in [("awake", &mut awake), ("asleep", &mut asleep)] {
                for sql in ["SHOW PROCESSLIST", "SHOW FULL PROCESSLIST"] {
                    let began = Instant::now();
                    c.command(format!("\x03{sql}").as_bytes()).await;
                    let said = c.result().await;
                    assert!(said.iter().all(|p| p[0] != 0xff), "{who}: {sql}: {:?}", said.last().map(|e| error(e)));
                    let seen = |p: &&Vec<u8>| p.windows(17).any(|w| w == b"SELECT SLEEP(100)");
                    assert_eq!(said.iter().filter(seen).count(), 4, "{who}: {sql}");
                    assert!(began.elapsed() < Duration::from_secs(5), "{who}: {sql}: {:?}", began.elapsed());
                }
            }
            for (n, (id, mut c)) in long.into_iter().enumerate() {
                awake.query(&format!("KILL {} {id}", ["QUERY", "CONNECTION"][n % 2])).await.unwrap();
                let _ = tokio::time::timeout(Duration::from_secs(5), c.recv()).await.expect("it was ended");
            }
            drop(others);
        });
    }

    /// Changes that were made one after the other in open transactions, each while there was still room.
    #[test]
    fn a_full_database_can_still_commit_and_roll_back() {
        alone(async {
            let memory = Budget::new(Share { node: 64 * MB, owner: 16 * MB, database: 16 * MB });
            let addr = two(&memory, Duration::from_secs(60)).await;
            let mut c = Client::connect(addr, "app.my-1").await;
            let mut hog = Client::connect(addr, "app.my-1").await;
            c.query("CREATE DATABASE d").await.unwrap();
            c.query("CREATE TABLE d.t (a INT PRIMARY KEY, s MEDIUMTEXT)").await.unwrap();
            let mut code = 0;
            for end in ["COMMIT", "ROLLBACK"] {
                c.query("BEGIN").await.unwrap();
                c.query("INSERT INTO d.t VALUES (1, 'kept')").await.unwrap();
                for step in [1_000_000, 100_000, 10_000, 1000, 100] {
                    for i in 0..40 {
                        if hog.query(&format!("SET @v{step}_{i} = REPEAT('x', {step})")).await.is_err() {
                            break;
                        }
                    }
                }
                code = c.query("INSERT INTO d.t VALUES (2, REPEAT('n', 200000))").await.map_or_else(|e| e.0, |_| 0);
                let ended = c.query(end).await;
                println!("full: an INSERT answers {code}, {end} {ended:?}");
                ended.unwrap();
                assert_eq!(hog.ask(b"\x1f").await[0], 0);
                assert_eq!(c.query("SELECT COUNT(*) FROM d.t").await.unwrap(), ["1"]);
                c.query("DELETE FROM d.t").await.unwrap();
                c.query("INSERT INTO d.t VALUES (1, 'kept')").await.unwrap();
                if end == "COMMIT" {
                    c.query("DELETE FROM d.t").await.unwrap();
                    c.query("INSERT INTO d.t VALUES (7, 'before')").await.unwrap();
                }
            }
            assert_eq!(code, 1041);
        });
    }

    /// It has the database loaded, and its lease is another's.
    struct Lost;

    impl Tenure for Lost {
        fn ending(&self) -> BoxFuture<'static, ()> {
            Box::pin(std::future::pending())
        }
        fn holds(&self) -> bool {
            false
        }
    }

    impl Owner for Lost {
        fn claim<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Box<dyn Tenure>, Refused>> {
            Box::pin(async { Ok(Box::new(Lost) as Box<dyn Tenure>) })
        }
    }

    /// The new owner may have the schema by now: "there is none" is an answer from the database like any.
    #[test]
    fn a_node_that_lost_a_database_doesnt_say_what_isnt_there() {
        alone(async {
            let s = server(quick(), None).await;
            s.node.set_owner(Arc::new(Lost));
            let connect = async |schema| Client::with(TcpStream::connect(s.addr).await.unwrap(), CAPS, "app.my-1", Some(schema)).await.err().map(|e| error(&e));
            let (there, not) = (connect("shop").await, connect("nosuch").await);
            println!("a login without the lease: {there:?}, and with a schema that isn't there {not:?}");
            assert_eq!((there.unwrap().0, not.unwrap().0), (1053, 1053));
        });
    }

    /// How much larger than counted a statement's IN list gets, when it is long.
    #[test]
    fn a_long_in_list_takes_about_what_is_counted() {
        alone(async {
            let memory = Budget::new(bytes(1024 * MB));
            let addr = two(&memory, Duration::from_secs(60)).await;
            let mut c = Client::connect(addr, "app.my-1").await;
            c.query("CREATE DATABASE d").await.unwrap();
            c.query("CREATE TABLE d.t (a INT PRIMARY KEY, b INT)").await.unwrap();
            c.query("INSERT INTO d.t VALUES (1, 1)").await.unwrap();
            for n in [20_000, 200_000] {
                let sql = format!("SELECT COUNT(*) FROM d.t WHERE b IN ({})", (0..n).map(|i| i.to_string()).collect::<Vec<_>>().join(","));
                let (before, held) = (LIVE.load(SeqCst), memory.held());
                PEAK.store(before, SeqCst);
                let most = Arc::new(AtomicIsize::new(0));
                let (to, of) = (most.clone(), memory.clone());
                let watch = std::thread::spawn(move || while Arc::strong_count(&to) > 1 {
                    to.fetch_max(of.held() as isize, SeqCst);
                    std::thread::sleep(Duration::from_micros(200));
                });
                c.query(&sql).await.unwrap();
                let (peak, counted) = (PEAK.load(SeqCst) - before, most.load(SeqCst) - held as isize);
                drop(most);
                watch.join().unwrap();
                println!("IN of {n}: {} KB of text, {} KB at most, counted {} KB ({} %)", sql.len() >> 10, peak >> 10, counted >> 10, 100 * counted / peak);
                assert!(peak < 3 * counted);
            }
        });
    }
}

/// Values of many megabytes, which are there as often as they have to be, and counted.
mod large {
    use super::given_back::two;
    use super::*;

    const FILE: usize = (16 << 20) - 1;

    /// `COM_STMT_EXECUTE` of statement `id` with one blob, which is in it or was sent ahead.
    fn execute(id: u8, blob: Option<&[u8]>) -> Vec<u8> {
        let mut body = vec![0x17, id, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0xfc, 0];
        if let Some(b) = blob {
            body.push(0xfd);
            body.extend_from_slice(&(b.len() as u32).to_le_bytes()[..3]);
            body.extend_from_slice(b);
        }
        body
    }

    async fn prepare(c: &mut Client, sql: &str) {
        c.command(&[b"\x16", sql.as_bytes()].concat()).await;
        let ok = c.recv().await.unwrap();
        assert_eq!(ok[0], 0, "{ok:?}");
        // Its parameters' and its columns' definitions.
        let old = c.caps & cap::DEPRECATE_EOF == 0;
        for n in [u16::from_le_bytes([ok[7], ok[8]]), u16::from_le_bytes([ok[5], ok[6]])] {
            for _ in 0..n + (old && n > 0) as u16 {
                c.recv().await.unwrap();
            }
        }
    }

    async fn ahead(c: &mut Client, id: u8, blob: &[u8]) {
        for piece in blob.chunks(1 << 20) {
            c.command(&[&[0x18, id, 0, 0, 0, 0, 0][..], piece].concat()).await;
        }
    }

    /// [`real`] whose large transactions have a place on disk, as rolld's have.
    async fn spilling(cfg: Config, dir: &std::path::Path) -> std::net::SocketAddr {
        let bucket = pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory");
        let log = tenant_log::Log::start("node", bucket, Default::default()).await.unwrap();
        let store = kv_store::Store::new(log, kv_store::StoreOptions { spill_dir: Some(dir.into()), ..Default::default() }).unwrap();
        store.create("mysql/my-1", Duration::from_secs(3600)).await.unwrap();
        let users = Arc::new(Users::default());
        let node = Node::new(cfg, users.clone(), mysql(store, &users));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(node.serve_listener(listener, None));
        addr
    }

    /// `run`, and the most that was counted meanwhile in MB.
    async fn counted<T>(memory: &Arc<Budget>, run: impl Future<Output = T>) -> (T, usize) {
        let (memory, over) = (memory.clone(), Arc::new(std::sync::atomic::AtomicBool::new(false)));
        let done = over.clone();
        let watch = std::thread::spawn(move || {
            let mut most = 0;
            while !done.load(SeqCst) {
                most = most.max(memory.held());
                std::thread::sleep(Duration::from_micros(200));
            }
            most >> 20
        });
        let out = run.await;
        over.store(true, SeqCst);
        (out, watch.join().unwrap())
    }

    /// The most a MEDIUMBLOB takes, where a database has 96 MB as on a node of 8 GB, in every way clients send it.
    #[test]
    fn a_file_of_16_mb_goes_in() {
        alone(async {
            let (memory, dir) = (Budget::new(bytes(96 << 20)), tempfile::tempdir().unwrap());
            let addr = spilling(Config { memory: memory.clone(), ..quick() }, dir.path()).await;
            let mut c = Client::connect(addr, "app.my-1").await;
            for sql in ["CREATE DATABASE d", "USE d", "CREATE TABLE f (id INT AUTO_INCREMENT PRIMARY KEY, b LONGBLOB)"] {
                c.query(sql).await.unwrap();
            }
            prepare(&mut c, "INSERT INTO f (b) VALUES (?)").await;
            let file = vec![b'x'; FILE];
            let text = String::from_utf8(file.clone()).unwrap();
            let mut refused = Vec::new();
            for (way, sql) in [
                ("a string", format!("INSERT INTO f (b) VALUES ('{text}')")),
                ("a string with an escape", format!("INSERT INTO f (b) VALUES ('\\0{}')", &text[1..])),
                ("hex", format!("INSERT INTO f (b) VALUES (0x{})", "78".repeat(FILE))),
            ] {
                let (said, most) = counted(&memory, c.query(&sql)).await;
                println!("{way:>24}: {most:>3} MB counted, {said:?}");
                refused.extend(said.is_err().then_some(way));
            }
            let body = execute(1, Some(&file));
            let (said, most) = counted(&memory, c.ask(&body)).await;
            println!("{:>24}: {most:>3} MB counted, {}", "a parameter", said[0]);
            refused.extend((said[0] != 0).then_some("a parameter"));
            let (said, most) = counted(&memory, async {
                ahead(&mut c, 1, &file).await;
                c.ask(&execute(1, None)).await
            }).await;
            println!("{:>24}: {most:>3} MB counted, {}", "a parameter sent ahead", said[0]);
            refused.extend((said[0] != 0).then_some("a parameter sent ahead"));
            assert!(refused.is_empty(), "refused: {refused:?}");
            assert_eq!(c.query("SELECT COUNT(*), SUM(LENGTH(b)) FROM f").await.unwrap(), ["5", &(5 * FILE).to_string()]);
        });
    }

    /// Many at a time: what is there is what is counted, who finds no room is told so, and others go on.
    #[test]
    fn parameters_are_counted_for_as_long_as_they_are_there() {
        for early in [false, true] {
            alone(async move {
                const EACH: usize = 6 << 20;
                let memory = Budget::new(Share { node: 128 << 20, owner: 48 << 20, database: 48 << 20 });
                let addr = two(&memory, Duration::from_secs(60)).await;
                let mut other = Client::connect(addr, "app.my-2").await;
                let mut all = Vec::new();
                for _ in 0..12 {
                    let mut c = Client::connect(addr, "app.my-1").await;
                    prepare(&mut c, "SELECT SLEEP(3), LENGTH(?)").await;
                    all.push(c);
                }
                let blob = vec![b'x'; EACH];
                let body = execute(1, (!early).then_some(&blob[..]));
                let before = LIVE.load(SeqCst);
                for c in &mut all {
                    if early {
                        ahead(c, 1, &blob).await;
                    }
                    c.command(&body).await;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
                let (there, counted) = ((LIVE.load(SeqCst) - before) / MB, memory.held() >> 20);
                assert_eq!(other.query("SELECT 1").await.unwrap(), ["1"]);
                let mut ran = 0;
                for c in &mut all {
                    let r = c.result().await;
                    match r.iter().find(|p| p[0] == 0xff) {
                        Some(e) => assert_eq!(error(e).0, 1041),
                        None => ran += 1,
                    }
                }
                println!("12 parameters of 6 MB, sent ahead: {early}: {there} MB there, {counted} MB counted, {ran} ran");
                assert!((3..12).contains(&ran), "{ran} of 12 ran");
                assert!(there <= counted as isize + 4, "{there} MB, counted as {counted}");
            });
        }
    }

    /// What a session keeps of a statement is its own: the packet it came in is gone.
    #[test]
    fn nothing_keeps_a_large_packet() {
        alone(async {
            let memory = Budget::new(bytes(256 << 20));
            let addr = real(Config { turn: Duration::ZERO, memory: memory.clone(), ..quick() }).await;
            let mut c = Client::connect(addr, "app.my-1").await;
            for sql in ["CREATE DATABASE d", "USE d", "CREATE TABLE t (id INT PRIMARY KEY, s VARCHAR(100))", "CREATE PROCEDURE p(x TEXT) SET @p = x"] {
                c.query(sql).await.unwrap();
            }
            let long = "x".repeat(FILE);
            let mut kept = Vec::new();
            for sql in [
                "SET @a = 'small', @n = LENGTH('…')", "SET @b = CONCAT('a', LEFT('…', 5))", "SET @c = LEFT('…', 5)", "PREPARE s FROM 'SELECT 1' /* … */",
                "SELECT GET_LOCK('a', 0), LENGTH('…')", "CREATE TABLE u (id INT DEFAULT 5, s VARCHAR(9) DEFAULT 'abc' COMMENT 'said') /* … */",
                "CALL p(CONCAT('b', RIGHT('…', 3)))", "BEGIN", "SAVEPOINT one /* … */", "INSERT INTO t VALUES (1, 'a'), (2, LEFT('…', 9))", "UPDATE t SET s = 'b' WHERE s <> '…'",
                "SELECT * FROM t WHERE s = '…'", "SELECT nothing FROM t WHERE s = '…'", "SET @d = '1' + (SELECT COUNT(*) FROM t WHERE s <> '…')",
            ] {
                let text = sql.replace('…', &long);
                // Now and before are measured alike: with the client's text there.
                let before = LIVE.load(SeqCst);
                let said = c.query(&text).await;
                assert!(said.is_ok() || sql.contains("nothing"), "{sql}: {said:?}");
                // Its uploads and its answer are over.
                tokio::time::sleep(Duration::from_millis(300)).await;
                let more = LIVE.load(SeqCst) - before;
                println!("{more:>10} bytes more after {sql}");
                if more > 2 * MB {
                    kept.push((sql, more));
                }
            }
            assert!(kept.is_empty(), "{kept:?}");
        });
    }
}

/// Statements that would fit one after the other wait for each other, instead of being refused.
mod turns {
    use super::*;

    /// `sleep <ms>` with a text of `size` bytes: what it is answered.
    async fn send(addr: std::net::SocketAddr, ms: usize, size: usize) -> Vec<u8> {
        let mut c = Client::connect(addr, "app.my-1").await;
        let mut sent = Writer::default();
        sent.packet(|o| {
            o.extend_from_slice(format!("\x03sleep {ms} ").as_bytes());
            o.resize(size, b'x');
        });
        // Whoever is refused hears it before all of it is sent.
        let _ = c.io.write_all(&sent.out).await;
        c.seq = (size / 0xff_ffff + 1) as u8;
        c.recv().await.unwrap_or_default()
    }

    #[test]
    fn many_large_commands_are_all_answered() {
        alone(async {
            let memory = Budget::new(bytes(48 << 20));
            let s = server(Config { memory: memory.clone(), turn: Duration::from_secs(20), ..quick() }, None).await;
            let all: Vec<_> = (0..100).map(|_| tokio::spawn(send(s.addr, 1500, 1 << 20))).collect();
            let (mut most, mut held) = (0, 0);
            while !all.iter().all(|t| t.is_finished()) {
                (most, held) = (most.max(s.counts.running.lock().len()), held.max(memory.held()));
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            let mut answered = 0;
            for t in all {
                answered += (t.await.unwrap().first() == Some(&0)) as usize;
            }
            println!("100 commands of 1 MB in 48 MB: {answered} answered, {most} at once, {} MB counted at most", held >> 20);
            assert_eq!(answered, 100);
            assert!((6..=12).contains(&most) && held < 16 << 20, "{most} at once with {held} bytes, where their packets may have 12 MB");
            // One that is larger than that goes alone.
            let (large, small) = tokio::join!(send(s.addr, 10, 17 << 20), send(s.addr, 10, 1 << 20));
            for (size, p) in [(17, large), (1, small)] {
                assert!(p.first() == Some(&0), "{size} MB, with {} held: {:?}", memory.held(), error(&p));
            }
            until("nothing is held", || memory.held() < 1 << 20).await;
        });
    }

    /// The same with the real engine, which waits for what its statements work with: large texts, and sorts.
    #[test]
    fn many_statements_that_fit_alone_are_all_answered() {
        alone(async {
            let memory = Budget::new(bytes(96 << 20));
            // (How soon they are all in isn't what this is about: 16 of them wait for a place, on one thread that computes for the others.)
            let addr = real(Config { memory: memory.clone(), sleep_after: Duration::from_secs(60), handshake_timeout: Duration::from_secs(60), ..quick() }).await;
            let all: Vec<_> = (0..80).map(|i| tokio::spawn(async move {
                let mut c = Client::connect(addr, "app.my-1").await;
                let began = Instant::now();
                let said = c.query(&format!("SELECT LENGTH(CONCAT(REVERSE('{}'), {i}))", "x".repeat(1 << 20))).await;
                (said.map(|r| r[0].parse::<usize>().unwrap() - (1 << 20) - i.to_string().len()), began.elapsed())
            })).collect();
            let (mut refused, mut slowest) = (Vec::new(), Duration::ZERO);
            for t in all {
                let (said, took) = t.await.unwrap();
                slowest = slowest.max(took);
                if said != Ok(0) {
                    refused.push(said);
                }
            }
            println!("80 statements with 1 MB of text in 96 MB: {} not answered, the slowest took {slowest:?}", refused.len());
            assert!(refused.is_empty(), "{refused:?}");
        });
    }

    /// Those that wait for something else than memory don't shut the others out while there is room.
    #[test]
    fn a_turn_that_doesnt_come_is_no_refusal() {
        alone(async {
            let s = server(Config { memory: Budget::new(bytes(96 << 20)), turn: Duration::from_millis(300), ..quick() }, None).await;
            let long: Vec<_> = (0..24).map(|_| tokio::spawn(send(s.addr, 90_000, 1 << 20))).collect();
            until("they run", || s.counts.running.lock().len() >= 23).await;
            assert_eq!(send(s.addr, 10, 1 << 20).await[0], 0);
            long.iter().for_each(|t| t.abort());
        });
    }
    /// A header is no reason to wait for its sender, nor is a client that stops in the middle, or is slow.
    #[test]
    fn who_stops_in_a_packet_holds_up_nobody() {
        alone(async {
            let memory = Budget::new(bytes(96 << 20));
            let s = server(Config { memory: memory.clone(), ..quick() }, None).await;
            let half = async |says: u32, sends: usize| {
                let mut c = Client::connect(s.addr, "app.my-1").await;
                c.io.write_all(&[&says.to_le_bytes()[..3], &[0, 3], &vec![b'x'; sends]].concat()).await.unwrap();
                c
            };
            let mut stopped = Vec::new();
            for _ in 0..200 {
                stopped.push(half(0xff_fff0, 0).await);
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            let began = Instant::now();
            assert_eq!(send(s.addr, 1, 1 << 20).await[0], 0);
            let headers = began.elapsed();
            for _ in 0..4 {
                stopped.push(half(0xff_fff0, 200_000).await);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            let began = Instant::now();
            // One over a thin line: 2 MB in 3 seconds, while others come and go.
            let mut slow = half((2 << 20) + 12, 0).await;
            let sends = async {
                slow.io.write_all(b"sleep 1000 ").await.unwrap();
                for _ in 0..32 {
                    tokio::time::sleep(Duration::from_millis(90)).await;
                    slow.io.write_all(&[b'x'; 1 << 16]).await.unwrap();
                }
                slow.seq = 1;
                slow.recv().await.unwrap()[0]
            };
            let (slow, (first, others)) = tokio::join!(sends, async {
                assert_eq!(send(s.addr, 1, 1 << 20).await[0], 0);
                let first = began.elapsed();
                for _ in 0..5 {
                    assert_eq!(send(s.addr, 1, 1 << 20).await[0], 0);
                }
                (first, began.elapsed())
            });
            println!("beside 200 headers a command of 1 MB took {headers:?}; beside 4 that stopped {first:?}, and 6 of them {others:?}; {} KB counted", memory.held() >> 10);
            assert_eq!(slow, 0);
            assert!(headers < Duration::from_secs(1) && first < Duration::from_secs(3) && others < Duration::from_secs(5));
            assert!(memory.held() < 4 << 20, "{} bytes for what never came", memory.held());
        });
    }
}
