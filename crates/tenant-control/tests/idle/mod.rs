//! What both products' `tests/idle.rs` measure with: the memory that is held and who allocated it, and
//! the process's own.
#![allow(dead_code)] // each test binary uses its own part of it

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};

/// Bytes allocated and not freed: what the process really holds, whatever the allocator keeps.
static LIVE: AtomicI64 = AtomicI64::new(0);

/// Bytes that are held now.
pub fn live() -> i64 {
    LIVE.load(Relaxed)
}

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
pub mod who {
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
                ["sqlite_", "mysql_", "kv_store", "budget", "tenant_", "code_sql", "roll_", "pg_storage", "tokio::", "object_store", "axum", "rusqlite", "moka", "hashbrown"].iter().any(|c| f.starts_with(c)) && !f.contains("poll") && !f.contains("closure")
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

pub fn asked(name: &str, or: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(or)
}

/// This process's memory as the system sees it, in KiB, and the processor time it had, in ms. What
/// can't be read is 0.
pub fn process() -> (u64, u64) {
    let read = |file: &str| std::fs::read_to_string(format!("/proc/self/{file}")).unwrap_or_default();
    let rss = read("status").lines().find_map(|l| l.strip_prefix("VmRSS:")?.split_whitespace().next()?.parse().ok()).unwrap_or(0);
    // (Fields 14 and 15, in hundredths of a second, after a name that may hold anything.)
    let stat = read("stat");
    let ticks = stat.rsplit(')').next().into_iter().flat_map(|s| s.split_whitespace().skip(11).take(2)).filter_map(|n| n.parse::<u64>().ok()).sum::<u64>();
    (rss, ticks * 10)
}
