//! What databases cost that nobody uses (docs/databases/README.md, "The budget"): nothing on the
//! node, and no request to object storage. `ROLL_IDLE_DATABASES=10000 ROLL_IDLE_SECONDS=60` is the
//! whole budget; by default a tenth of it in a few seconds, against a tenth of the bound. With 0
//! databases it measures a node that never had one, to compare with.
//! `ROLL_IDLE_WHO=1` says who allocated what is still held (slowly: it takes a stack for each allocation).

mod common;

use common::Shared;
use futures::StreamExt;
use serde_json::json;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::time::{Duration, Instant};

sqlite_worker::test_worker!();

/// Bytes allocated and not freed: what the process really holds, whatever the allocator keeps.
static LIVE: AtomicI64 = AtomicI64::new(0);

struct Counting;

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size() as i64, Relaxed);
        let p = unsafe { System.alloc(l) };
        who::note(p, Some(l.size()));
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as i64, Relaxed);
        who::note(p, None);
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Where what is held was allocated.
mod who {
    use std::backtrace::Backtrace;
    use std::cell::Cell;
    use std::collections::{BTreeMap, HashMap};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

    static ON: AtomicBool = AtomicBool::new(false);
    static HELD: Mutex<Option<HashMap<usize, (usize, Backtrace)>>> = Mutex::new(None);

    thread_local! {
        /// This thread allocates for the notes themselves.
        static OWN: Cell<bool> = const { Cell::new(false) };
    }

    /// Memory at `p` was taken, or (without a size) given back.
    pub fn note(p: *mut u8, size: Option<usize>) {
        if !ON.load(Relaxed) || OWN.try_with(|o| o.replace(true)).unwrap_or(true) {
            return;
        }
        let new = size.map(|n| (n, Backtrace::force_capture()));
        let old = HELD.lock().unwrap().as_mut().and_then(|h| match new {
            Some(new) => h.insert(p as usize, new),
            None => h.remove(&(p as usize)),
        });
        drop(old);
        OWN.set(false);
    }

    pub fn start() {
        *HELD.lock().unwrap() = Some(HashMap::new());
        ON.store(true, Relaxed);
    }

    /// By the innermost functions of roll's crates and those it calls most, the largest first.
    pub fn print() {
        ON.store(false, Relaxed);
        let mut by: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        for (size, stack) in HELD.lock().unwrap().take().unwrap_or_default().into_values() {
            let stack = stack.to_string();
            let frames = stack.lines().filter_map(|l| l.trim().split_once(": ").map(|f| f.1)).filter(|f| {
                let f = f.trim_start_matches(['<', '&']);
                ["sqlite_", "tenant_", "code_sql", "roll_", "pg_storage", "tokio::", "object_store", "axum", "rusqlite", "moka", "hashbrown"].iter().any(|c| f.starts_with(c)) && !f.contains("poll") && !f.contains("closure")
            });
            let of = by.entry(frames.take(5).collect::<Vec<_>>().join("\n        < ")).or_default();
            *of = (of.0 + size, of.1 + 1);
        }
        let mut by: Vec<_> = by.into_iter().collect();
        by.sort_by_key(|(_, (bytes, _))| std::cmp::Reverse(*bytes));
        for (at, (bytes, n)) in by.into_iter().take(25) {
            println!("{bytes:>9} bytes in {n} from {at}");
        }
    }
}

fn asked(name: &str, or: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(or)
}

/// This process's memory as the system sees it, in KiB, and the processor time it had, in ms. What
/// can't be read is 0.
fn process() -> (u64, u64) {
    let read = |file: &str| std::fs::read_to_string(format!("/proc/self/{file}")).unwrap_or_default();
    let rss = read("status").lines().find_map(|l| l.strip_prefix("VmRSS:")?.split_whitespace().next()?.parse().ok()).unwrap_or(0);
    // (Fields 14 and 15, in hundredths of a second, after a name that may hold anything.)
    let stat = read("stat");
    let ticks = stat.rsplit(')').next().into_iter().flat_map(|s| s.split_whitespace().skip(11).take(2)).filter_map(|n| n.parse::<u64>().ok()).sum::<u64>();
    (rss, ticks * 10)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn databases_nobody_uses_cost_nothing() {
    if sqlite_worker::is_worker() {
        return;
    }
    let (databases, seconds) = (asked("ROLL_IDLE_DATABASES", 1_000), asked("ROLL_IDLE_SECONDS", 5));
    let shared = Shared::new("sqlite_idle");
    let n = shared.node_with("test", Duration::from_millis(500)).await;
    // Each made and used once, then all of them let go and counted.
    let last = parking_lot::Mutex::new(String::new());
    let use_once = async |count: u64| {
        futures::stream::iter(0..count)
            .for_each_concurrent(16, |i| {
                let (n, last) = (&n, &last);
                async move {
                    let d = n.ok("POST", "/v1/sqlite/databases", json!({ "name": format!("d{i}"), "token": false })).await;
                    let statements = json!({ "statements": [{ "sql": "CREATE TABLE t (a)" }, { "sql": "INSERT INTO t VALUES (1)" }] });
                    n.ok("POST", &format!("/v1/sqlite/databases/{}/query", d["id"].as_str().unwrap()), statements).await;
                    *last.lock() = d["id"].as_str().unwrap().to_string();
                }
            })
            .await;
        let started = Instant::now();
        while n.sqlite.engine.open_now() > 0 {
            assert!(started.elapsed() < Duration::from_secs(30), "{} databases are still open", n.sqlite.engine.open_now());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        n.sqlite.control.usage.flush().await;
        assert_eq!(n.sqlite.control.usage.pending(), 0);
    };
    // What a node has once it was in use: its pools and caches of everything but databases.
    use_once(if databases == 0 { 0 } else { 64 }).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let empty = LIVE.load(Relaxed);
    if asked("ROLL_IDLE_WHO", 0) > 0 {
        who::start();
    }
    let started = Instant::now();
    use_once(databases).await;
    println!("{databases} databases made, used and let go in {:.1?}", started.elapsed());

    tokio::time::sleep(Duration::from_secs(2)).await;
    let (before, held) = (n.sqlite.control.log.stats(), LIVE.load(Relaxed) - empty);
    println!("{held} bytes held for {databases} idle databases");
    who::print();
    let (_, cpu) = process();
    tokio::time::sleep(Duration::from_secs(seconds)).await;
    let (rss, after) = process();
    println!("{} ms of processor time in {seconds} s, {rss} KiB resident, {} bytes allocated", after - cpu, LIVE.load(Relaxed));
    assert_eq!(n.sqlite.control.log.stats(), before, "an idle node asked object storage for something");
    // (The notes of who holds what are held too.)
    let bound = (2 << 20) * databases as i64 / 10_000 + (64 << 10);
    assert!(held < bound || asked("ROLL_IDLE_WHO", 0) > 0, "{held} bytes held for {databases} idle databases");
    if databases > 0 {
        let started = Instant::now();
        n.ok("POST", &format!("/v1/sqlite/databases/{}/query", last.lock()), json!({ "sql": "SELECT a FROM t" })).await;
        let (one, now) = (started.elapsed(), n.sqlite.control.log.stats());
        println!("the first answer of one that slept after {one:.1?}, with {} GET and {} PUT", now.gets - before.gets, now.puts - before.puts);
    }
}
