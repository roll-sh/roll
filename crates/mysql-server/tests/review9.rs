//! rv-wire: rows that wait until what they were read from is stored: what they hold meanwhile, and what of it is counted.

mod common;

use budget::{Budget, Share};
use common::*;
use mysql_server::{Config, Node};
use object_store::throttle::{ThrottleConfig, ThrottledStore};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering::SeqCst};
use std::time::{Duration, Instant};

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
static COUNTING: thread_heap::Counting<Counting> = thread_heap::Counting(Counting);

const MB: isize = 1 << 20;

/// What is allocated beyond `before`, and what the node counts, in MB, a while from now.
async fn held(memory: &Arc<Budget>, before: isize, after: Duration) -> (isize, isize) {
    tokio::time::sleep(after).await;
    ((LIVE.load(SeqCst) - before) / MB, memory.held() as isize / MB)
}

/// What a database may have by default, in MB.
const MAY: isize = 192;

/// A node with one database, whose storage can be made slow, and a client of it.
async fn node() -> (Arc<ThrottledStore<object_store::memory::InMemory>>, Arc<Budget>, std::net::SocketAddr, Client) {
    let slow = Arc::new(ThrottledStore::new(object_store::memory::InMemory::new(), ThrottleConfig::default()));
    let bucket = pg_storage::Objects::over(slow.clone(), "memory");
    let store = kv_store::Store::new(tenant_log::Log::start("node", bucket, Default::default()).await.unwrap(), Default::default()).unwrap();
    store.create("mysql/my-1", Duration::from_secs(3600)).await.unwrap();
    let users = Arc::new(Users::default());
    // (As a node has it by default.)
    let memory = Budget::new(Share { node: 2048 << 20, owner: 256 << 20, database: MAY as usize * MB as usize });
    let node = Node::new(Config { memory: memory.clone(), sleep_after: Duration::from_secs(600), ..quick() }, users.clone(), mysql(store, &users));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(node.serve_listener(listener, None));
    let mut writes = Client::connect(addr, "app.my-1").await;
    for q in ["CREATE DATABASE d", "CREATE TABLE d.t (n INT PRIMARY KEY, v INT)", "INSERT INTO d.t VALUES (1, 0), (2, 0), (3, 0), (4, 0), (5, 0), (6, 0), (7, 0), (8, 0), (9, 0), (10, 0)"] {
        writes.query(q).await.unwrap();
    }
    (slow, memory, addr, writes)
}

/// `readers` connections of one database run `sql`, a locking read outside a transaction, after a commit that storage takes 6 s for. What
/// is held 3 s later, with all clients there and with all of them gone; and what the database may have.
async fn beside_a_commit(what: &str, readers: usize, sql: &str) -> Vec<String> {
    let (slow, memory, addr, mut writes) = node().await;
    let mut wrong = vec![];
    for leave in [false, true] {
        let mut all = vec![];
        for _ in 0..readers {
            let mut c = Client::connect(addr, "app.my-1").await;
            c.query("SELECT COUNT(*) FROM d.t FOR SHARE").await.unwrap();
            all.push(c);
        }
        let before = LIVE.load(SeqCst);
        slow.config_mut(|c| c.wait_put_per_call = Duration::from_secs(6));
        writes.command(b"\x03UPDATE d.t SET v = v + 1").await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let began = Instant::now();
        for c in &mut all {
            c.command(&[b"\x03", sql.as_bytes()].concat()).await;
        }
        let (has, counted) = held(&memory, before, Duration::from_secs(3)).await;
        println!("KEPT {what}, {readers} readers, storage at work: {has} MB are held, {counted} counted, {MAY} allowed");
        if has > MAY + MAY / 4 {
            wrong.push(format!("{what}: {has} MB held, {counted} counted"));
        }
        if leave {
            all.clear();
            let (has, counted) = held(&memory, before, Duration::from_secs(1)).await;
            println!("KEPT {what}, a second after all have gone: {has} MB are held, {counted} counted");
        }
        slow.config_mut(|c| c.wait_put_per_call = Duration::ZERO);
        writes.result().await;
        // (Read by nobody yet: a slow client's.)
        let (has, counted) = held(&memory, before, Duration::from_secs(1)).await;
        println!("KEPT {what}, stored after {:.1?}, and nobody has read: {has} MB are held, {counted} counted", began.elapsed());
        let (mut rows, mut errors) = (0, vec![]);
        for mut c in all {
            match c.result().await.last() {
                Some(p) if p[0] == 0xff => errors.push(error(p)),
                _ => rows += 1,
            }
        }
        println!("KEPT {what}: {rows} have their answer, {} an error, {:?}", errors.len(), errors.first());
    }
    wrong
}

/// Each answer is one row of 40 MB; and each is 1,000 rows of 8 KB.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rows_that_wait_to_be_stored_are_counted() {
    let mut wrong = beside_a_commit("a row of 40 MB", 12, "SELECT REPEAT('x', 40000000) FROM d.t WHERE n = 1 FOR SHARE").await;
    wrong.extend(beside_a_commit("rows of 8 KB", 200, "SELECT REPEAT('x', 8000) FROM d.t a JOIN d.t b JOIN d.t c FOR SHARE").await);
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Clients that ask for a row of 40 MB, and leave while it waits to be stored: again and again, as long as storage takes for one commit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_leaves_and_comes_back_holds_no_more() {
    let (slow, memory, addr, mut writes) = node().await;
    let before = LIVE.load(SeqCst);
    slow.config_mut(|c| c.wait_put_per_call = Duration::from_secs(14));
    writes.command(b"\x03UPDATE d.t SET v = v + 1").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut most = 0;
    for wave in 1..=6 {
        let mut all = vec![];
        for _ in 0..4 {
            // (Its login reads nothing of a table.)
            let mut c = Client::connect(addr, "app.my-1").await;
            c.command(b"\x03SELECT REPEAT('x', 40000000) FROM d.t WHERE n = 1 FOR SHARE").await;
            all.push(c);
        }
        tokio::time::sleep(Duration::from_millis(1200)).await;
        drop(all);
        let (has, counted) = held(&memory, before, Duration::from_millis(500)).await;
        println!("KEPT after wave {wave} of four who have left: {has} MB are held, {counted} counted, {MAY} allowed");
        most = most.max(has);
    }
    slow.config_mut(|c| c.wait_put_per_call = Duration::ZERO);
    assert!(most <= MAY + MAY / 4, "{most} MB are held for a database that may have {MAY}");
}

/// Two hundred who read rows of 8 KB, 8 MB each, with nothing on its way to storage: how many have an error.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement"]
async fn two_hundred_answers_of_8_mb() {
    let (_slow, memory, addr, _writes) = node().await;
    for lock in ["", "FOR SHARE"] {
        let mut all = vec![];
        for _ in 0..200 {
            let mut c = Client::connect(addr, "app.my-1").await;
            c.command(format!("\x03SELECT REPEAT('x', 8000) FROM d.t a JOIN d.t b JOIN d.t c {lock}").as_bytes()).await;
            all.push(c);
        }
        let (_, counted) = held(&memory, 0, Duration::from_secs(3)).await;
        let (mut rows, mut errors) = (0, vec![]);
        for mut c in all {
            match c.result().await.last() {
                Some(p) if p[0] == 0xff => errors.push(error(p)),
                _ => rows += 1,
            }
        }
        println!("KEPT with nothing on its way, {lock:?}: {counted} MB counted while nobody read, {rows} have their answer, {} an error, {:?}", errors.len(), errors.first());
    }
}
