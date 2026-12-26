//! What one connection may make the node hold, however it asks (a counting allocator; one at a time).

mod common;

use common::*;
use mysql_proto::cap;
use mysql_server::Config;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering::SeqCst};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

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
static COUNTING: Counting = Counting;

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
    let s = server(Config { asleep_bytes: 200_000, ..quick() }, None).await;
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
    assert!(more < 20 && each < 64 << 10, "{more} more open files, {each} bytes each; cursor_bytes (1 GB) allows about 3,900 such cursors to a database");
    });
}
