//! Review rv-engine: can one tenant's statement take the node down, or stall it for the others? Each test that fails
//! is a finding. Sizes are small on purpose: a client writes a larger number.
//!
//! Run in release, one at a time: `cargo test --release -p mysql-engine --test rv_node -- --test-threads=1 --nocapture`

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
static COUNTING: Counting = Counting;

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
    let said = run(&mut s, sql).await;
    let took = began.elapsed();
    tokio::time::sleep(Duration::from_millis(5)).await;
    beat.abort();
    let longest = Duration::from_micros(longest.load(Relaxed));
    println!("{:.2} s, of which {:.2} s without a pause: {}\n        {said}", took.as_secs_f64(), longest.as_secs_f64(), sql.chars().take(170).collect::<String>());
    (took, longest, said)
}

/// On one thread, as each statement has one of the node's two.
#[tokio::test]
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
