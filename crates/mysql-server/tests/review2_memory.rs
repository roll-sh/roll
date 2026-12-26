//! rv-wire's second look at memory (a counting allocator; one at a time).

mod common;

use common::*;
use mysql_proto::cap;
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

async fn real(cfg: Config) -> std::net::SocketAddr {
    let bucket = pg_storage::Objects::over(Arc::new(object_store::memory::InMemory::new()), "memory");
    let log = tenant_log::Log::start("node", bucket, Default::default()).await.unwrap();
    let store = kv_store::Store::new(log, Default::default()).unwrap();
    store.create("mysql/my-1", Duration::from_secs(3600)).await.unwrap();
    let node = Node::new(cfg, Arc::new(Users::default()), Mysql { store });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(node.serve_listener(listener, None));
    addr
}

/// Connections, each running one 20 MB statement, under a limit of 128 MB: how many run.
async fn running(byte: bool) -> usize {
    let s = server(Config { memory_bytes: 128 << 20, ..quick() }, None).await;
    let mut all = Vec::new();
    for _ in 0..12 {
        let mut c = Client::connect(s.addr, "app.my-1").await;
        c.command(&[b"\x03sleep 15000 ".as_slice(), &vec![b'x'; 20 << 20]].concat()).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        if byte {
            // The first of the next command.
            let _ = c.io.write_all(&[1]).await;
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        all.push(c);
    }
    s.node.connections("my-1")
}

/// A command counts for as long as it is held, not until the next byte comes.
#[test]
fn a_running_statements_text_stays_counted() {
    alone(async {
        let (plain, byte) = (running(false).await, running(true).await);
        println!("20 MB statements that run at once under memory_bytes = 128 MB: {plain}; with one more byte sent each: {byte}");
        assert!(byte <= 6, "{byte} of them, {} MB", byte * 20);
    });
}

/// An execute that fails after its types were read leaves them behind, counted.
#[test]
fn types_of_a_refused_execute_are_counted() {
    alone(async {
        let s = server(Config { memory_bytes: 1 << 20, ..quick() }, None).await;
        let mut c = Client::with(TcpStream::connect(s.addr).await.unwrap(), CAPS | cap::QUERY_ATTRIBUTES, "app.my-1", None).await.unwrap();
        let before = LIVE.load(SeqCst);
        for id in 1..=64u8 {
            c.command(b"\x16echo ?").await;
            for _ in 0..3 {
                c.recv().await.unwrap();
            }
            let count = 65_535u32;
            let mut body = vec![0x17, id, 0, 0, 0, 8, 1, 0, 0, 0, 0xfd];
            body.extend_from_slice(&count.to_le_bytes()[..3]);
            // Not NULL, and then no values.
            body.extend(std::iter::repeat_n(0, count.div_ceil(8) as usize));
            body.push(1);
            body.extend(std::iter::repeat_n([0xfd, 0, 0], count as usize).flatten());
            assert_eq!(error(&c.ask(&body).await).0, 1835);
        }
        let kept = LIVE.load(SeqCst) - before;
        println!("64 refused executes leave {kept} bytes");
        assert!(kept < 2 * MB, "{kept} bytes, where the database may hold 1 MB");
    });
}

/// Long data in many small parameters.
#[test]
fn long_data_counts_what_it_takes() {
    alone(async {
        let s = server(Config { memory_bytes: 1 << 20, ..quick() }, None).await;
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
        assert!(kept < MB, "{kept} bytes, counted as 60,000");
    });
}

/// The statements an awake session has prepared.
#[test]
fn prepared_statements_texts_are_bounded() {
    alone(async {
        let addr = real(Config { memory_bytes: 8 << 20, sleep_after: Duration::from_secs(60), ..quick() }).await;
        let mut c = Client::connect(addr, "app.my-1").await;
        c.query("SELECT 1 + 1").await.unwrap();
        let text = [b"\x16SELECT 1 /* ".as_slice(), &vec![b'x'; 4 << 20], b" */"].concat();
        let before = LIVE.load(SeqCst);
        let mut done = 0;
        for _ in 0..16 {
            if c.ask(&text).await[0] == 0xff {
                break;
            }
            c.recv().await.unwrap();
            done += 1;
        }
        let kept = (LIVE.load(SeqCst) - before) / MB;
        println!("{done} prepared statements of 4 MB keep {kept} MB");
        assert!(kept < 16, "{kept} MB, where the database's connections may hold 8 MB");
    });
}

/// And its variables, for which the client sends nothing.
#[test]
fn user_variables_are_bounded() {
    alone(async {
        let addr = real(Config { memory_bytes: 8 << 20, sleep_after: Duration::from_secs(60), ..quick() }).await;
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
        assert!(full < Duration::from_millis(20), "{full:?}");
    });
}
