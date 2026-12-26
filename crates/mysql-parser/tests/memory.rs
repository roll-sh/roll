//! What a text becomes in memory, and what the parser says it does: a server counts it while it parses (a
//! counting allocator, so one test alone in its file).

use mysql_parser::{Mode, parse, parse_within};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        PEAK.fetch_max(LIVE.fetch_add(l.size(), Relaxed) + l.size(), Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size(), Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

#[test]
fn a_tree_takes_about_what_is_counted() {
    for (start, part) in [
        ("INSERT INTO t VALUES (0)", ",(1)"),
        ("INSERT INTO t VALUES (0", ",1"),
        ("INSERT INTO t VALUES (0)", ", (1, 'it''s', 2.5, NULL, -7)"),
        ("SELECT 1", ",1"),
        ("SELECT 1", ",a"),
        ("SELECT 1", ",a.b"),
        ("SELECT 1", ",f(1)"),
        ("SELECT 1", ",NOW()"),
        ("SELECT 1 FROM t WHERE a IN (1", ",1"),
        ("SELECT 1 FROM t WHERE a", " OR a=1"),
        ("SELECT 1 FROM t", ",t"),
        ("SELECT 1", " UNION SELECT 1"),
        ("SELECT 1", ",CASE 1 WHEN 1 THEN 1 END"),
        ("SELECT 1", ",(SELECT 1)"),
        ("SELECT 1", ",COUNT(*)OVER()"),
        ("SET @a=1", ",@a=1"),
        ("CREATE TABLE t (a INT", ",b INT"),
    ] {
        let sql = format!("{start}{}", part.repeat(50_000));
        let sql = if start.matches('(').count() > start.matches(')').count() { sql + ")" } else { sql };
        let mut counted = 0;
        let before = LIVE.load(Relaxed);
        PEAK.store(before, Relaxed);
        let parsed = parse_within(sql.as_bytes(), &Mode::default(), &mut |n| {
            counted += n;
            true
        });
        let (peak, kept) = (PEAK.load(Relaxed) - before, LIVE.load(Relaxed) - before);
        parsed.unwrap_or_else(|e| panic!("{part}: {e}"));
        println!("{part:<32} counted {:>5} bytes each, {:>5} kept, {:>5} at most", counted / 50_000, kept / 50_000, peak / 50_000);
        // Never much less than it is, and not so much more that large inserts are refused for nothing.
        assert!(kept < 2 * counted && peak < 3 * counted && counted < 5 * peak / 2, "{part}: counted {counted}, {peak} at most");
    }

    // Without room the text ends there, whatever stands in it.
    let long = format!("SELECT 1{}; SELECT 2", ",1".repeat(50_000));
    let mut left = 4;
    let e = parse_within(long.as_bytes(), &Mode::default(), &mut |_| { left -= 1; left > 0 }).unwrap_err();
    assert_eq!((e.code, left), (1041, 0));
    // Nor does what follows a statement get lost when room ends between them.
    for n in 150..250 {
        let two = format!("SELECT 1{}; SELECT 2", ",1".repeat(n));
        match parse_within(two.as_bytes(), &Mode::default(), &mut |_| false) {
            Ok(p) => assert!(p.next.is_some()),
            Err(e) => assert_eq!(e.code, 1041),
        }
    }
    assert!(parse(long.as_bytes(), &Mode::default()).is_ok());
}
