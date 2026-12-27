//! What a text becomes in memory, and what the parser says it does: a server counts it while it parses (a
//! counting allocator, so one test alone in its file).

use mysql_parser::ast::{InsertSource, StatementKind};
use mysql_parser::{Mode, parse, parse_shared, parse_within, rows};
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
        ("INSERT INTO t VALUES (a)", ",(1)"),
        ("INSERT INTO t VALUES (a", ",1"),
        ("INSERT INTO t VALUES (a)", ", (1, 'it''s', 2.5, NULL, -7)"),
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
        let parsed = parse_within(sql.as_bytes(), &Mode::default(), &mut |n, l| {
            counted += n + l;
            true
        });
        let (peak, kept) = (PEAK.load(Relaxed) - before, LIVE.load(Relaxed) - before);
        parsed.unwrap_or_else(|e| panic!("{part}: {e}"));
        println!("{part:<32} counted {:>5} bytes each, {:>5} kept, {:>5} at most", counted / 50_000, kept / 50_000, peak / 50_000);
        // Never much less than it is, and not so much more that large inserts are refused for nothing.
        assert!(kept < 2 * counted && peak < 3 * counted && counted < 5 * peak / 2, "{part}: counted {counted}, {peak} at most");
    }

    // Rows of literals alone take nothing until they are read, and then what the few that are read do.
    let long = format!("INSERT INTO t VALUES (0){}", ",(1,0,-1,NULL)".repeat(100_000));
    let mut counted = 0;
    let before = LIVE.load(Relaxed);
    PEAK.store(before, Relaxed);
    let parsed = parse_within(long.as_bytes(), &Mode::default(), &mut |n, l| { counted += n + l; true }).unwrap();
    let StatementKind::Insert(i) = &parsed.statement.kind else { panic!() };
    let InsertSource::Listed { span, rows: 100_001 } = i.source else { panic!("{:?}", parsed.statement.span) };
    assert!(PEAK.load(Relaxed) - before < 4096 && counted == 0);
    let (some, next) = rows(&span.of(long.as_bytes()).to_vec().into(), &Mode::default(), 32 << 10, &mut |n, l| { counted += n + l; true }).unwrap();
    assert!((2000..3000).contains(&some.len()) && next < 33 << 10 && counted < 3 << 20, "{} rows to {next}, {counted}", some.len());
    // Nor is a literal copied that there is no room for.
    let blob = format!("SELECT '{}'", "x".repeat(8 << 20));
    PEAK.store(LIVE.load(Relaxed), Relaxed);
    let before = LIVE.load(Relaxed);
    assert_eq!(parse_within(blob.as_bytes(), &Mode::default(), &mut |_, _| false).unwrap_err().code, 1041);
    assert!(PEAK.load(Relaxed) - before < 4096);

    // With room it is a part of the text, unless something in it means something else.
    for (inside, copied) in [("x", false), ("''", true), ("\\n", true)] {
        let sql = bytes::Bytes::from(format!("INSERT INTO t VALUES ('{}')", inside.repeat(1 << 20)));
        let mut counted = 0;
        let before = LIVE.load(Relaxed);
        PEAK.store(before, Relaxed);
        let parsed = parse_shared(&sql, &Mode::default(), &mut |n, l| { counted += n + l; true }).unwrap();
        let most = PEAK.load(Relaxed) - before;
        assert!(if copied { most >= 1 << 20 && counted >= 1 << 20 } else { most < 64 << 10 && counted < 64 << 10 }, "{inside}: {most}, counted {counted}");
        drop(parsed);
    }

    // Without room the text ends there, whatever stands in it.
    let long = format!("SELECT 1{}; SELECT 2", ",1".repeat(50_000));
    let mut left = 4;
    let e = parse_within(long.as_bytes(), &Mode::default(), &mut |_, _| { left -= 1; left > 0 }).unwrap_err();
    assert_eq!((e.code, left), (1041, 0));
    // Nor does what follows a statement get lost when room ends between them.
    for n in 150..250 {
        let two = format!("SELECT 1{}; SELECT 2", ",1".repeat(n));
        match parse_within(two.as_bytes(), &Mode::default(), &mut |_, _| false) {
            Ok(p) => assert!(p.next.is_some()),
            Err(e) => assert_eq!(e.code, 1041),
        }
    }
    assert!(parse(long.as_bytes(), &Mode::default()).is_ok());
}
