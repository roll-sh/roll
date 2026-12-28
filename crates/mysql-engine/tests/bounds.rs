//! A statement that doubles its work or its memory with each level while it is bound and planned ends within its limits,
//! whatever its form. The forms that did are repaired, so here they are made to do it again.
#![cfg(debug_assertions)]

mod support;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering::Relaxed};
use std::time::{Duration, Instant};
use support::Server;

/// What the whole process holds, and the most it held.
struct Peak;
static LIVE: AtomicIsize = AtomicIsize::new(0);
static PEAK: AtomicIsize = AtomicIsize::new(0);

unsafe impl GlobalAlloc for Peak {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        PEAK.fetch_max(LIVE.fetch_add(l.size() as isize, Relaxed) + l.size() as isize, Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}

/// As in rolld.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<Peak> = thread_heap::Counting(Peak);

/// The most a statement may have here, and what it may be past that for a moment.
const MOST: usize = 32 << 20;
const PAST: isize = 64 << 20;
const TIME: Duration = Duration::from_millis(1_000);
/// The longest one may be bound when nobody ends it.
const BINDING: Duration = Duration::from_secs(3);

fn around(open: &str, middle: &str, close: &str) -> String {
    format!("{}{middle}{}", open.repeat(40), close.repeat(40))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn whatever_doubles_ends_within_its_limits() {
    assert!(thread_heap::counts());
    let s = Arc::new(Server::with(|o| (o.statement_most, o.binding) = (MOST, BINDING)).await);
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, n INT); INSERT INTO t VALUES (1, 1), (2, 2)").await;
    let right = (0..40).map(|i| format!("NATURAL RIGHT JOIN t b{i}")).collect::<Vec<_>>().join(" ");
    let left = format!("SELECT COUNT(*) FROM t a0 {}t a40{}", (1..40).map(|i| format!("LEFT JOIN (t a{i} ")).collect::<String>() + "LEFT JOIN (", (1..=40).rev().map(|i| format!(") ON a{i}.id = a{}.id", i - 1)).collect::<String>());
    let mut texts = Vec::new();
    for q in [format!("SELECT 1 FROM t z {right} LIMIT 1"), left] {
        texts.extend([format!("PREPARE s FROM '{q}'"), format!("EXPLAIN {q}"), q]);
    }
    for (open, close) in [("(", " BETWEEN 0 AND 1)"), ("((", ", 1) IN ((1, 1), (0, 1)))"), ("((1, ", ") IN ((1, 1), (id, 2)))"), ("((1, 2) IN ((", ", 2), (3, 4)))"), ("(SELECT ", " GROUP BY 1)"), ("(SELECT ", " AS a ORDER BY a)"), ("(SELECT ", " AS a FROM t GROUP BY a HAVING a > 0 LIMIT 1)"), ("(SELECT ", " BETWEEN 0 AND 1)")] {
        let e = around(open, "id", close);
        texts.extend([format!("SELECT {e} FROM t"), format!("EXPLAIN SELECT {e} FROM t"), format!("PREPARE s FROM 'SELECT {e} AS a FROM t ORDER BY 1'"), format!("UPDATE t SET n = {e}")]);
    }
    mysql_engine::DOUBLES.store(true, Relaxed);
    c.run(&format!("SET max_execution_time = {}", TIME.as_millis())).await;
    // Somebody else on the only worker there is.
    let (over, other) = (Arc::new(AtomicBool::new(false)), s.connect(Some("test")).await);
    let waits = tokio::spawn({
        let (over, mut other) = (over.clone(), other);
        async move {
            let mut longest = Duration::ZERO;
            while !over.load(Relaxed) {
                let began = Instant::now();
                assert_eq!(other.run("SELECT n FROM t WHERE id = 2").await, "2");
                longest = longest.max(began.elapsed());
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            longest
        }
    });
    let mut ended = std::collections::BTreeMap::<String, usize>::new();
    for sql in texts {
        let before = LIVE.load(Relaxed);
        PEAK.store(before, Relaxed);
        let (began, killer) = (Instant::now(), c.0.killer());
        // An UPDATE has no time limit of its own, nor has PREPARE.
        let (done, hears) = std::sync::mpsc::channel::<()>();
        let kills = std::thread::spawn(move || if hears.recv_timeout(TIME).is_err() {
            killer.kill_query();
            if hears.recv_timeout(Duration::from_secs(60)).is_err() {
                eprintln!("a statement goes on for ever, though it was killed");
                std::process::exit(101);
            }
        });
        let (back, said) = tokio::spawn(async move { let said = c.run(&sql).await; ((c, sql), said) }).await.unwrap();
        done.send(()).ok();
        kills.join().unwrap();
        let sql;
        (c, sql) = back;
        let (took, held) = (began.elapsed(), PEAK.load(Relaxed) - before);
        let code = said.split(' ').next().unwrap().to_string();
        println!("{took:>8.1?} {:>4} MB {code} {}", held >> 20, sql.chars().take(70).collect::<String>());
        assert!(["1041", "3024", "1317"].contains(&&*code), "{sql}: {said}");
        assert!(held < MOST as isize + PAST, "{} MB: {sql}", held >> 20);
        assert!(took < TIME + Duration::from_secs(5), "{took:?}: {sql}");
        *ended.entry(code).or_default() += 1;
    }
    // With no limit of the session's, and nobody who kills it: PREPARE, EXPLAIN and what changes rows have none anyway.
    c.run("SET max_execution_time = 0").await;
    let rows = around("((", "id", ", 1) IN ((1, 1), (0, 1)))");
    for sql in [format!("PREPARE s FROM 'SELECT {rows} FROM t'"), format!("EXPLAIN SELECT {rows} FROM t"), format!("SELECT {rows} FROM t"), format!("UPDATE t SET n = {rows}"), format!("DO (SELECT {rows} FROM t LIMIT 1)"), format!("CREATE VIEW v AS SELECT {rows} AS a FROM t"), format!("PREPARE s FROM 'SELECT 1 FROM t z {right} LIMIT 1'"), format!("EXPLAIN SELECT 1 FROM t z {right} LIMIT 1")] {
        let began = Instant::now();
        let said = c.run(&sql).await;
        println!("{:>8.1?} {}  {}", began.elapsed(), said.chars().take(90).collect::<String>(), sql.chars().take(40).collect::<String>());
        assert!(said.starts_with("3024"), "{sql}: {said}");
        assert!(began.elapsed() < BINDING + Duration::from_secs(5), "{:?}: {sql}", began.elapsed());
    }
    over.store(true, Relaxed);
    println!("{ended:?}; another waited {:.1?} at most", waits.await.unwrap());
    // (Its time and the KILL come at the same moment.)
    assert!(ended.contains_key("3024") || ended.contains_key("1317"), "{ended:?}");
    // By memory alone, however slow the machine is: nobody's time is over here, and nobody kills.
    let small = Server::with(|o| (o.statement_most, o.binding) = (MOST / 8, Duration::from_secs(600))).await;
    let mut alone = small.connect(Some("test")).await;
    alone.run("CREATE TABLE t (id INT PRIMARY KEY, n INT)").await;
    let sums = around("(SELECT ", "id", " AS a ORDER BY a)");
    for sql in [format!("SELECT {sums} FROM t"), format!("EXPLAIN SELECT {sums} FROM t"), format!("PREPARE s FROM 'SELECT {sums} FROM t'"), format!("UPDATE t SET n = {sums}")] {
        let before = LIVE.load(Relaxed);
        PEAK.store(before, Relaxed);
        let said = alone.run(&sql).await;
        let held = PEAK.load(Relaxed) - before;
        assert!(said.starts_with("1041") && held < (MOST / 8) as isize + PAST, "{} MB, {said}: {sql}", held >> 20);
    }
    mysql_engine::DOUBLES.store(false, Relaxed);
    // It was that statement which ended, and nothing else. What is counted of it is given back.
    assert_eq!(c.run("SELECT id FROM t WHERE id BETWEEN 1 AND 1").await, "1");
}
