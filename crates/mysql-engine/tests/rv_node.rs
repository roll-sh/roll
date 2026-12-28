//! Review rv-engine: can one tenant's statement take the node down, or stall it for the others? Each test that fails
//! is a finding. Sizes are small on purpose: a client writes a larger number.
//!
//! Run in release, one at a time: `cargo test --release -p mysql-engine --test rv_node -- --test-threads=1 --nocapture`
#![cfg(not(debug_assertions))]

use async_trait::async_trait;
use budget::{Budget, Hold, Share, Who};
use kv_store::{Store, StoreOptions};
use mysql_engine::{Access, ClientOptions, Column, Done, Engine, Login, Options, Room, Session, Sink, Work, WorkOptions};
use mysql_types::{Result, Value};
use pg_storage::{Objects, StorageConfig};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};
use tenant_log::{Log, LogConfig};

struct Counting;
static LIVE: AtomicIsize = AtomicIsize::new(0);
static PEAK: AtomicIsize = AtomicIsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        PEAK.fetch_max(LIVE.fetch_add(l.size() as isize, Relaxed) + l.size() as isize, Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static COUNTING: thread_heap::Counting<Counting> = thread_heap::Counting(Counting);

const MB: isize = 1 << 20;

/// What a database may have on the fleet's nodes of 4 GB: 96 MB.
struct Of(Arc<Budget>);

impl Room for Of {
    fn hold(&self) -> Hold {
        self.0.nothing(&self.who())
    }
    fn who(&self) -> Who {
        Who::new("a", "a")
    }
}

struct Node {
    engine: Arc<Engine>,
    room: Arc<Of>,
    _dir: tempfile::TempDir,
}

/// Forgets what it is sent.
#[derive(Default)]
struct Nobody {
    rows: usize,
}

#[async_trait]
impl Sink for Nobody {
    async fn columns(&mut self, _: &[Column]) -> Result<()> {
        Ok(())
    }
    async fn rows(&mut self, rows: &[Vec<Value>]) -> Result<()> {
        self.rows += rows.len();
        Ok(())
    }
    async fn done(&mut self, _: &Done) -> Result<()> {
        Ok(())
    }
}

impl Node {
    async fn start() -> Node {
        let dir = tempfile::tempdir().unwrap();
        let spill = dir.path().join("spill");
        std::fs::create_dir(&spill).unwrap();
        let work = Work::new(WorkOptions::new(spill.clone())).unwrap();
        let objects = Objects::new(&StorageConfig::Local(dir.path().into())).unwrap();
        let log = Log::start("test", objects, LogConfig { min_gap: Duration::ZERO, ..LogConfig::default() }).await.unwrap();
        let store = Store::new(log, StoreOptions { spill_dir: Some(spill), ..StoreOptions::default() }).unwrap();
        store.create("mysql/a", Duration::from_secs(3600)).await.unwrap();
        let share = 96 << 20;
        let room = Arc::new(Of(Budget::new(Share { node: 237 << 20, owner: share, database: share })));
        let engine = Engine::open(Options { store, tenant: "mysql/a".into(), work, directory: None, sleepers: None, room: Some(room.clone()) }).await.unwrap();
        let n = Node { engine, room, _dir: dir };
        let mut s = n.session(None).await;
        run(&mut s, "CREATE DATABASE test").await;
        n
    }

    async fn session(&self, database: Option<&str>) -> Session {
        static NEXT: AtomicU32 = AtomicU32::new(1);
        let login = Login {
            connection_id: NEXT.fetch_add(1, Relaxed), user: "app".into(), host: "localhost".into(), access: Access::Full, database: database.map(Into::into), collation: 255,
            options: ClientOptions { multi_statements: true, ..ClientOptions::default() }, ..Login::default()
        };
        self.engine.connect(login).await.unwrap()
    }
}

async fn run(s: &mut Session, sql: &str) -> String {
    let mut sink = Nobody::default();
    match s.execute(sql.as_bytes(), &mut sink).await {
        Ok(()) => format!("{} rows", sink.rows),
        Err(e) => format!("{} {}", e.code, e.message.chars().take(160).collect::<String>()),
    }
}

/// The most it allocates over what there was, and the most that was counted meanwhile.
async fn peak(n: &Node, sql: &str) -> (isize, isize, String) {
    let mut s = n.session(Some("test")).await;
    let counted = Arc::new(AtomicU64::new(0));
    let over = Arc::new(AtomicBool::new(false));
    let (room, c, o) = (n.room.clone(), counted.clone(), over.clone());
    let watch = std::thread::spawn(move || while !o.load(Relaxed) {
        c.fetch_max(room.0.held() as u64, Relaxed);
        std::thread::sleep(Duration::from_micros(500));
    });
    let before = LIVE.load(Relaxed);
    PEAK.store(before, Relaxed);
    let began = Instant::now();
    let said = run(&mut s, sql).await;
    let most = (PEAK.load(Relaxed) - before) / MB;
    over.store(true, Relaxed);
    watch.join().unwrap();
    let counted = counted.load(Relaxed) as isize / MB;
    println!("{most:>6} MB allocated, {counted:>3} MB counted, {:.1} s: {}\n        {said}", began.elapsed().as_secs_f64(), sql.chars().take(150).collect::<String>());
    (most, counted, said)
}

const NUMBERS: &str = "WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < ";

fn numbers(n: usize) -> String {
    format!("{NUMBERS}{n})")
}

/// Twice what the database may have, and a bit.
const MOST: isize = 250;

#[tokio::test(flavor = "multi_thread")]
async fn n1_one_wide_row() {
    let n = Node::start().await;
    let list: Vec<String> = (0..12).map(|i| format!("REPEAT('{i:x}', 60000000)")).collect();
    let (most, ..) = peak(&n, &format!("SELECT {}", list.join(", "))).await;
    let by_row: Vec<String> = (0..12).map(|i| format!("REPEAT(CONCAT(n, '{i:x}'), 30000000)")).collect();
    let (rows, ..) = peak(&n, &format!("SELECT {} FROM (SELECT 1 AS n UNION SELECT 2) x", by_row.join(", "))).await;
    assert!(most < MOST && rows < MOST, "a statement of 400 bytes takes {most} MB, and {rows} MB");
}

#[tokio::test(flavor = "multi_thread")]
async fn n2_the_greatest_of_each_group() {
    let n = Node::start().await;
    let mut s = n.session(Some("test")).await;
    println!("{}", run(&mut s, "CREATE TABLE t (id INT PRIMARY KEY, b LONGTEXT)").await);
    println!("{}", run(&mut s, &format!("SET cte_max_recursion_depth = 100000; INSERT INTO t {} SELECT n, REPEAT(CHAR(65 + n % 26), 1000000) FROM q", numbers(400))).await);
    // The store's own cache fills first, which isn't the statement's; and the same rows are read without groups.
    peak(&n, "SELECT SUM(LENGTH(b)) FROM t").await;
    let (read, ..) = peak(&n, "SELECT SUM(LENGTH(b)) FROM t").await;
    let (max, ..) = peak(&n, "SELECT LENGTH(m) FROM (SELECT id, MAX(b) AS m FROM t GROUP BY id) x").await;
    let (any, ..) = peak(&n, "SELECT LENGTH(b) FROM (SELECT id, b FROM t GROUP BY id) x").await;
    println!("reading them alone: {read} MB");
    assert!(max < MOST && any < MOST, "MAX() of each of 400 groups takes {max} MB, a group's own column {any} MB");
}

#[tokio::test(flavor = "multi_thread")]
async fn n3_arrays_over_a_window() {
    let n = Node::start().await;
    let (most, ..) = peak(&n, &format!("SET cte_max_recursion_depth = 100000; {} SELECT JSON_LENGTH(a) FROM (SELECT JSON_ARRAYAGG(n) OVER (ORDER BY n) AS a FROM q) x", numbers(6000))).await;
    assert!(most < MOST, "6,000 rows take {most} MB");
}

#[tokio::test(flavor = "multi_thread")]
async fn n4_a_document_of_small_values() {
    let n = Node::start().await;
    let (most, ..) = peak(&n, "SELECT JSON_LENGTH(CONCAT('[', REPEAT('1,', 30000000), '1]'))").await;
    assert!(most < MOST, "one call takes {most} MB");
}

#[tokio::test(flavor = "multi_thread")]
async fn n5_words_of_a_long_text() {
    let n = Node::start().await;
    let mut s = n.session(Some("test")).await;
    run(&mut s, "CREATE TABLE t (id INT PRIMARY KEY, b LONGTEXT, FULLTEXT KEY b (b))").await;
    let (most, ..) = peak(&n, "INSERT INTO t VALUES (1, REPEAT('a ', 30000000))").await;
    assert!(most < MOST, "one row takes {most} MB");
}

#[tokio::test(flavor = "multi_thread")]
async fn n6_information_schema_of_many_columns() {
    let n = Node::start().await;
    let mut s = n.session(Some("test")).await;
    let columns: Vec<String> = (0..1000).map(|i| format!("a_column_with_a_name_{i} INT COMMENT 'something is said of it'")).collect();
    for t in 0..150 {
        let said = run(&mut s, &format!("CREATE TABLE t{t} ({})", columns.join(", "))).await;
        assert_eq!(said, "0 rows");
    }
    let (most, ..) = peak(&n, "SELECT COUNT(*) FROM information_schema.columns").await;
    assert!(most < MOST, "150 tables of 1,000 columns take {most} MB");
}

/// How long the last of `n` waits takes to begin.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn n7_many_wait_for_one_lock() {
    let node = Arc::new(Node::start().await);
    let mut first = node.session(None).await;
    run(&mut first, "DO GET_LOCK('x', 0)").await;
    let mut waiting = Vec::new();
    let mut took = Vec::new();
    for n in [250, 500, 1000, 2000] {
        while waiting.len() < n {
            let mut s = node.session(None).await;
            waiting.push(tokio::spawn(async move { run(&mut s, "DO GET_LOCK('x', 600)").await }));
            if waiting.len() % 50 == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        let mut one = node.session(None).await;
        let began = Instant::now();
        run(&mut one, "DO GET_LOCK('x', 0)").await;
        took.push((n, began.elapsed()));
        println!("{n} wait: one more takes {:?}", began.elapsed());
    }
    waiting.iter().for_each(|w| w.abort());
    // (5,000 connections are allowed to one database.)
    assert!(took[3].1 < Duration::from_millis(100), "each of them holds the one lock all of the database's names are under: {took:?}");
}

/// The longest that nothing else ran on the thread that runs the statement.
async fn silence(node: &Node, sql: &str) -> (Duration, Duration, String) {
    let longest = Arc::new(AtomicU64::new(0));
    let l = longest.clone();
    let beat = tokio::spawn(async move {
        let mut last = Instant::now();
        loop {
            tokio::time::sleep(Duration::from_millis(1)).await;
            l.fetch_max(last.elapsed().as_micros() as u64, Relaxed);
            last = Instant::now();
        }
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    longest.store(0, Relaxed);
    let mut s = node.session(Some("test")).await;
    let began = Instant::now();
    // On the one worker there is, which what takes long may hand on; the test itself has a thread of its own.
    let asked = sql.to_string();
    let said = tokio::spawn(async move { run(&mut s, &asked).await }).await.unwrap();
    let took = began.elapsed();
    tokio::time::sleep(Duration::from_millis(5)).await;
    beat.abort();
    let longest = Duration::from_micros(longest.load(Relaxed));
    println!("{:.2} s, of which {:.2} s without a pause: {}\n        {said}", took.as_secs_f64(), longest.as_secs_f64(), sql.chars().take(170).collect::<String>());
    (took, longest, said)
}

/// On one thread, as each statement has one of the node's two.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn n8_a_statement_gives_way_to_others() {
    let n = Node::start().await;
    let mut s = n.session(Some("test")).await;
    run(&mut s, &format!("CREATE TABLE t (id INT PRIMARY KEY, k INT); SET cte_max_recursion_depth = 100000; INSERT INTO t {} SELECT n, n FROM q", numbers(2000))).await;
    let mut worst = Duration::ZERO;
    for q in [
        "SELECT COUNT(*) FROM t a, t b".to_string(),
        "SET max_execution_time = 100; SELECT COUNT(*) FROM t a, t b WHERE a.k + b.k = 7".to_string(),
        format!("SET cte_max_recursion_depth = 100000; {} SELECT COUNT(*), MAX(s) FROM (SELECT SUM(n) OVER (ORDER BY n ROWS BETWEEN 10000 PRECEDING AND CURRENT ROW) AS s FROM q) x", numbers(20000)),
    ] {
        worst = worst.max(silence(&n, &q).await.1);
    }
    assert!(worst < Duration::from_millis(500), "nothing else runs on its thread for {worst:?}; rolld has as many as processors, two on the fleet's nodes");
}

/// As on the fleet's nodes: two threads for everybody, and two statements of one tenant.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn n15_two_statements_hold_the_node() {
    let n = Arc::new(Node::start().await);
    let mut s = n.session(Some("test")).await;
    run(&mut s, &format!("CREATE TABLE t (id INT PRIMARY KEY, k INT); SET cte_max_recursion_depth = 100000; INSERT INTO t {} SELECT n, n FROM q", numbers(2000))).await;
    let mut seen = Vec::new();
    for statements in [0, 1, 2, 4] {
        let mut busy = Vec::new();
        for _ in 0..statements {
            let n = n.clone();
            busy.push(tokio::spawn(async move {
                let mut s = n.session(Some("test")).await;
                let began = Instant::now();
                let said = run(&mut s, "SELECT COUNT(*) FROM t a, t b").await;
                (began, began.elapsed(), said)
            }));
        }
        // Not the runtime's sleep: its timers don't fire either while both threads are taken.
        std::thread::sleep(Duration::from_millis(50));
        // Another tenant's connection, which asks for next to nothing. Until it is given a thread at all counts too.
        let asked = Instant::now();
        let other = tokio::spawn(async move {
            let (began, mut longest, mut beats) = (Instant::now(), asked.elapsed(), 0u32);
            while began.elapsed() < Duration::from_secs(4) {
                let t = Instant::now();
                tokio::time::sleep(Duration::from_millis(1)).await;
                longest = longest.max(t.elapsed());
                beats += 1;
            }
            (began, longest, beats)
        });
        let (from, longest, beats) = other.await.unwrap();
        for b in busy {
            let (began, took, said) = b.await.unwrap();
            println!("   a statement: {took:?}, {said}; the other connection began {:?} after it", from.saturating_duration_since(began));
        }
        println!("   {beats} sleeps in 4 s");
        println!("{statements} statements at work: another connection waits up to {longest:?}");
        seen.push(longest);
    }
    assert!(seen.iter().all(|l| *l < Duration::from_millis(500)), "{seen:?}");
}

/// How long a statement goes on after KILL QUERY.
async fn killed(node: &Arc<Node>, sql: String) -> Duration {
    let mut s = node.session(Some("test")).await;
    let killer = s.killer();
    let shown = sql.chars().take(150).collect::<String>();
    let running = tokio::spawn(async move { run(&mut s, &sql).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let began = Instant::now();
    killer.kill_query();
    let said = tokio::time::timeout(Duration::from_secs(120), running).await;
    let took = began.elapsed();
    println!("{:.2} s after KILL: {shown}\n        {:?}", took.as_secs_f64(), said.map(|s| s.unwrap()));
    took
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn n9_kill_ends_a_function() {
    let node = Arc::new(Node::start().await);
    let list = |v: u32, n: usize| format!("CONCAT('[', REPEAT('{v},', {n}), '{v}]')");
    let mut late = Vec::new();
    for (what, sql) in [
        ("JSON_OVERLAPS", format!("SELECT JSON_OVERLAPS({}, {})", list(1, 60_000), list(2, 60_000))),
        ("JSON_CONTAINS", format!("SELECT JSON_CONTAINS(CONCAT('[', REPEAT('2,', 60000), '1]'), {})", list(1, 60_000))),
        ("LOCATE", "SELECT LOCATE(CONCAT(REPEAT('a', 60000), 'b'), REPEAT('a', 200000))".to_string()),
        ("LIKE", "SELECT REPEAT('a', 200000) LIKE CONCAT('%', REPEAT('a', 20000), 'b%')".to_string()),
    ] {
        let took = killed(&node, sql).await;
        if took > Duration::from_secs(1) {
            late.push((what, took));
        }
    }
    assert!(late.is_empty(), "they don't look for KILL: {late:?}");
}

/// Conditions compared with one another while the join is planned.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn n10_planning() {
    let node = Arc::new(Node::start().await);
    let mut s = node.session(Some("test")).await;
    let keys: Vec<String> = (0..12).map(|a| (0..5).map(move |b| (a, b)).filter(|(a, b)| a != b).map(|(a, b)| format!("KEY (c{a}, c{b})")).collect::<Vec<_>>().join(", ")).collect();
    let columns: Vec<String> = (0..12).map(|c| format!("c{c} INT")).collect();
    println!("{}", run(&mut s, &format!("CREATE TABLE a (id INT PRIMARY KEY, {}, {})", columns.join(", "), keys.join(", "))).await);
    let mut took = Vec::new();
    for n in [200, 400, 800] {
        let on = vec!["x.id = y.id"; n].join(" AND ");
        let consts: Vec<String> = (0..n).map(|i| format!("x.id = {i}")).collect();
        let q = format!("EXPLAIN SELECT 1 FROM a x JOIN a y ON {on} WHERE {}", consts.join(" AND "));
        let began = Instant::now();
        let said = run(&mut s, &q).await;
        took.push((n, q.len(), began.elapsed()));
        println!("{n} and {n} conditions, {} bytes: {:?} {said}", q.len(), began.elapsed());
    }
    let mut joined = Vec::new();
    for n in [15, 30, 60] {
        let from: Vec<String> = (0..n).map(|i| format!("a t{i}")).collect();
        let on: Vec<String> = (1..n).map(|i| format!("t{i}.c1 = t{}.c2 AND t{i}.c3 = t0.c4", i - 1)).collect();
        let q = format!("EXPLAIN SELECT 1 FROM {} WHERE {}", from.join(", "), on.join(" AND "));
        let began = Instant::now();
        let said = run(&mut s, &q).await;
        joined.push((n, began.elapsed()));
        println!("a join of {n}, {} bytes: {:?} {said}", q.len(), began.elapsed());
    }
    assert!(took[2].2 < Duration::from_secs(1) && joined[2].1 < Duration::from_secs(1), "nothing looks for KILL meanwhile: conditions {took:?}, tables {joined:?}");
}

/// Each view names the one before it twice, and is bound twice for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn n14_views_of_views() {
    let node = Node::start().await;
    let mut s = node.session(Some("test")).await;
    run(&mut s, "CREATE TABLE t (id INT PRIMARY KEY); CREATE VIEW v0 AS SELECT COUNT(*) AS n FROM t").await;
    let mut last = (0, 0, Duration::ZERO);
    for n in 1..=16 {
        run(&mut s, &format!("CREATE VIEW v{n} AS SELECT COUNT(*) AS n FROM v{} a JOIN v{} b", n - 1, n - 1)).await;
        if n % 2 == 0 {
            let began = Instant::now();
            let (most, counted, _) = peak(&node, &format!("EXPLAIN SELECT * FROM v{n}")).await;
            last = (most, counted, began.elapsed());
        }
    }
    assert!(last.0 < MOST && last.2 < Duration::from_secs(1), "a query of one view, 16 deep: {} MB, {} of them counted, in {:?}; each view more doubles it", last.0, last.1, last.2);
}

/// The same of views whose column is the sum of the one before with itself: each is bound when it is made.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn n16_columns_of_views_of_views() {
    let node = Node::start().await;
    let mut s = node.session(Some("test")).await;
    run(&mut s, "CREATE TABLE t (id INT PRIMARY KEY, n INT); CREATE VIEW v0 AS SELECT n AS a FROM t; SET max_execution_time = 10000").await;
    let mut wrong = Vec::new();
    for n in 1..=20 {
        for q in [format!("CREATE VIEW v{n} AS SELECT a + a AS a FROM v{}", n - 1), format!("SELECT * FROM v{n}")] {
            let began = Instant::now();
            let (most, counted, said) = peak(&node, &q).await;
            if most > MOST || began.elapsed() > Duration::from_secs(12) {
                wrong.push(format!("{q}: {most} MB, {counted} of them counted, in {:.1?}: {said}", began.elapsed()));
            }
        }
        if wrong.len() > 2 {
            break;
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Many short columns that name one large one: read, changed, and made into views in turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn n17_many_columns_of_one_large_one() {
    let node = Node::start().await;
    let mut s = node.session(Some("test")).await;
    let case = |n: usize| format!("CASE {} ELSE 0 END", (0..n).map(|i| format!("WHEN n = {i} THEN {i}")).collect::<Vec<_>>().join(" "));
    run(&mut s, "CREATE TABLE t (id INT PRIMARY KEY, n INT, k INT); INSERT INTO t VALUES (1, 1, 1), (2, 2, 2)").await;
    let mut wrong = Vec::new();
    for whens in [300, 1_300, 6_000] {
        let said = run(&mut s, &format!("DROP VIEW IF EXISTS b, m, o; CREATE VIEW b AS SELECT id, k, {} AS a FROM t", case(whens))).await;
        println!("{whens} WHENs: {said}");
        let of = |view: &str| format!("SELECT id, k, {} FROM {view}", (0..1_000).map(|i| format!("a AS a{i}")).collect::<Vec<_>>().join(", "));
        for q in [
            of("b"), format!("CREATE VIEW m AS {}", of("b")), "SELECT * FROM m".into(), "SELECT id FROM m WHERE k = 1".into(), "UPDATE m SET k = 5 WHERE id = 1".into(), "UPDATE m SET k = a7 WHERE a3 > 0".into(), "DELETE FROM m WHERE a1 + a2 + a3 < 0".into(),
            "SELECT * FROM m x JOIN m y USING (id)".into(), "SELECT * FROM m x NATURAL JOIN m y".into(), format!("SELECT {} FROM b", vec!["a"; 3_000].join(" + a * ")), format!("SELECT id FROM b WHERE {}", vec!["a <> 5"; 3_000].join(" AND ")), format!("CREATE VIEW o AS SELECT id, {} AS a FROM b", vec!["a"; 200].join(" + ")), "SELECT a FROM o".into(), format!("SELECT {} FROM (SELECT a, id FROM b) d", vec!["d.a"; 2_000].join(", ")),
            format!("SELECT a, COUNT(*) FROM b GROUP BY a HAVING {}", vec!["a >= 0"; 2_000].join(" AND ")), format!("UPDATE b SET {} WHERE id = 1", vec!["k = a"; 1].join(", ")), format!("SELECT (SELECT {}) FROM b", vec!["a"; 2_000].join(" + ")),
        ] {
            let began = Instant::now();
            let (most, counted, said) = peak(&node, &q).await;
            if most > MOST || began.elapsed() > Duration::from_secs(10) {
                wrong.push(format!("{whens} WHENs: {}: {most} MB, {counted} of them counted, in {:.1?}: {said}", q.chars().take(80).collect::<String>(), began.elapsed()));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn n11_query_expansion() {
    let node = Arc::new(Node::start().await);
    let mut s = node.session(Some("test")).await;
    let mut took = Vec::new();
    for words in [50, 100, 200] {
        run(&mut s, "DROP TABLE IF EXISTS d; CREATE TABLE d (id INT PRIMARY KEY, b TEXT, FULLTEXT KEY b (b)); SET cte_max_recursion_depth = 100000, group_concat_max_len = 1000000").await;
        // 200 articles, each with words of its own.
        let said = run(&mut s, &format!("INSERT INTO d {} SELECT n DIV {words}, CONCAT('database ', GROUP_CONCAT(CONCAT('w', n) SEPARATOR ' ')) FROM q GROUP BY n DIV {words}", numbers(words * 200 - 1))).await;
        let began = Instant::now();
        let found = run(&mut s, "SELECT COUNT(*) FROM d WHERE MATCH (b) AGAINST ('database' WITH QUERY EXPANSION)").await;
        took.push((words, began.elapsed()));
        println!("200 rows of {words} words: {:?} {said} {found}", began.elapsed());
    }
    assert!(took[2].1 < Duration::from_secs(2), "{took:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn n12_max_execution_time() {
    let node = Arc::new(Node::start().await);
    let mut s = node.session(Some("test")).await;
    run(&mut s, "SET max_execution_time = 200").await;
    let began = Instant::now();
    // Some seconds of work.
    let said = run(&mut s, "WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 900) SELECT COUNT(*) FROM q a, q b, q c WHERE a.n + b.n + c.n = 7 AND c.n < 40").await;
    println!("{:?}: {said}", began.elapsed());
    assert!(said.starts_with("3024"), "max_execution_time is 200 ms, and it ran for {:?}: {said}", began.elapsed());
}

/// Panics end the connection's task alone: nothing of these does more.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn n13_nothing_panics() {
    let node = Arc::new(Node::start().await);
    let mut setup = node.session(Some("test")).await;
    run(&mut setup, "CREATE TABLE t (id INT PRIMARY KEY, s VARCHAR(20), KEY s (s(10)), n BIGINT, d DATETIME, y YEAR, j JSON); INSERT INTO t VALUES (1, 'abcdefghijklmno', -9223372036854775808, '9999-12-31 23:59:59', 2155, '[1]'), (2, NULL, NULL, NULL, NULL, NULL)").await;
    let mut bad = Vec::new();
    for q in [
        "ALTER TABLE t MODIFY s VARCHAR(5)", "ALTER TABLE t MODIFY s INT", "ALTER TABLE t MODIFY s VARCHAR(12000)", "INSERT INTO t (id, s) VALUES (3, REPEAT('é', 11000))",
        "SELECT ABS(n), -n, n DIV -1, n % -1, n - 1 FROM t", "SELECT d + INTERVAL 1 SECOND, d + INTERVAL 9223372036854775807 DAY, DATE_ADD(d, INTERVAL -9223372036854775808 MICROSECOND) FROM t",
        "SELECT SUBSTRING(s, -9223372036854775808), SUBSTRING(s, 9223372036854775807, 9223372036854775807), LEFT(s, -1), INSERT(s, 2, 9223372036854775807, 'x') FROM t",
        "SELECT SUM(n) OVER (ORDER BY id ROWS BETWEEN 9223372036854775807 PRECEDING AND 9223372036854775807 FOLLOWING), NTH_VALUE(n, 18446744073709551615) OVER (ORDER BY id), NTILE(18446744073709551615) OVER (ORDER BY id), LAG(n, 9223372036854775807) OVER (ORDER BY id) FROM t",
        "SELECT * FROM t LIMIT 18446744073709551615 OFFSET 18446744073709551615", "SELECT * FROM t ORDER BY id LIMIT 18446744073709551615, 18446744073709551615",
        "SELECT n << 64, n >> -1, 1 << 9223372036854775807, ~n FROM t", "SELECT TRUNCATE(n, -9223372036854775808), ROUND(n, 9223372036854775807), ROUND(1.5, -40), FORMAT(n, 9223372036854775807) FROM t",
        "SELECT MAKETIME(838, 59, 59.999999), SEC_TO_TIME(9223372036854775807), FROM_UNIXTIME(9223372036854775807), FROM_DAYS(9223372036854775807), MAKEDATE(9999, 9223372036854775807), PERIOD_ADD(999912, 9223372036854775807)",
        "SELECT TIMESTAMPDIFF(MICROSECOND, '0001-01-01', '9999-12-31'), TIMESTAMPADD(YEAR, 9223372036854775807, d), STR_TO_DATE('99999', '%Y%j'), DATE_FORMAT(d, REPEAT('%M', 1000)) FROM t",
        "SELECT JSON_EXTRACT(j, '$[4294967295]'), JSON_EXTRACT(j, '$[last-4294967295]'), JSON_SET(j, '$[4294967295]', 1), JSON_EXTRACT(j, '$[4294967296]') FROM t", "SELECT CONV('zzzzzzzzzzzzzzzzzzzzz', 36, -36), CHAR(-1, 1e30), HEX(-1), BIN(-9223372036854775808)",
        "SELECT CAST(1e308 AS SIGNED), CAST(-1e308 AS UNSIGNED), CAST('1e400' AS DOUBLE), CAST(1e65 AS DECIMAL(65,30)), 99999999999999999999999999999999999999999999999999999999999999999 * 9999999999",
        "SELECT CONVERT_TZ(d, '+00:00', '+14:00'), CONVERT_TZ('0001-01-01', '+14:00', '-13:59'), UNIX_TIMESTAMP(d) FROM t", "INSERT INTO t (id, y) VALUES (4, 99999)", "SET auto_increment_increment = 65535, auto_increment_offset = 65535",
        "CREATE TABLE a1 (id TINYINT UNSIGNED AUTO_INCREMENT PRIMARY KEY); INSERT INTO a1 VALUES (), (), (), ()", "CREATE TABLE a2 (id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY) AUTO_INCREMENT = 18446744073709551615; INSERT INTO a2 VALUES (); INSERT INTO a2 VALUES (); INSERT INTO a2 VALUES ()",
        "SELECT GROUP_CONCAT(s ORDER BY n SEPARATOR '') FROM t GROUP BY j WITH ROLLUP", "SELECT RPAD('a', 9223372036854775807, 'b'), SPACE(9223372036854775807), REPEAT('ab', 9223372036854775807)",
        "SELECT ELT(9223372036854775807, 1), FIELD(NULL, NULL), MAKE_SET(-1, 'a'), EXPORT_SET(-1, 'a', 'b', ',', 9223372036854775807), SUBSTRING_INDEX('a.b', '.', -9223372036854775808), SUBSTRING_INDEX('a.b', '.', 9223372036854775807)",
        "SELECT REGEXP_INSTR('abc', 'b', 1, 9223372036854775807), REGEXP_SUBSTR('abc', 'b', 9223372036854775807), REGEXP_REPLACE('abc', '(b)', '$1$0', 1, 9223372036854775807)", "SELECT WEIGHT_STRING(s), SOUNDEX(s), QUOTE(s) FROM t",
        "KILL QUERY 18446744073709551615", "SELECT SLEEP(1e300 * 0), GET_LOCK('a', -9223372036854775808), RELEASE_ALL_LOCKS()", "SAVEPOINT a; ROLLBACK TO a; RELEASE SAVEPOINT a",
    ] {
        let (node, text) = (node.clone(), q.to_string());
        let done = tokio::spawn(async move {
            let mut s = node.session(Some("test")).await;
            let mut said = Vec::new();
            for one in text.split("; ") {
                said.push(run(&mut s, one).await);
            }
            said.join(" / ")
        });
        match tokio::time::timeout(Duration::from_secs(20), done).await {
            Ok(Ok(said)) => println!("{said}   {q}"),
            Ok(Err(e)) => bad.push(format!("{q}: {e}")),
            Err(_) => bad.push(format!("{q}: still runs after 20 s")),
        }
    }
    let mut s = node.session(Some("test")).await;
    let after = run(&mut s, "SELECT * FROM t").await;
    assert!(bad.is_empty(), "{}\nafterwards: {after}", bad.join("\n"));
}

// -- second look: a thread is everybody's

/// What each of these keeps its thread for without a pause. A tenth of a second is the aim.
async fn pauses(n: &Node, all: Vec<(&'static str, String)>) -> Vec<(String, Duration)> {
    let mut late = Vec::new();
    for (what, q) in all {
        let (took, longest, said) = silence(n, &q).await;
        println!("   ^ {what}");
        // (One that failed measured nothing.)
        let wrong = said.starts_with(|c: char| c.is_ascii_digit()) && !said.contains("rows");
        if wrong || longest > Duration::from_millis(100) {
            late.push((format!("{what} ({took:.1?} in all{})", if wrong { format!(": {said}") } else { String::new() }), longest));
        }
    }
    late
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn s1_operators() {
    let n = Node::start().await;
    let mut s = n.session(Some("test")).await;
    for q in [
        "SET cte_max_recursion_depth = 1000000".to_string(),
        "CREATE TABLE t (id INT PRIMARY KEY, k INT, g INT, s VARCHAR(100), KEY k (k))".into(),
        format!("INSERT INTO t {} SELECT n, n * 7919 % 200003, n % 10, CONCAT('Some text of row ', n * 7919 % 200003) FROM q", numbers(200_000)),
        "CREATE TABLE b (id INT PRIMARY KEY, b LONGTEXT)".into(),
        format!("INSERT INTO b {} SELECT n, REPEAT(CHAR(65 + n % 26), 200000) FROM q", numbers(256)),
        "CREATE TABLE p (id INT PRIMARY KEY)".into(), "CREATE TABLE c (id INT PRIMARY KEY, p INT, KEY p (p), FOREIGN KEY (p) REFERENCES p (id) ON DELETE CASCADE)".into(),
        "INSERT INTO p VALUES (1)".into(), "INSERT INTO c SELECT id, 1 FROM t WHERE id <= 50000".into(),
    ] {
        let said = run(&mut s, &q).await;
        assert!(said.ends_with("rows"), "{q}: {said}");
    }
    let rest = |q: &str| q.to_string();
    let late = pauses(&n, vec![
        ("sort", rest("SELECT s FROM t ORDER BY s")),
        ("sort of two keys, and few wanted", rest("SELECT s FROM t ORDER BY g, s DESC LIMIT 5")),
        ("groups", rest("SELECT s, COUNT(*) FROM t GROUP BY s")),
        ("groups and their sums", rest("SELECT g, s, COUNT(*) FROM t GROUP BY g, s WITH ROLLUP")),
        ("a list in order", rest("SET group_concat_max_len = 100000000; SELECT LENGTH(GROUP_CONCAT(s ORDER BY s)) FROM t")),
        ("an array", rest("SELECT JSON_LENGTH(JSON_ARRAYAGG(s)) FROM t")),
        ("an object", rest("SELECT JSON_LENGTH(JSON_OBJECTAGG(s, id)) FROM t")),
        ("distinct values", rest("SELECT COUNT(DISTINCT s), COUNT(DISTINCT k) FROM t")),
        ("distinct rows", rest("SELECT COUNT(*) FROM (SELECT DISTINCT s, k FROM t) x")),
        ("a window over all", rest("SELECT MAX(r) FROM (SELECT ROW_NUMBER() OVER (ORDER BY s) AS r FROM t) x")),
        ("a window that slides", rest("SELECT MAX(r) FROM (SELECT SUM(k) OVER (PARTITION BY g ORDER BY id ROWS BETWEEN 500 PRECEDING AND CURRENT ROW) AS r FROM t) x")),
        ("texts of a window", rest("SELECT MAX(LENGTH(r)) FROM (SELECT GROUP_CONCAT(id) OVER (ORDER BY id ROWS BETWEEN 5000 PRECEDING AND CURRENT ROW) AS r FROM t WHERE id < 5000) x")),
        ("a join by a hash", rest("SELECT COUNT(*) FROM t a JOIN t b ON a.s = b.s")),
        ("a join of one key", rest("SELECT COUNT(*) FROM t a JOIN t b ON a.g = b.g WHERE a.id < 200")),
        ("a join without a match", rest("SELECT COUNT(*) FROM t a JOIN t b ON a.g = b.g AND a.k + b.k = -1 WHERE a.id < 100")),
        ("rows that are looked up", rest("SELECT COUNT(*) FROM t a JOIN t b ON a.k = b.id WHERE a.s LIKE '%9%'")),
        ("a subquery for each row", rest("SELECT COUNT(*) FROM t a WHERE (SELECT COUNT(*) FROM t b WHERE b.k BETWEEN a.k AND a.k + 3) > 100 AND a.id < 20000")),
        ("a set of a subquery", rest("SELECT COUNT(*) FROM t WHERE s IN (SELECT s FROM t WHERE g = 3)")),
        ("EXCEPT and INTERSECT", rest("SELECT COUNT(*) FROM (SELECT s FROM t EXCEPT SELECT s FROM t WHERE g = 1 INTERSECT SELECT s FROM t WHERE k > 7) x")),
        ("recursion", format!("SET cte_max_recursion_depth = 1000000; {} SELECT MAX(n) FROM q", numbers(100_000))),
        ("recursion, all at once", rest("WITH RECURSIVE r AS (SELECT id AS n, 0 AS d FROM t UNION DISTINCT SELECT n + 1000000, d + 1 FROM r WHERE d < 2) SELECT COUNT(*) FROM r")),
        ("a hash of each long text", rest("SELECT SUM(LENGTH(SHA2(CONCAT(b, id), 256))) FROM b")),
        ("a search in each long text", rest("SELECT COUNT(*) FROM b WHERE LOWER(b) LIKE '%needle%'")),
        ("a pattern in each long text", rest("SELECT COUNT(*) FROM b WHERE b REGEXP 'x[yz]+w'")),
        ("each long text compressed", rest("SELECT SUM(LENGTH(COMPRESS(b))) FROM b")),
        ("a table of a document", format!("SELECT COUNT(*) FROM JSON_TABLE(CONCAT('[', REPEAT('{{\"a\":1,\"b\":\"x\"}},', 100000), '1]'), '$[*]' COLUMNS (a INT PATH '$.a', b VARCHAR(5) PATH '$.b')) j")),
        ("changes", rest("UPDATE t SET k = k + 1")),
        ("a cascade", rest("DELETE FROM p WHERE id = 1")),
        ("a copy", rest("CREATE TABLE t2 AS SELECT * FROM t")),
        ("a change of nothing", rest("UPDATE t SET k = k")),
        ("DELETE", rest("DELETE FROM t2")),
        ("ANALYZE", rest("ANALYZE TABLE t")),
        ("CHECK", rest("CHECK TABLE t")),
    ]).await;
    assert!(late.is_empty(), "{late:#?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn s2_alter() {
    let n = Node::start().await;
    let mut s = n.session(Some("test")).await;
    for q in [
        "SET cte_max_recursion_depth = 1000000".to_string(),
        "CREATE TABLE t (id INT PRIMARY KEY, k INT, s TEXT, j JSON)".into(),
        format!("INSERT INTO t {} SELECT n, n * 7919 % 100003, REPEAT(CONCAT('Some text of row ', n), 30), JSON_OBJECT('a', n, 'b', REPEAT('x', 100)) FROM q", numbers(60_000)),
        "CREATE TABLE par (id BIGINT PRIMARY KEY)".into(), format!("INSERT INTO par {} SELECT n - 1 FROM q", numbers(100_010)), "CREATE TABLE u (id INT PRIMARY KEY, k BIGINT, KEY k (k))".into(), "INSERT INTO u SELECT id, id FROM par WHERE id < 100000".into(),
    ] {
        let said = run(&mut s, &q).await;
        assert!(said.ends_with("rows"), "{q}: {said}");
    }
    let rest = |q: &str| q.to_string();
    let late = pauses(&n, vec![
        ("an index", rest("ALTER TABLE t ADD KEY k (k)")),
        ("a unique one", rest("ALTER TABLE t ADD UNIQUE KEY u (k)")),
        ("an index of an expression", rest("ALTER TABLE t ADD KEY e ((MD5(LOWER(s))))")),
        ("an index of a pattern", rest("ALTER TABLE t ADD KEY r ((s REGEXP 'z(x|y)+[a-c]{2,}w'))")),
        ("a copy", rest("ALTER TABLE t MODIFY k BIGINT")),
        ("a copy with a CHECK", rest("ALTER TABLE t ADD CHECK (s NOT REGEXP 'z(x|y)+[a-c]{2,}w')")),
        ("a copy with a computed column", rest("ALTER TABLE t ADD g CHAR(64) AS (SHA2(UPPER(s), 256)) STORED")),
        ("words", rest("ALTER TABLE t ADD FULLTEXT KEY f (s)")),
        ("a unique one that fails", rest("ALTER TABLE t ADD v INT AS (IF(id < 59000, id, 59000)) STORED, ADD UNIQUE KEY v (v)")),
        ("a foreign key", rest("ALTER TABLE t ADD FOREIGN KEY (k) REFERENCES par (id)")),
        ("partitions", rest("ALTER TABLE u PARTITION BY HASH (id) PARTITIONS 16")),
        ("fewer partitions", rest("ALTER TABLE u COALESCE PARTITION 4")),
        ("a partition rebuilt", rest("ALTER TABLE u REBUILD PARTITION ALL")),
        ("a small table beside others", rest("ALTER TABLE u REMOVE PARTITIONING")),
    ]).await;
    // (1062 is the answer that is wanted.)
    let late: Vec<_> = late.into_iter().filter(|(w, l)| !w.contains(": 1062 ") || *l > Duration::from_millis(100)).collect();
    assert!(late.is_empty(), "{late:#?}");
}

/// One call may take minutes, and asks now and then whether it was killed: does its thread serve anybody else?
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn s3_one_call() {
    let n = Node::start().await;
    let list = |k: &str, n: usize| format!("CONCAT('[', REPEAT('{{\"{k}\":1}},', {n}), '1]')");
    let mut late = pauses(&n, vec![
        ("LIKE with _", "SELECT REPEAT('a', 1000000) LIKE CONCAT('%', REPEAT('a', 3000), '_b%')".to_string()),
        ("JSON_OVERLAPS", format!("SELECT JSON_OVERLAPS({}, {})", list("a", 12_000), list("b", 12_000).replace(",'1]'", ",'2]'"))),
        ("a search that finds nothing", "SELECT LOCATE('needle', REPEAT('some text ', 6000000))".into()),
        ("REPLACE", "SELECT LENGTH(REPLACE(REPEAT('some text ', 1000000), 'e', 'E'))".into()),
        ("SHA2", "SELECT SHA2(REPEAT('some text ', 6000000), 512)".into()),
        ("COMPRESS", "SELECT LENGTH(COMPRESS(REPEAT('some text ', 6000000)))".into()),
        ("a key of many rounds", "SELECT HEX(AES_ENCRYPT('a', 'b', NULL, 'pbkdf2_hmac', 'salt', '65535'))".into()),
        ("REGEXP", "SELECT REPEAT('ab', 1000000) REGEXP '(a|b)*c(a|b){50}d'".into()),
        ("a document that is read", format!("SELECT JSON_LENGTH({})", list("a", 300_000))),
        ("a long constant in the planner", format!("EXPLAIN SELECT 1 FROM DUAL WHERE JSON_LENGTH({}) = 3", list("a", 300_000))),
    ]).await;
    late.sort_by_key(|l| std::cmp::Reverse(l.1));
    assert!(late.is_empty(), "{late:#?}");
}

/// One tenant's calls on each of the node's threads: another connection, a time limit and KILL.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s4_calls_on_every_thread() {
    let n = Arc::new(Node::start().await);
    // About ten seconds each, were nothing to end them.
    let q = "SELECT REPEAT('a', 1000000) LIKE CONCAT('%', REPEAT('a', 10000), '_b%')";
    let mut busy = Vec::new();
    for _ in 0..2 {
        let n = n.clone();
        busy.push(tokio::spawn(async move {
            let mut s = n.session(Some("test")).await;
            let began = Instant::now();
            let said = run(&mut s, &format!("SET max_execution_time = 300; {q}")).await;
            (began.elapsed(), said)
        }));
    }
    std::thread::sleep(Duration::from_millis(100));
    let asked = Instant::now();
    let other = tokio::spawn(async move { asked.elapsed() });
    let waited = other.await.unwrap();
    let mut took = Vec::new();
    for b in busy {
        took.push(b.await.unwrap());
    }
    println!("another connection gets a thread after {waited:?}; the statements, which may take 300 ms: {took:?}");
    assert!(waited < Duration::from_millis(500), "nobody is served for {waited:?}");
    assert!(took.iter().all(|(t, said)| *t < Duration::from_secs(1) && said.starts_with("3024")), "a time limit of 300 ms: {took:?}");
}

/// Statements that take long to plan: how long without a pause, and whether KILL ends them.
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn s5_planning() {
    let n = Node::start().await;
    let mut s = n.session(Some("test")).await;
    let columns: Vec<String> = (0..60).map(|c| format!("c{c} INT, KEY (c{c})")).collect();
    run(&mut s, &format!("CREATE TABLE a (id INT PRIMARY KEY, {})", columns.join(", "))).await;
    run(&mut s, "CREATE TABLE e (id INT PRIMARY KEY, s VARCHAR(50), i INT, KEY f1 ((LOWER(s))), KEY f2 ((i + 1)), KEY f3 ((UPPER(s))), KEY f4 ((i * 2)), KEY f5 ((i % 7)))").await;
    let list = |n: usize, f: &dyn Fn(usize) -> String, by: &str| (0..n).map(f).collect::<Vec<_>>().join(by);
    let mut late = pauses(&n, vec![
        ("a long IN", format!("EXPLAIN SELECT 1 FROM a WHERE c1 IN ({})", list(100_000, &|n| n.to_string(), ","))),
        ("a long IN of an expression", format!("EXPLAIN SELECT 1 FROM e WHERE LOWER(s) IN ({})", list(50_000, &|n| format!("'v{n}'"), ","))),
        ("a long IN beside another", format!("EXPLAIN SELECT 1 FROM a WHERE c1 IN ({0}) AND c2 IN ({0}) AND c3 IN ({0})", list(999, &|n| n.to_string(), ","))),
        ("rows in a list", format!("EXPLAIN SELECT 1 FROM a WHERE (c1, c2) IN ({})", list(20_000, &|n| format!("({n}, {n})"), ","))),
        ("many ORs", format!("EXPLAIN SELECT 1 FROM a WHERE {}", list(20_000, &|n| format!("c{} = {n}", n % 60), " OR "))),
        ("many ORs of expressions", format!("EXPLAIN SELECT 1 FROM e WHERE {}", list(10_000, &|n| format!("i % 7 = {n}"), " OR "))),
        ("many ANDs", format!("EXPLAIN SELECT 1 FROM a WHERE {}", list(5_000, &|n| format!("c{} <> {n}", n % 60), " AND "))),
        ("many equal columns", format!("EXPLAIN SELECT 1 FROM a x JOIN a y ON {}", list(1_700, &|n| format!("x.c{} = y.c{}", n % 60, n / 60), " AND "))),
        ("a join of 61", format!("EXPLAIN SELECT 1 FROM a t0 {}", list(60, &|n| format!("JOIN a t{} ON t{}.c{} = t{}.c{} AND t{}.c3 = t0.c4", n + 1, n + 1, n % 60, n, (n + 7) % 60, n + 1), " "))),
        ("a join of 61 without conditions", format!("EXPLAIN SELECT 1 FROM {}", list(61, &|n| format!("a t{n}"), ", "))),
        ("a join of 61 stars", format!("EXPLAIN SELECT 1 FROM a t0 {}", list(60, &|n| format!("JOIN a t{} ON t{}.id = t0.c{n}", n + 1, n + 1), " "))),
        ("outer joins", format!("EXPLAIN SELECT 1 FROM a t0 {}", list(60, &|n| format!("LEFT JOIN a t{} ON t{}.id = t{}.c{n}", n + 1, n + 1, n), " "))),
        ("subqueries", format!("EXPLAIN SELECT {} FROM a", list(2_000, &|n| format!("(SELECT MAX(c1) FROM a b WHERE b.c{} = a.c2)", n % 60), ", "))),
        ("unions", format!("EXPLAIN {}", list(1_000, &|n| format!("SELECT c{} FROM a WHERE c1 = {n}", n % 60), " UNION ALL "))),
        ("many columns", format!("EXPLAIN SELECT {} FROM a", list(4_000, &|n| format!("c{} + {n} AS x{n}", n % 60), ", "))),
        ("groups of many keys", format!("EXPLAIN SELECT COUNT(*) FROM a GROUP BY {}", list(3_000, &|n| format!("c{} + {n}", n % 60), ", "))),
        ("many rows", format!("INSERT INTO e (id, s, i) VALUES {}", list(60_000, &|n| format!("({n}, 'V{n}', {n})"), ", "))),
        ("a deep expression", format!("SELECT {}1{}", "(".repeat(900), " + 1)".repeat(900))),
        ("CASE of many", format!("SELECT CASE id {} END FROM a", list(20_000, &|n| format!("WHEN {n} THEN 'x{n}'"), " "))),
    ]).await;
    late.sort_by_key(|l| std::cmp::Reverse(l.1));
    assert!(late.is_empty(), "{late:#?}");
}

/// Ordinary statements over long texts and documents, one row of which fits many times: none needs more
/// memory than some rows take.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s6_long_rows() {
    let n = Node::start().await;
    let mut s = n.session(Some("test")).await;
    for q in [
        "SET cte_max_recursion_depth = 100000", "CREATE TABLE t (id INT PRIMARY KEY, b LONGTEXT)", "CREATE TABLE j (id INT PRIMARY KEY, j JSON)", "CREATE TABLE t2 (id INT PRIMARY KEY, b LONGTEXT)", "CREATE TABLE one (n INT)",
    ] {
        assert_eq!(run(&mut s, q).await, "0 rows", "{q}");
    }
    for from in 0..15 {
        let some = |last: usize| format!("WITH RECURSIVE q AS (SELECT {} AS n UNION ALL SELECT n + 1 FROM q WHERE n < {})", from * last + 1, (from + 1) * last);
        let said = run(&mut s, &format!("INSERT INTO t {} SELECT n, REPEAT(CHAR(97 + n % 26), 500000) FROM q", some(20))).await;
        assert_eq!(said, "0 rows");
        // 100 kB of text each, of numbers, as measurements are.
        let said = run(&mut s, &format!("INSERT INTO j {} SELECT n, CONCAT('[', REPEAT('1,', 50000), n, ']') FROM q", some(20))).await;
        assert_eq!(said, "0 rows");
    }
    let mut wrong = Vec::new();
    for q in [
        "SELECT id, b FROM t", "SELECT id, UPPER(b) FROM t", "SELECT id, CONCAT(b, '.') FROM t", "SELECT SUM(LENGTH(REPLACE(b, 'a', 'bc'))) FROM t", "INSERT INTO t2 SELECT id, CONCAT(b, 'x') FROM t",
        "UPDATE t SET b = CONCAT(b, 'y')", "SELECT id, UPPER(b) FROM t ORDER BY b DESC", "SELECT MAX(LENGTH(LOWER(b))) FROM t GROUP BY id % 7", "ALTER TABLE t2 ADD KEY m ((MD5(UPPER(b))))",
        "SELECT id, j FROM j", "SELECT id, JSON_LENGTH(j) FROM j", "SELECT id, j->'$[5]' FROM j", "SELECT id, JSON_SET(j, '$[1]', 'x') FROM j", "UPDATE j SET j = JSON_ARRAY_APPEND(j, '$', id)", "SELECT id, j FROM j ORDER BY id DESC", "SELECT COUNT(DISTINCT j) FROM j",
        "SELECT id, CAST(j AS CHAR) FROM j", "ALTER TABLE j ADD l INT AS (JSON_LENGTH(j)) STORED",
    ] {
        let (most, counted, said) = peak(&n, q).await;
        if !said.ends_with("rows") || most > MOST {
            wrong.push(format!("{q}: {said} ({most} MB allocated, {counted} MB counted)"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Values under 1 kB aren't counted by the functions that make them: 4,000 of them in a row, and 256 rows
/// at once, are a gigabyte.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s7_many_short_values() {
    let n = Node::start().await;
    let short: Vec<String> = (0..4000).map(|i| format!("REPEAT(n + {i}, 200)")).collect();
    let (list, _, a) = peak(&n, &format!("{} SELECT {} FROM q", numbers(256), short.join(", "))).await;
    let (sorted, _, b) = peak(&n, &format!("{} SELECT {} FROM q ORDER BY n DESC", numbers(256), short.join(", "))).await;
    assert!(list < MOST && sorted < MOST, "{list} MB for the list ({a}), {sorted} MB for the sorted one ({b})");
}

// -- third look

/// How long another connection waits for a thread while this runs, and how long the machine itself stood still
/// meanwhile (a thread of the system's that only sleeps): the longest of each.
async fn others_wait(jobs: Vec<tokio::task::JoinHandle<String>>, most: Duration) -> (Duration, Duration, std::collections::BTreeMap<String, u32>) {
    let rt = tokio::runtime::Handle::current();
    let over = Arc::new(AtomicBool::new(false));
    let o = over.clone();
    let machine = std::thread::spawn(move || {
        let mut longest = Duration::ZERO;
        while !o.load(Relaxed) {
            let at = Instant::now();
            std::thread::sleep(Duration::from_millis(1));
            longest = longest.max(at.elapsed());
        }
        longest
    });
    let o = over.clone();
    let asks = std::thread::spawn(move || {
        let mut longest = Duration::ZERO;
        while !o.load(Relaxed) {
            let asked = Instant::now();
            let (said, hears) = std::sync::mpsc::channel();
            rt.spawn(async move { drop(said.send(asked.elapsed())) });
            longest = longest.max(hears.recv_timeout(Duration::from_secs(30)).unwrap_or(Duration::from_secs(30)));
            std::thread::sleep(Duration::from_millis(2));
        }
        longest
    });
    let mut said = std::collections::BTreeMap::new();
    let began = Instant::now();
    for j in jobs {
        let left = most.saturating_sub(began.elapsed());
        let mut j = j;
        let one = match tokio::time::timeout(left, &mut j).await {
            Ok(one) => one.unwrap(),
            Err(_) => { j.abort(); "still at work".into() }
        };
        *said.entry(one).or_insert(0) += 1;
    }
    over.store(true, Relaxed);
    (asks.join().unwrap(), machine.join().unwrap(), said)
}

/// Many connections, as a pool of an application has them, each with a query that is some hundred milliseconds of
/// functions: none of them is refused, and somebody else is served meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s8_many_at_once() {
    let n = Arc::new(Node::start().await);
    let mut s = n.session(Some("test")).await;
    for q in ["SET cte_max_recursion_depth = 10000", "CREATE TABLE j (id INT PRIMARY KEY, j JSON)", "INSERT INTO j WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 200) SELECT n, CONCAT('[', REPEAT('{\"a\": 1, \"b\": \"text\"},', 300), n, ']') FROM q"] {
        let said = run(&mut s, q).await;
        assert_eq!(said, "0 rows");
    }
    let mut wrong = Vec::new();
    for q in ["SELECT SUM(JSON_LENGTH(JSON_EXTRACT(j, '$[*].a'))), SUM(LENGTH(JSON_PRETTY(j))) FROM j", "SELECT SUM(LENGTH(JSON_PRETTY(j))) FROM j WHERE id < 40"] {
        let began = Instant::now();
        println!("alone: {} in {:?}: {q}", run(&mut s, q).await, began.elapsed());
        for connections in [20, 60, 150] {
            let began = Instant::now();
            let jobs = (0..connections).map(|_| {
                let n = n.clone();
                tokio::spawn(async move { let mut s = n.session(Some("test")).await; run(&mut s, q).await })
            }).collect();
            let (longest, machine, said) = others_wait(jobs, Duration::from_secs(60)).await;
            println!("{connections} at once: {:?}, another waits up to {longest:?} (the machine: {machine:?}): {said:?}", began.elapsed());
            if said.len() != 1 || !said.contains_key("1 rows") {
                wrong.push(format!("{connections} connections with {q}: {said:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Two of the same statement on a node's two threads: how long is nobody else served? Three times each, of which
/// the least counts: what the machine does isn't the statement's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s9_two_of_each() {
    let n = Arc::new(Node::start().await);
    let mut s = n.session(Some("test")).await;
    let columns: Vec<String> = (0..60).map(|c| format!("c{c} INT, KEY (c{c})")).collect();
    for q in ["SET cte_max_recursion_depth = 1000000".to_string(), format!("CREATE TABLE a (id INT PRIMARY KEY, {})", columns.join(", ")), "CREATE TABLE t (id INT PRIMARY KEY, k INT, g INT, s VARCHAR(100), KEY k (k))".into(),
        format!("INSERT INTO t {} SELECT n, n * 7919 % 100003, n % 10, CONCAT('Some text of row ', n * 7919 % 100003) FROM q", numbers(100_000)), "CREATE TABLE e (id INT PRIMARY KEY, s VARCHAR(50), i INT, KEY f1 ((LOWER(s))))".into()] {
        let said = run(&mut s, &q).await;
        assert!(said.ends_with("rows"), "{said}");
    }
    let list = |n: usize, f: &dyn Fn(usize) -> String, by: &str| (0..n).map(f).collect::<Vec<_>>().join(by);
    let objects = |k: &str, n: usize| format!("CONCAT('[', REPEAT('{{\"{k}\":1}},', {n}), '1]')");
    let r = |q: &str| q.to_string();
    let mut late = Vec::new();
    for (what, q) in [
        ("LIKE with _", r("SET max_execution_time = 3000; SELECT REPEAT('a', 1000000) LIKE CONCAT('%', REPEAT('a', 3000), '_b%')")),
        ("a document that is read", format!("SELECT JSON_LENGTH({})", objects("a", 100_000))),
        ("JSON_OVERLAPS", format!("SELECT JSON_OVERLAPS({}, {})", objects("a", 12_000), objects("b", 12_000).replace(",'1]'", ",'2]'"))),
        ("a search that finds nothing", r("SELECT LOCATE('needle', REPEAT('some text ', 3000000))")),
        ("SHA2", r("SELECT SHA2(REPEAT('some text ', 3000000), 512)")),
        ("REGEXP", r("SELECT REPEAT('ab', 1000000) REGEXP '(a|b)*c(a|b){50}d'")),
        ("sort", r("SELECT s FROM t ORDER BY s")),
        ("groups and their sums", r("SELECT g, s, COUNT(*) FROM t GROUP BY g, s WITH ROLLUP")),
        ("a list in order", r("SET group_concat_max_len = 100000000; SELECT LENGTH(GROUP_CONCAT(s ORDER BY s)) FROM t")),
        ("distinct values", r("SELECT COUNT(DISTINCT s), COUNT(DISTINCT k) FROM t")),
        ("a window that slides", r("SELECT MAX(r) FROM (SELECT SUM(k) OVER (PARTITION BY g ORDER BY id ROWS BETWEEN 100 PRECEDING AND CURRENT ROW) AS r FROM t) x")),
        ("a join of one key", r("SELECT COUNT(*) FROM t a JOIN t b ON a.g = b.g WHERE a.id < 60")),
        ("rows that are looked up", r("SELECT COUNT(*) FROM t a JOIN t b ON a.k = b.id WHERE a.s LIKE '%9%'")),
        ("rows in a list", format!("EXPLAIN SELECT 1 FROM a WHERE (c1, c2) IN ({})", list(20_000, &|n| format!("({n}, {n})"), ","))),
        ("a long IN", format!("EXPLAIN SELECT 1 FROM a WHERE c1 IN ({})", list(100_000, &|n| n.to_string(), ","))),
        ("a long IN of an expression", format!("EXPLAIN SELECT 1 FROM e WHERE LOWER(s) IN ({})", list(50_000, &|n| format!("'v{n}'"), ","))),
        ("subqueries", format!("EXPLAIN SELECT {} FROM a", list(2_000, &|n| format!("(SELECT MAX(c1) FROM a b WHERE b.c{} = a.c2)", n % 60), ", "))),
        ("many rows", format!("INSERT IGNORE INTO e (id, s, i) VALUES {}", list(30_000, &|n| format!("({n}, 'V{n}', {n})"), ", "))),
    ] {
        let mut waits = Vec::new();
        let mut shown = String::new();
        for _ in 0..3 {
            let jobs = (0..2).map(|_| {
                let (n, q) = (n.clone(), q.clone());
                tokio::spawn(async move { let mut s = n.session(Some("test")).await; run(&mut s, &q).await })
            }).collect();
            let began = Instant::now();
            let (longest, machine, said) = others_wait(jobs, Duration::from_secs(40)).await;
            shown = format!("{:.1?}, {said:?}", began.elapsed());
            waits.push((longest, machine));
        }
        let least = waits.iter().map(|w| w.0).min().unwrap();
        println!("{what}: another waits {:?} (the machine {:?}); {}", waits.iter().map(|w| w.0).collect::<Vec<_>>(), waits.iter().map(|w| w.1).collect::<Vec<_>>(), shown.chars().take(200).collect::<String>());
        if least > Duration::from_millis(100) {
            late.push((what, least));
        }
    }
    assert!(late.is_empty(), "{late:#?}");
}

/// What one ordinary statement holds of its database's memory, and how many of them there may be at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn s10_ordinary_ones_together() {
    let n = Arc::new(Node::start().await);
    let mut s = n.session(Some("test")).await;
    for q in ["SET cte_max_recursion_depth = 10000", "CREATE TABLE j (id INT PRIMARY KEY, j JSON)", "INSERT INTO j WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 300) SELECT n, CONCAT('[', REPEAT('{\"a\": 1, \"b\": \"text\"},', 300), n, ']') FROM q",
        "CREATE TABLE b (id INT PRIMARY KEY, b TEXT, n INT)", "INSERT INTO b WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 3000) SELECT n, REPEAT(CHAR(97 + n % 26), 8000), n FROM q"] {
        assert_eq!(run(&mut s, q).await, "0 rows");
    }
    let mut wrong = Vec::new();
    for q in ["SELECT SUM(n) FROM b", "SELECT id, b FROM b WHERE id < 200", "SELECT SUM(LENGTH(b)) FROM b", "SELECT SUM(LENGTH(UPPER(b))) FROM b WHERE id < 1000", "SELECT id, b FROM b ORDER BY n DESC LIMIT 20", "SELECT id, j FROM j WHERE id < 100", "SELECT id, j->>'$[1].b' FROM j WHERE id < 100", "SELECT SUM(JSON_LENGTH(j)) FROM j"] {
        let (allocated, counted, _) = peak(&n, q).await;
        for connections in [40, 150] {
            let jobs = (0..connections).map(|_| {
                let n = n.clone();
                tokio::spawn(async move { let mut s = n.session(Some("test")).await; run(&mut s, q).await.replace(char::is_numeric, "") })
            }).collect();
            let (_, _, said) = others_wait(jobs, Duration::from_secs(50)).await;
            println!("   {connections} at once: {said:?}");
            if said.len() > 1 || said.keys().any(|k| k != " rows") {
                wrong.push(format!("{q} holds {counted} MB counted, {allocated} allocated; {connections} at once: {said:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
