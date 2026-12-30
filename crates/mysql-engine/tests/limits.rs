//! What a short statement may cost its node: memory that is counted and bounded, and an end when it is
//! killed. Each of these once took a gigabyte, or a minute.

use async_trait::async_trait;
use budget::{Budget, Hold, Share, Who};
use kv_store::{Store, StoreOptions};
use mysql_engine::{Access, ClientOptions, Column, Done, Engine, Login, Options, Room, Session, Sink, Work, WorkOptions};
use mysql_types::{Result, Value};
use pg_storage::{Objects, StorageConfig};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};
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

/// After KILL: a second, in a release build.
const SOON: Duration = Duration::from_secs(5);

/// What a database may have on a node of 4 GB.
const SHARE: usize = 96 << 20;

struct Of(Arc<Budget>);

impl Room for Of {
    fn hold(&self) -> Hold {
        self.0.nothing(&self.who())
    }
    fn who(&self) -> Who {
        Who::new("a", "a")
    }
}

/// The text of every value, a tab between two and a line for a row.
#[derive(Default)]
struct Text(String);

#[async_trait]
impl Sink for Text {
    async fn columns(&mut self, _: &[Column]) -> Result<()> {
        Ok(())
    }
    async fn rows(&mut self, rows: &[Vec<Value>]) -> Result<()> {
        for r in rows {
            self.0 += &r.iter().map(|v| match v {
                Value::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
                Value::Int(n) => n.to_string(),
                Value::UInt(n) => n.to_string(),
                v => format!("{v:?}"),
            }).collect::<Vec<_>>().join("\t");
            self.0.push('\n');
        }
        Ok(())
    }
    async fn done(&mut self, _: &Done) -> Result<()> {
        Ok(())
    }
}

struct Node {
    engine: Arc<Engine>,
    room: Arc<Of>,
    _dir: tempfile::TempDir,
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
        let room = Arc::new(Of(Budget::new(Share { node: 237 << 20, owner: SHARE, database: SHARE })));
        let engine = Engine::open(Options { store, tenant: "mysql/a".into(), work, directory: None, sleepers: None, room: Some(room.clone()) }).await.unwrap();
        let n = Node { engine, room, _dir: dir };
        run(&mut n.session(None).await, "CREATE DATABASE test").await;
        n
    }

    async fn session(&self, database: Option<&str>) -> Session {
        self.engine.connect(login(database)).await.unwrap()
    }
}

fn login(database: Option<&str>) -> Login {
    let options = ClientOptions { multi_statements: true, ..ClientOptions::default() };
    Login { user: "app".into(), host: "localhost".into(), access: Access::Full, database: database.map(Into::into), collation: 255, options, ..Login::default() }
}

async fn run(s: &mut Session, sql: &str) -> String {
    let mut sink = Text::default();
    match s.execute(sql.as_bytes(), &mut sink).await {
        Ok(()) => sink.0,
        Err(e) => format!("{} {}", e.code, e.message),
    }
}

/// What the store does beside the statements is counted for whoever is measured meanwhile. It writes out what is in its memory
/// now, and its merges are over when the memory stands still.
async fn settled(n: &Node) {
    n.engine.stored().flush().await.unwrap();
    let (mut last, mut still) = (LIVE.load(Relaxed), 0);
    for _ in 0..400 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let now = LIVE.load(Relaxed);
        still = if (now - last).abs() < 256 << 10 { still + 1 } else { 0 };
        if still == 8 {
            return;
        }
        last = now;
    }
}

/// Its answer, how many MB more there were at a time, and how long it took.
async fn cost(s: &mut Session, sql: &str) -> (String, isize, Duration) {
    let (before, began) = (LIVE.load(Relaxed), Instant::now());
    PEAK.store(before, Relaxed);
    let said = run(s, sql).await;
    let (mb, took) = ((PEAK.load(Relaxed) - before) >> 20, began.elapsed());
    println!("{mb:>5} MB {took:>10.2?}  {}  =>  {}", sql.chars().take(90).collect::<String>(), said.chars().take(90).collect::<String>().trim());
    (said, mb, took)
}

/// How long it goes on once it is killed.
async fn killed(n: &Node, sql: &str) -> Duration {
    let mut s = n.session(Some("test")).await;
    let (killer, text) = (s.killer(), sql.to_string());
    let running = tokio::spawn(async move { run(&mut s, &text).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let began = Instant::now();
    killer.kill_query();
    let said = running.await.unwrap();
    println!("{:.2?} after KILL: {}  =>  {}", began.elapsed(), sql.chars().take(90).collect::<String>(), said.chars().take(60).collect::<String>().trim());
    assert!(said.starts_with("1317"), "it was over before: {}", said.chars().take(100).collect::<String>());
    began.elapsed()
}

/// One after the other: they measure the same memory.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_short_statement_costs_no_more_than_its_database_has() {
    let n = Node::start().await;
    views_of_views(&n).await;
    columns_of_many_tables(&n).await;
    words(&n).await;
    a_dump_of_flags(&n).await;
    a_file_in_a_row(&n).await;
    many_at_once(&n).await;
    large_rows_at_once(&n).await;
    short_of_long(&n).await;
    many_texts_of_a_row(&n).await;
    what_is_bound_for_each_row(&n).await;
    many_plans(&n).await;
    // Nothing of it is still counted.
    let held = n.room.0.held();
    assert!(held < 4 << 20, "{held}");
}

/// A program's steps are bound each time they run, and a long INSERT piece by piece: each lets go of what it was.
async fn what_is_bound_for_each_row(n: &Node) {
    let mut s = n.session(Some("test")).await;
    let list = (0..2000).map(|i| i.to_string()).collect::<Vec<_>>().join(", ");
    // (400 KB each time, so that 300 times are more than there is.)
    for sql in [
        "CREATE TABLE each_row (id INT PRIMARY KEY, n INT, s INT)".to_string(),
        format!("INSERT INTO each_row VALUES {}", (0..300).map(|i| format!("({i}, {i}, 0)")).collect::<Vec<_>>().join(", ")),
        format!("CREATE FUNCTION returns_it(x INT) RETURNS INT DETERMINISTIC RETURN x IN ({list})"),
        format!("CREATE FUNCTION asks_it(x INT) RETURNS INT DETERMINISTIC BEGIN IF x IN ({list}) THEN RETURN 1; END IF; RETURN 0; END"),
        format!("CREATE FUNCTION reads_it(x INT) RETURNS INT DETERMINISTIC RETURN (SELECT COUNT(*) FROM each_row WHERE id = x AND n IN ({list}))"),
        format!("CREATE TRIGGER each_row_u BEFORE UPDATE ON each_row FOR EACH ROW SET NEW.s = NEW.n IN ({list})"),
        format!("CREATE PROCEDURE cursors() BEGIN DECLARE i, a INT DEFAULT 0; WHILE i < 300 DO BEGIN DECLARE c CURSOR FOR SELECT i IN ({list}); OPEN c; FETCH c INTO a; CLOSE c; END; SET i = i + a; END WHILE; SELECT i; END"),
        format!("CREATE PROCEDURE conditions() BEGIN DECLARE i INT DEFAULT 3000; WHILE i NOT IN ({list}) AND i < 3300 DO SET i = i + 1; END WHILE; SELECT i - 3000; END"),
        format!("CREATE PROCEDURE fails() BEGIN DECLARE i INT DEFAULT 0; DECLARE CONTINUE HANDLER FOR 1690 SET i = i + 1; WHILE i < 300 DO SET @x = (i IN ({list})) + 9223372036854775807; END WHILE; SELECT i; END"),
    ] {
        assert_eq!(run(&mut s, &sql).await, "", "{}", &sql[..60]);
    }
    for (sql, answer) in [
        ("SELECT SUM(returns_it(n)) FROM each_row", "300\n"), ("SELECT SUM(asks_it(n)) FROM each_row", "300\n"), ("SELECT SUM(reads_it(n)) FROM each_row", "300\n"),
        ("UPDATE each_row SET n = n + 1; SELECT SUM(s) FROM each_row", "300\n"), ("CALL cursors()", "300\n"), ("CALL conditions()", "300\n"), ("CALL fails()", "300\n"),
    ] {
        let (said, mb, _) = cost(&mut s, sql).await;
        assert!(said.replace("Decimal(", "").replace(")", "") == answer && mb < 32, "{sql}: {mb} MB, {said}");
    }
    // What a step computes is bound where it stands in the program: no copy of it is made. (The plan is counted, and is most.)
    let own = (0..100_000).map(|i| i.to_string()).collect::<Vec<_>>().join(", ");
    assert_eq!(run(&mut s, &format!("CREATE FUNCTION computes(x INT) RETURNS INT NO SQL RETURN (x IN ({own})) + SLEEP(0)")).await, "");
    run(&mut s, "SELECT computes(1)").await;
    let (said, mb, _) = cost(&mut s, "SELECT computes(1)").await;
    assert!(said == "1\n" && mb < 56, "{mb} MB, {said}");
    // Each holds a constant of 20 MB for the one that it calls.
    run(&mut s, "CREATE FUNCTION holds0(x INT) RETURNS INT DETERMINISTIC RETURN x").await;
    for i in 1..=12 {
        assert_eq!(run(&mut s, &format!("CREATE FUNCTION holds{i}(x INT) RETURNS INT DETERMINISTIC RETURN LOCATE(holds{}(x), REPEAT('1', 20000000))", i - 1)).await, "");
    }
    assert_eq!(cost(&mut s, "SELECT holds2(n) FROM each_row WHERE id = 0").await.0, "1\n");
    let (said, mb, _) = cost(&mut s, "SELECT holds12(n) FROM each_row WHERE id = 0").await;
    assert!(said.starts_with("1041") && mb < (SHARE as isize >> 20) + 64, "{mb} MB, {said}");
    // As long as a list may be here: parsing counts 475 bytes for each number, of which 315 are for the plan. That takes
    // 338, and while it is made more: the list as it was bound is there beside the one that knows how it compares.
    let long = (0..200_000).map(|i| i.to_string()).collect::<Vec<_>>().join(",");
    let (said, mb, _) = cost(&mut s, &format!("SELECT COUNT(*) FROM each_row WHERE n IN ({long})")).await;
    assert!(said == "300\n" && mb < (SHARE as isize >> 20) + 64, "{mb} MB, {said}");
    assert!(run(&mut s, &format!("SELECT COUNT(*) FROM each_row WHERE n IN ({long}, {long})")).await.starts_with("1041"));
    // Ten megabytes of short rows, and what is bound of them is many times that.
    let rows: String = (0..600_000).map(|i| format!("{}({i},{i},0)", if i > 0 { "," } else { "" })).collect();
    run(&mut s, "CREATE TABLE in_pieces (id INT PRIMARY KEY, n INT, s INT)").await;
    assert_eq!(run(&mut s, &format!("INSERT INTO in_pieces VALUES {rows}; SELECT COUNT(*) FROM in_pieces; DROP TABLE in_pieces")).await, "600000\n");
}

/// What a plan holds is counted for as long as the statement runs, a constant that was computed too: many at once don't add
/// up to more than there is.
async fn many_plans(n: &Node) {
    let list = (0..20_000).map(|i| i.to_string()).collect::<Vec<_>>().join(",");
    for (what, condition) in [("a constant of 29 MB", "CONCAT(n, 'y') <> REPEAT('x', 30000000)".to_string()), ("a list of 20,000 numbers", format!("n IN ({list})"))] {
        let before = LIVE.load(Relaxed);
        PEAK.store(before, Relaxed);
        let all = (0..8).map(|i| {
            let (engine, sql) = (n.engine.clone(), format!("SELECT COUNT(*) FROM each_row WHERE id = {i} AND SLEEP(0.3) = 0 AND {condition}"));
            tokio::spawn(async move {
                let mut s = engine.connect(login(Some("test"))).await.unwrap();
                run(&mut s, &sql).await
            })
        });
        for said in futures::future::join_all(all).await {
            assert_eq!(said.unwrap(), "1\n");
        }
        let mb = (PEAK.load(Relaxed) - before) >> 20;
        println!("{mb:>5} MB for eight at once that hold {what} each");
        assert!(mb < (SHARE as isize >> 20) + 64, "{mb} MB");
    }
}

/// Each names the one before it twice, and is bound twice for it.
async fn views_of_views(n: &Node) {
    let mut s = n.session(Some("test")).await;
    run(&mut s, "CREATE TABLE t (id INT PRIMARY KEY); INSERT INTO t VALUES (1), (2); CREATE VIEW v0 AS SELECT COUNT(*) AS n FROM t").await;
    for n in 1..=9 {
        assert_eq!(run(&mut s, &format!("CREATE VIEW v{n} AS SELECT COUNT(*) AS n FROM v{} a JOIN v{} b", n - 1, n - 1)).await, if n < 9 { "" } else { TOO_MANY });
    }
    assert_eq!(run(&mut s, "SELECT * FROM v8").await, "1\n");
    let (said, mb, took) = cost(&mut s, "EXPLAIN SELECT * FROM v8 a JOIN v8 b").await;
    assert_eq!(said, TOO_MANY);
    assert!(mb < 64 && took < Duration::from_secs(5), "{mb} MB in {took:?}");
    // It is a statement's, not a program's or a connection's.
    run(&mut s, "CREATE PROCEDURE p() BEGIN DECLARE i INT DEFAULT 0; WHILE i < 40 DO SELECT n + i INTO @n FROM v5; SET i = i + 1; END WHILE; END").await;
    assert_eq!(run(&mut s, "CALL p(); SELECT @n").await, "40\n");
    // Columns are counted too, however the tables are named.
    let columns: Vec<String> = (0..1000).map(|i| format!("a_column_{i} INT")).collect();
    run(&mut s, &format!("CREATE TABLE wide ({})", columns.join(", "))).await;
    let many = vec!["(SELECT 1 FROM wide)"; 1000].join(", ");
    assert_eq!(cost(&mut s, &format!("SELECT {many}")).await.0, format!("{}\n", ["Null"; 1000].join("\t")));
    // (Views as wide, side by side: all of a block's tables are there together.)
    run(&mut s, "CREATE VIEW w AS SELECT * FROM wide; CREATE VIEW w10 AS SELECT a.* FROM w a, w b, w c, w d, w e, w f, w g, w h, w i, w j").await;
    let (said, mb, _) = cost(&mut s, "SELECT 1 FROM w10 a, w10 b, w10 c, w10 d, w10 e, w10 f, w10 g, w10 h, w10 i, w10 j, w10 k, w10 l, w10 m, w10 n, w10 o, w10 p, w10 q, w10 r").await;
    assert!(said.starts_with("1041"), "{said}");
    assert!(mb < 200, "{mb} MB");
    let late = killed(n, &format!("SELECT COALESCE({})", vec!["(SELECT 1 FROM wide)"; 10_000].join(", "))).await;
    assert!(late < SOON, "{late:?}");
}

const TOO_MANY: &str = "1116 Too many tables; the views a statement names may expand to 1000 views, those inside of them counted each time";

async fn columns_of_many_tables(n: &Node) {
    let mut s = n.session(Some("test")).await;
    let columns: Vec<String> = (0..1000).map(|i| format!("a_column_with_a_name_{i} INT COMMENT 'something is said of it'")).collect();
    for t in 0..40 {
        assert_eq!(run(&mut s, &format!("CREATE TABLE c{t} ({})", columns.join(", "))).await, "");
    }
    let (said, mb, _) = cost(&mut s, "SELECT COUNT(*) FROM information_schema.columns WHERE table_schema = 'test' AND table_name LIKE 'c%'").await;
    assert_eq!(said, "40000\n");
    assert!(mb < 64, "{mb} MB");
    // One that is named is all that is made.
    let (said, _, took) = cost(&mut s, "SELECT COUNT(*), MAX(column_name) FROM information_schema.columns WHERE table_schema = 'test' AND table_name = 'c27'").await;
    assert_eq!(said, "1000\ta_column_with_a_name_999\n");
    assert!(took < Duration::from_secs(5), "{took:?}");
    let late = killed(n, "SELECT COUNT(*) FROM information_schema.columns a JOIN information_schema.statistics b").await;
    assert!(late < SOON, "{late:?}");
}

/// What `mysqldump` makes of a table with small numbers: megabytes in one statement, two bytes a value.
async fn a_dump_of_flags(n: &Node) {
    let mut s = n.session(Some("test")).await;
    let columns: Vec<String> = (0..40).map(|i| format!("f{i} TINYINT NOT NULL")).collect();
    run(&mut s, &format!("CREATE TABLE flags ({}); LOCK TABLES flags WRITE", columns.join(", "))).await;
    let row = format!("({})", vec!["1"; 40].join(","));
    let rows = (4 << 20) / (row.len() + 1);
    let sql = format!("INSERT INTO `flags` VALUES {}", vec![row; rows].join(","));
    let (said, mb, _) = cost(&mut s, &sql).await;
    assert_eq!(said, "");
    assert!(mb < 48, "{mb} MB");
    assert_eq!(run(&mut s, "SELECT COUNT(*), CAST(SUM(f39) AS SIGNED) FROM flags; UNLOCK TABLES").await, format!("{rows}\t{rows}\n"));
}

/// A file of 16 MB, the most a MEDIUMBLOB takes, as clients write it and as `mysqldump --hex-blob` does.
async fn a_file_in_a_row(n: &Node) {
    let mut s = n.session(Some("test")).await;
    run(&mut s, "CREATE TABLE files (id INT PRIMARY KEY, b LONGBLOB)").await;
    let size = (16 << 20) - 1;
    for (id, value) in [(1, format!("'{}'", "x".repeat(size))), (2, format!("'\\0{}'", "x".repeat(size - 1))), (3, format!("0x{}", "78".repeat(size)))] {
        let (said, mb, _) = cost(&mut s, &format!("INSERT INTO files VALUES ({id},{value})")).await;
        println!("        {mb} MB for one of 16 MB");
        assert_eq!(said, "", "{id}");
        assert_eq!(run(&mut s, &format!("SELECT LENGTH(b), SUBSTR(b, 2, 3) FROM files WHERE id = {id}")).await, format!("{size}\txxx\n"));
    }
}

async fn words(n: &Node) {
    let mut s = n.session(Some("test")).await;
    run(&mut s, "CREATE TABLE long_one (id INT PRIMARY KEY, b LONGTEXT, FULLTEXT KEY b (b)); CREATE TABLE pairs (id INT PRIMARY KEY, b LONGTEXT, FULLTEXT KEY b (b) WITH PARSER ngram)").await;
    // The value is there several times: as the function's answer, the row's, and what is written.
    let (said, mb, _) = cost(&mut s, "INSERT INTO long_one VALUES (1, REPEAT('a ', 6000000))").await;
    assert_eq!(said, "");
    assert!(mb < 80, "{mb} MB");
    // Every word another one: the rounds find all of them.
    let words: Vec<String> = (0..200_000).map(|i| format!("w{i:07}")).collect();
    let (said, mb, _) = cost(&mut s, &format!("INSERT INTO long_one VALUES (2, '{}')", words.join(" "))).await;
    assert_eq!(said, "");
    assert!(mb < 80, "{mb} MB");
    for w in ["w0000000", "w0123456", "w0199999", "\"w0100000 w0100001\"", "+w0000001 +w0199998"] {
        assert_eq!(run(&mut s, &format!("SELECT id FROM long_one WHERE MATCH (b) AGAINST ('{w}' IN BOOLEAN MODE)")).await, "2\n", "{w}");
    }
    assert_eq!(run(&mut s, "UPDATE long_one SET b = 'w0000007 only' WHERE id = 2; SELECT COUNT(*) FROM long_one WHERE MATCH (b) AGAINST ('w0000008 w0199999'); SELECT id FROM long_one WHERE MATCH (b) AGAINST ('w0000007')").await, "0\n2\n");
    let late = killed(n, "INSERT INTO pairs VALUES (1, REPEAT('xy zz', 12000000))").await;
    assert!(late < SOON, "{late:?}");

    // 200 articles, each with 200 words of its own.
    run(&mut s, "CREATE TABLE d (id INT PRIMARY KEY, b TEXT, FULLTEXT KEY b (b))").await;
    let articles: Vec<String> = (0..200).map(|d| format!("({d}, 'database {}')", (0..200).map(|w| format!("w{}", d * 200 + w)).collect::<Vec<_>>().join(" "))).collect();
    run(&mut s, &format!("INSERT INTO d VALUES {}", articles.join(", "))).await;
    let (said, mb, took) = cost(&mut s, "SELECT COUNT(*) FROM d WHERE MATCH (b) AGAINST ('database' WITH QUERY EXPANSION)").await;
    assert_eq!(said, "200\n");
    assert!(mb < 64 && took < Duration::from_secs(20), "{mb} MB in {took:?}");
    // A long query is counted as well.
    let (said, mb, _) = cost(&mut s, &format!("SELECT COUNT(*) FROM d WHERE MATCH (b) AGAINST ('{}' IN BOOLEAN MODE)", (0..500_000).map(|i| format!("w{i:07}")).collect::<Vec<_>>().join(" "))).await;
    assert!(said.starts_with("1041"), "{said}");
    assert!(mb < 200, "{mb} MB");
}

/// Each reads its large row, changes it and stores it. What doesn't fit beside the others waits before it is read.
async fn large_rows_at_once(n: &Node) {
    const N: usize = 10;
    let mut s = n.session(Some("test")).await;
    run(&mut s, "CREATE TABLE docs (id INT PRIMARY KEY, n INT, b LONGTEXT)").await;
    let mut x = 88172645463325252u64;
    let some: String = (0..1 << 20).map(|_| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        char::from(b'0' + (x >> 40) as u8 % 64)
    }).collect();
    let some = some.replace('\\', "z");
    for id in 0..N {
        assert_eq!(run(&mut s, &format!("INSERT INTO docs VALUES ({id}, 0, REPEAT('{some}', 20))")).await, "");
    }
    for (what, want) in [("UPDATE docs SET n = n + 1 WHERE id = ", ""), ("UPDATE docs SET b = CONCAT(b, 'x') WHERE id = ", ""), ("SELECT LENGTH(b) FROM docs WHERE id = ", "20971521\n")] {
        // (No more at once: the last waits for all others, on a busy machine nearly the half minute that it may.)
        for ids in [0..N / 2, N / 2..N] {
            let mut all = Vec::new();
            for id in ids {
                all.push((n.session(Some("test")).await, format!("{what}{id}")));
            }
            settled(n).await;
            let before = LIVE.load(Relaxed);
            PEAK.store(before, Relaxed);
            let asked: Vec<_> = all.into_iter().map(|(mut s, sql)| tokio::spawn(async move { run(&mut s, &sql).await })).collect();
            for a in asked {
                assert_eq!(a.await.unwrap(), want, "{what}");
            }
            let mb = (PEAK.load(Relaxed) - before) >> 20;
            println!("{mb:>5} MB for {} at once  {what}", N / 2);
            // Beside what the database may have: what the store packs for a commit.
            assert!(mb < (SHARE as isize >> 20) + 45, "{mb} MB: {what}");
        }
    }
    // Sorted they are a run each on disk, and together twice what the database may have: a merge has the keys of all
    // and one row.
    let (said, mb, _) = cost(&mut s, "SELECT CAST(SUM(LENGTH(b)) AS UNSIGNED) FROM (SELECT b FROM docs ORDER BY LEFT(b, 4) DESC, id LIMIT 9) x").await;
    assert_eq!(said, "188743689\n");
    assert!(mb < SHARE as isize >> 20, "{mb} MB");
    // In a transaction an UPDATE compares the row with its snapshot's: that is once more, and no more than that.
    assert_eq!(run(&mut s, &format!("CREATE TABLE seen (id INT PRIMARY KEY, n INT, b LONGTEXT, KEY n (n)); INSERT INTO seen VALUES (0, 0, REPEAT('{some}', 30))")).await, "");
    settled(n).await;
    let (said, mb, _) = cost(&mut s, "START TRANSACTION; SELECT n FROM seen; UPDATE seen SET n = n + 1 WHERE id = 0; COMMIT; SELECT n, LENGTH(b) FROM seen").await;
    assert_eq!(said, "0\n1\t31457280\n");
    assert!(mb < SHARE as isize >> 20, "{mb} MB");
    // Whoever keeps a short text of each has the text, and not all of its row.
    run(&mut s, "CREATE TABLE named (id INT PRIMARY KEY, name VARCHAR(50), KEY name (name), b LONGTEXT)").await;
    for id in 0..40 {
        assert_eq!(run(&mut s, &format!("INSERT INTO named VALUES ({id}, CONCAT('n', {id}), REPEAT('{some}', 5))")).await, "");
    }
    settled(n).await;
    for sql in ["SELECT name FROM named IGNORE INDEX (name) ORDER BY RIGHT(name, 1), id", "SELECT name, COUNT(*) FROM named IGNORE INDEX (name) GROUP BY name ORDER BY name", "SELECT a.name FROM named a IGNORE INDEX (name) JOIN named b IGNORE INDEX (name) ON a.name = b.name"] {
        let (said, mb, _) = cost(&mut s, sql).await;
        assert_eq!(said.lines().count(), 40, "{said}");
        assert!(mb < 40, "{mb} MB: {sql}");
    }
}

/// Rows that are kept count what they are parts of once, and not for each of their texts.
async fn many_texts_of_a_row(n: &Node) {
    let mut s = n.session(Some("test")).await;
    let short: Vec<String> = (0..20).map(|i| format!("c{i} VARCHAR(20)")).collect();
    run(&mut s, &format!("CREATE TABLE wide_rows (id INT PRIMARY KEY, {}, b LONGTEXT); CREATE TABLE medium (id INT PRIMARY KEY, b TEXT)", short.join(", "))).await;
    let numbers = |n: usize| format!("WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < {n})");
    let values = vec!["CONCAT('c', n)"; 20].join(", ");
    assert_eq!(run(&mut s, &format!("SET cte_max_recursion_depth = 5000; INSERT INTO wide_rows {} SELECT n, {values}, REPEAT(CHAR(65 + n % 26), 1000000) FROM q", numbers(40))).await, "");
    // 40 MB, in one partition. With each text for all of its row it would be 840.
    let columns: Vec<String> = (0..20).map(|i| format!("c{i}")).collect();
    let (said, ..) = cost(&mut s, &format!("SELECT SUM(LENGTH(b)), SUM(r) FROM (SELECT b, {}, ROW_NUMBER() OVER (ORDER BY id DESC) AS r FROM wide_rows) x", columns.join(", "))).await;
    assert_eq!(said, "Decimal(40000000)\tDecimal(820)\n");
    // 1,500 texts of 10 KB: a call may keep 16 MB, and a block of 32 KB for each would be 48.
    assert_eq!(run(&mut s, &format!("INSERT INTO medium {} SELECT n, REPEAT(CHAR(65 + n % 26), 10000) FROM q", numbers(1500))).await, "");
    run(&mut s, "CREATE PROCEDURE holds_texts() BEGIN DECLARE c CURSOR FOR SELECT b FROM medium; OPEN c; CLOSE c; SELECT 'held'; END").await;
    assert_eq!(run(&mut s, "CALL holds_texts()").await, "held\n");
}

/// A few characters are left of each large text. A batch has those, and one large text at a time.
async fn short_of_long(n: &Node) {
    let mut s = n.session(Some("test")).await;
    let rows = "WITH RECURSIVE q AS (SELECT 100 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 399)";
    for short in ["CAST(REPEAT(n, 1000000) AS CHAR(3))", "CAST(REPEAT(n, 1000000) AS BINARY(3))", "LEFT(REPEAT(n, 1000000), 3)", "CONVERT(CONCAT(n, 0xFF, REPEAT(n, 1000000)) USING utf8mb4)"] {
        let (said, mb, _) = cost(&mut s, &format!("{rows} SELECT {short} FROM q")).await;
        assert_eq!(said.lines().count(), 300, "{short}: {}", said.chars().take(200).collect::<String>());
        assert!(mb < 40, "{mb} MB: {short}");
    }
}

/// Each fits by itself and all of them together don't: every one is answered, and a change is made once. What
/// doesn't fit alone is refused however long it waits, and so at once.
async fn many_at_once(n: &Node) {
    let mut s = n.session(Some("test")).await;
    run(&mut s, "CREATE TABLE text_of (id INT PRIMARY KEY, b LONGTEXT); CREATE TABLE copies (id INT PRIMARY KEY AUTO_INCREMENT, n INT, b LONGTEXT)").await;
    for id in 0..40 {
        assert_eq!(run(&mut s, &format!("INSERT INTO text_of VALUES ({id}, REPEAT('{}', 500000))", id % 10)).await, "");
    }
    let read = "SET group_concat_max_len = 100000000; SELECT LENGTH(GROUP_CONCAT(b ORDER BY b, id)) FROM text_of";
    let write = "SET group_concat_max_len = 100000000; INSERT INTO copies (n, b) SELECT COUNT(*), GROUP_CONCAT(b ORDER BY b, id) FROM text_of WHERE id < 12";
    settled(n).await;
    let (alone, mb, _) = cost(&mut s, read).await;
    assert_eq!(alone, "20000039\n");
    assert!(mb * 12 > (SHARE >> 20) as isize, "{mb} MB: all of them fit");
    let began = Instant::now();
    let running: Vec<_> = (0..16).map(|i| {
        let q = if i % 4 == 0 { write } else { read };
        let (engine, login) = (n.engine.clone(), login(Some("test")));
        tokio::spawn(async move { run(&mut engine.connect(login).await.unwrap(), q).await })
    }).collect();
    for (i, r) in running.into_iter().enumerate() {
        assert_eq!(r.await.unwrap(), if i % 4 == 0 { "" } else { alone.as_str() }, "{i}");
    }
    println!("16 at once: {:.2?}", began.elapsed());
    assert_eq!(run(&mut s, "SELECT COUNT(*), COUNT(DISTINCT id), MIN(n), MAX(n), MAX(LENGTH(b)) FROM copies").await, "4\t4\t12\t12\t6000011\n");
    let (said, _, took) = cost(&mut s, "SELECT LENGTH(a), LENGTH(b) FROM (SELECT REPEAT('a', 60000000) AS a, REPEAT('b', 60000000) AS b UNION ALL SELECT 1, 2) x").await;
    assert!(said.starts_with("1041") && took < Duration::from_secs(25), "{} after {took:?}", said.chars().take(80).collect::<String>());
}
