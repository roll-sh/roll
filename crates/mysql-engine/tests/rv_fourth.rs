//! Review rv-engine, fourth look: statements that begin again when there is no memory for them, `LIKE 'abc%'` by an
//! index, LIMIT, and CHECK TABLE. Each test that fails is a finding.
//!
//! `cargo test --profile fleet -p mysql-engine --test rv_fourth -- --test-threads=1 --nocapture`
//!
//! It takes over twenty minutes in debug, so not there.
#![cfg(not(debug_assertions))]

mod support;

use async_trait::async_trait;
use bytes::Bytes;
use budget::{Budget, Hold, Share, Who};
use kv_store::{KeyRange, ScanOptions, Store, StoreOptions, TxOptions};
use mysql_engine::{Access, ClientOptions, Column, Done, Engine, Login, Options, Room, Sink, Work, WorkOptions};
use mysql_types::{Result, Value};
use pg_storage::{Objects, StorageConfig};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};
use support::{Client, Server};
use tenant_log::{Log, LogConfig};
use tokio::sync::Notify;

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

struct Of(Arc<Budget>);

impl Room for Of {
    fn hold(&self) -> Hold {
        self.0.nothing(&self.who())
    }
    fn who(&self) -> Who {
        Who::new("a", "a")
    }
}

/// A database with 96 MB, as the fleet's nodes of 4 GB give one.
struct Node {
    engine: Arc<Engine>,
    room: Arc<Of>,
    _dir: tempfile::TempDir,
}

/// A client that takes its rows only when it's told to.
struct Slow {
    has: Arc<Notify>,
    go: Arc<Notify>,
    waited: bool,
}

#[async_trait]
impl Sink for Slow {
    async fn columns(&mut self, _: &[Column]) -> Result<()> {
        Ok(())
    }
    async fn rows(&mut self, _: &[Vec<Value>]) -> Result<()> {
        if !std::mem::replace(&mut self.waited, true) {
            self.has.notify_one();
            self.go.notified().await;
        }
        Ok(())
    }
    async fn done(&mut self, _: &Done) -> Result<()> {
        Ok(())
    }
}

fn failed(said: &str) -> bool {
    said.lines().any(|l| l.split_once(' ').is_some_and(|(w, _)| w.len() == 4 && w.parse::<u32>().is_ok()))
}

async fn all(c: &mut Client, sql: &str) {
    for s in sql.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        let said = c.run(s).await;
        assert!(!failed(&said), "{}: {said}", s.chars().take(300).collect::<String>());
    }
}

struct Holders(Vec<(Arc<Notify>, tokio::task::JoinHandle<()>)>);

impl Holders {
    async fn go(self) {
        for (go, j) in self.0 {
            go.notify_one();
            j.await.unwrap();
        }
    }
}

impl Node {
    async fn start() -> Arc<Node> {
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
        let n = Arc::new(Node { engine, room, _dir: dir });
        let mut c = n.connect(None).await.0;
        all(&mut c, "CREATE DATABASE test; USE test; SET cte_max_recursion_depth = 100000;
            CREATE TABLE b (id INT PRIMARY KEY, b TEXT, n INT); INSERT INTO b WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 3000) SELECT n, REPEAT(CHAR(97 + n % 26), 8000), n FROM q;
            CREATE TABLE s (n INT PRIMARY KEY); INSERT INTO s WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 3000) SELECT n FROM q").await;
        n
    }

    /// And its number.
    async fn connect(&self, database: Option<&str>) -> (Client, u32) {
        static NEXT: AtomicU32 = AtomicU32::new(1);
        let id = NEXT.fetch_add(1, Relaxed);
        let login = Login {
            connection_id: id, user: "app".into(), host: "localhost".into(), access: Access::Full, database: database.map(Into::into), collation: 255,
            options: ClientOptions { multi_statements: true, ..ClientOptions::default() }, ..Login::default()
        };
        (Client(self.engine.connect(login).await.unwrap()), id)
    }

    /// Others have most of the memory until they're told: queries whose clients don't read, each of some 24 MB.
    async fn held(self: &Arc<Self>) -> Holders {
        let mut all_of_them = Holders(Vec::new());
        while self.room.0.held() < 58 << 20 {
            assert!(all_of_them.0.len() < 8, "{} MB held by {}", self.room.0.held() >> 20, all_of_them.0.len());
            let (has, go) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
            let mut c = self.connect(Some("test")).await.0;
            all(&mut c, "SET group_concat_max_len = 100000000").await;
            let mut sink = Slow { has: has.clone(), go: go.clone(), waited: false };
            let j = tokio::spawn(async move { c.0.execute(b"SELECT GROUP_CONCAT(b) FROM b WHERE n <= 2000", &mut sink).await.unwrap() });
            tokio::time::timeout(Duration::from_secs(20), has.notified()).await.expect("one that holds it");
            all_of_them.0.push((go, j));
        }
        println!("    (held: {} MB by {})", self.room.0.held() >> 20, all_of_them.0.len());
        all_of_them
    }

    /// Until it is in the queue.
    async fn waits(&self, id: u32) -> bool {
        let mut c = self.connect(None).await.0;
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until {
            let said = c.run(&format!("SELECT STATE FROM information_schema.PROCESSLIST WHERE ID = {id}")).await;
            if said.contains("memory") {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        false
    }
}

/// So many bytes that an expression makes and forgets, where `if`.
fn large(at: &str) -> String {
    format!("LENGTH(REPEAT('x', IF({at}, 40000000, 1)))")
}

// -- who is refused

/// Many at once, each of which fits by itself many times over. None has done anything that shows before it is through.
/// `RV_ONLY=RAND()` asks one of them, `RV_MANY=150` with so many connections.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a1_nobody_is_refused_for_the_others() {
    let n = Node::start().await;
    let mut c = n.connect(Some("test")).await.0;
    all(&mut c, "CREATE TABLE own (id INT PRIMARY KEY, v INT); INSERT INTO own SELECT n, 0 FROM s; CREATE TABLE made (u CHAR(36), w INT, l INT)").await;
    c.run("CREATE PROCEDURE p() SELECT id, b FROM b ORDER BY n DESC LIMIT 200").await;
    c.run("CREATE FUNCTION f(x INT) RETURNS INT DETERMINISTIC NO SQL RETURN x + 1").await;
    let mut wrong = Vec::new();
    for (what, q) in [
        ("as in s10", "SELECT id, b FROM b ORDER BY n DESC LIMIT 200"),
        ("RAND()", "SELECT id, b FROM b ORDER BY RAND() LIMIT 200"),
        ("UUID()", "SELECT id, b, UUID() AS u FROM b ORDER BY n DESC LIMIT 200"),
        ("a variable that is read", "SELECT id, b FROM b WHERE n > @a OR @a IS NULL ORDER BY n DESC LIMIT 200"),
        ("a stored function", "SELECT id, b, f(n) FROM b ORDER BY n DESC LIMIT 200"),
        ("a procedure", "CALL p()"),
        ("SELECT INTO", "SELECT COUNT(*) INTO @n FROM (SELECT id, b FROM b ORDER BY n DESC LIMIT 200) x"),
        ("SET", "SET @n = (SELECT COUNT(*) FROM (SELECT id, b FROM b ORDER BY n DESC LIMIT 200) x)"),
        ("INSERT with UUID()", "INSERT INTO made SELECT UUID(), CONNECTION_ID(), LENGTH(b) FROM (SELECT id, b FROM b ORDER BY n DESC LIMIT 200) x"),
        ("INSERT", "INSERT INTO made SELECT 'x', CONNECTION_ID(), LENGTH(b) FROM (SELECT id, b FROM b ORDER BY n DESC LIMIT 200) x"),
        ("in a transaction that has written", "BEGIN; UPDATE own SET v = v + 1 WHERE id = CONNECTION_ID(); SELECT id, b FROM b ORDER BY n DESC LIMIT 200; COMMIT"),
        ("the same without autocommit", "SET autocommit = 0; UPDATE own SET v = v + 1 WHERE id = CONNECTION_ID(); SELECT id, b FROM b ORDER BY n DESC LIMIT 200; COMMIT"),
    ] {
        if std::env::var("RV_ONLY").is_ok_and(|o| o != what) {
            continue;
        }
        let began = Instant::now();
        let mut c = n.connect(Some("test")).await.0;
        let over = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (room, o) = (n.room.clone(), over.clone());
        let watch = std::thread::spawn(move || { let mut most = 0; while !o.load(Relaxed) { most = most.max(room.0.held()); std::thread::sleep(Duration::from_micros(300)); } most });
        assert!(!failed(&c.run(q).await), "{q}");
        drop(c);
        over.store(true, Relaxed);
        println!("{what}, alone: {:.1?}, {} KB at most", began.elapsed(), watch.join().unwrap() >> 10);
        let connections = std::env::var("RV_MANY").ok().and_then(|n| n.parse().ok()).unwrap_or(60);
        let began = Instant::now();
        let mut jobs = tokio::task::JoinSet::new();
        for _ in 0..connections {
            let n = n.clone();
            jobs.spawn(async move {
                let mut c = n.connect(Some("test")).await.0;
                let said = c.run(q).await;
                match said.lines().find(|l| failed(l)) {
                    Some(l) => l.chars().take(80).collect::<String>(),
                    None => "served".to_string(),
                }
            });
        }
        let mut said = BTreeMap::new();
        while let Some(one) = jobs.join_next().await {
            *said.entry(one.unwrap()).or_insert(0) += 1;
        }
        println!("{what}: {said:?} in {:.1?}; held now {}", began.elapsed(), n.room.0.held());
        if said.len() != 1 || !said.contains_key("served") {
            wrong.push(format!("{what}: {said:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A sort leaves a table's texts in the blocks they were read from: it takes a little longer than reading them does. (It copied each
/// one once, and took half as long again; under many connections twice as long.) By how much is asked of the same machine, a moment
/// before and after; the best of a few rounds counts, as others are at work beside it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a2_a_sort_copies_no_table() {
    let n = Node::start().await;
    let mut c = n.connect(Some("test")).await.0;
    all(&mut c, "SET cte_max_recursion_depth = 100000; CREATE TABLE short (id INT PRIMARY KEY, b TEXT, n INT);
        INSERT INTO short WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 12000) SELECT n, REPEAT(CHAR(97 + n % 26), 2000), n FROM q").await;
    // (Each row is before all that came, so none is dropped before it is taken in.)
    // (With the copy it was 1.5 to 2.1 times for the short ones, without it 0.9 to 1.2, and 1.7 to 2.0 for the long.)
    for (table, most) in [("short", 1.35), ("b", 2.2)] {
        let (sort, reads) = (format!("SELECT id, b FROM {table} ORDER BY n DESC LIMIT 200"), format!("SELECT MAX(LENGTH(b)), COUNT(*) FROM {table}"));
        let mut seen = Vec::new();
        for _ in 0..5 {
            let mut took = [Vec::new(), Vec::new()];
            for _ in 0..30 {
                for (q, took) in [&sort, &reads].into_iter().zip(&mut took) {
                    let began = Instant::now();
                    assert!(!failed(&c.run(q).await), "{q}");
                    took.push(began.elapsed());
                }
            }
            // A quarter of them were faster than this.
            let [sorts, reads] = took.map(|mut t| { t.sort_unstable(); t[t.len() / 4].as_secs_f64() });
            seen.push(sorts / reads);
            if sorts / reads < most {
                break;
            }
        }
        println!("a sort of {table} takes {seen:.2?} times what reading it does");
        assert!(seen.last().is_some_and(|s| *s < most), "a sort of {table} takes {seen:.2?} times what reading it does, and {most} at most");
    }
}

/// Thirty at once take about as long as one after the other, also when the memory is full: a sort that wants 200 rows
/// writes no more to disk than it reads.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a9_no_slower_together() {
    let n = Node::start().await;
    let q = "SELECT id, b FROM b ORDER BY n DESC LIMIT 200";
    let mut c = n.connect(Some("test")).await.0;
    let began = Instant::now();
    for _ in 0..30 {
        assert!(!failed(&c.run(q).await));
    }
    let one_by_one = began.elapsed();
    let began = Instant::now();
    let mut jobs = tokio::task::JoinSet::new();
    for _ in 0..30 {
        let n = n.clone();
        jobs.spawn(async move { failed(&n.connect(Some("test")).await.0.run(q).await) });
    }
    while let Some(failed) = jobs.join_next().await {
        assert!(!failed.unwrap());
    }
    let together = began.elapsed();
    println!("one after the other {one_by_one:.1?}, together {together:.1?}");
    assert!(together < one_by_one * 2 + Duration::from_secs(1), "one after the other {one_by_one:.1?}, together {together:.1?}");
}

// -- beginning again

/// What a statement leaves when it had to begin again is what it leaves when it hadn't: its rows, what it says of
/// them, its warnings, and what the functions say afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a2_beginning_again_shows_nowhere() {
    let n = Node::start().await;
    let last = large("n = 2900");
    let rows: Vec<String> = (1..=20_000).map(|k| format!("(NULL, {}, {})", k % 19_000, if k == 19_990 { "LENGTH(REPEAT('x', 40000000))" } else { "1" })).collect();
    let mut wrong = Vec::new();
    for (what, before, q, after) in [
        ("INSERT IGNORE", "", format!("INSERT IGNORE INTO t (k, v) SELECT n % 2500, {last} FROM s ORDER BY n"), ""),
        ("INSERT with a conversion", "SET sql_mode = ''", format!("INSERT IGNORE INTO t (k, v) SELECT CONCAT(n, 'x'), {last} FROM s ORDER BY n"), ""),
        ("ON DUPLICATE KEY UPDATE", "", format!("INSERT INTO t (k, v) SELECT n % 2500, {last} FROM s ORDER BY n ON DUPLICATE KEY UPDATE v = t.v + 1"), ""),
        ("REPLACE", "", format!("REPLACE INTO t (k, v) SELECT n % 2500, {last} FROM s ORDER BY n"), ""),
        ("UPDATE", "INSERT INTO t (k, v) SELECT n, n FROM s", "UPDATE t SET v = v + LENGTH(REPEAT('x', IF(k = 2900, 40000000, 1))) ORDER BY k".into(), ""),
        ("DELETE", "INSERT INTO t (k, v) SELECT n, n FROM s", "DELETE FROM t WHERE LENGTH(REPEAT('x', IF(k = 2900, 40000000, 1))) > 0 AND k > 100".into(), ""),
        ("a long INSERT", "", format!("INSERT INTO t VALUES {} ON DUPLICATE KEY UPDATE v = t.v + VALUES(v)", rows.join(", ")), ""),
        ("a long INSERT IGNORE", "", format!("INSERT IGNORE INTO t VALUES {}", rows.join(", ")), ""),
        ("in a transaction", "BEGIN; INSERT INTO t (k, v) VALUES (5000, 1); SAVEPOINT a", format!("INSERT IGNORE INTO t (k, v) SELECT n % 2500, {last} FROM s ORDER BY n"), "COMMIT"),
        ("without autocommit", "SET autocommit = 0; INSERT INTO t (k, v) VALUES (5000, 1)", format!("INSERT IGNORE INTO t (k, v) SELECT n % 2500, {last} FROM s ORDER BY n"), "COMMIT"),
        ("first without autocommit", "SET autocommit = 0", format!("INSERT IGNORE INTO t (k, v) SELECT n % 2500, {last} FROM s ORDER BY n"), "ROLLBACK"),
        ("a temporary table", "CREATE TEMPORARY TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, k INT, v BIGINT, UNIQUE KEY k (k))", format!("INSERT IGNORE INTO t (k, v) SELECT n % 2500, {last} FROM s ORDER BY n"), ""),
        ("SELECT", "INSERT INTO t (k, v) VALUES (7, 7)", format!("SELECT SQL_CALC_FOUND_ROWS n, {last} AS l, CAST('1x' AS SIGNED) AS c FROM s ORDER BY l DESC, n LIMIT 5"), ""),
        ("SELECT of groups", "", format!("SELECT n % 10 AS g, SUM({last}) AS l, COUNT(*) FROM s GROUP BY g ORDER BY g LIMIT 3"), ""),
        ("a query that another began", "SET TRANSACTION ISOLATION LEVEL READ UNCOMMITTED", format!("SELECT (SELECT COUNT(*) FROM un) AS c, SUM({last}) AS l FROM s"), ""),
    ] {
        let mut answers = Vec::new();
        for again in [false, true] {
            let (mut c, id) = n.connect(Some("test")).await;
            all(&mut c, "DROP TABLE IF EXISTS t; DROP TABLE IF EXISTS un; CREATE TABLE un (a INT); CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, k INT, v BIGINT, UNIQUE KEY k (k)); INSERT INTO t (k, v) VALUES (-5, 0)").await;
            let mut other = n.connect(Some("test")).await.0;
            all(&mut other, "BEGIN; INSERT INTO un VALUES (1), (2), (3)").await;
            all(&mut c, before).await;
            let held = if again { Some(n.held().await) } else { None };
            let sql = q.clone();
            let j = tokio::spawn(async move {
                let said = c.run(&sql).await;
                (c, said)
            });
            if let Some(holders) = held {
                let waits = n.waits(id).await;
                holders.go().await;
                if !waits {
                    wrong.push(format!("{what}: it didn't wait"));
                }
            }
            let (mut c, said) = tokio::time::timeout(Duration::from_secs(50), j).await.expect("it ends").unwrap();
            // (The numbers of its first try are gone, as after any statement that failed: InnoDB gives none back.)
            let said = if said.starts_with("ok ") { said.split(" id ").next().unwrap().to_string() } else { said };
            let mut all = vec![said.chars().take(400).collect::<String>()];
            for q in ["SHOW COUNT(*) WARNINGS", "SHOW WARNINGS LIMIT 3", after, "SELECT COUNT(*), SUM(k), SUM(v), COUNT(DISTINCT k) FROM t", "SELECT COUNT(*) FROM t USE INDEX (k) WHERE k > -10", "SELECT MAX(id) - MIN(id) FROM t WHERE k BETWEEN 0 AND 1000"] {
                if !q.is_empty() {
                    all.push(format!("{q}: {}", c.run(q).await));
                }
            }
            answers.push(all);
        }
        let differ: Vec<_> = answers[0].iter().zip(&answers[1]).filter(|(a, b)| a != b).collect();
        println!("{what}: {:?}{}", answers[0], if differ.is_empty() { String::new() } else { format!("\n    again: {differ:?}") });
        if !differ.is_empty() {
            wrong.push(format!("{what}: {differ:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A long INSERT one of whose last values is large: it fits by itself, and waits for the others as short ones do.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a6_a_long_insert_waits_too() {
    let n = Node::start().await;
    let mut wrong = Vec::new();
    for (rows, at) in [(5, 3), (300, 299), (20_000, 100), (20_000, 19_990)] {
        for (what, large) in [("a constant", "LENGTH(REPEAT('x', 40000000))"), ("computed", "LENGTH(REPEAT('x', 40000000 - (SELECT MIN(n) FROM s)))")] {
            let list: Vec<String> = (1..=rows).map(|k| format!("(NULL, {k}, {})", if k == at { large } else { "1" })).collect();
            let q = format!("INSERT INTO t VALUES {}", list.join(", "));
            for held in [false, true] {
                let (mut c, id) = n.connect(Some("test")).await;
                all(&mut c, "DROP TABLE IF EXISTS t; CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, k INT, v BIGINT, UNIQUE KEY k (k))").await;
                let holders = if held { Some(n.held().await) } else { None };
                let (sql, began) = (q.clone(), Instant::now());
                let j = tokio::spawn(async move { c.run(&sql).await });
                let mut waited = false;
                if let Some(holders) = holders {
                    waited = n.waits(id).await;
                    holders.go().await;
                }
                let said = j.await.unwrap();
                println!("{rows} rows, {what} in number {at}, memory held by others: {held}: {said:?} in {:.1?}, waited {waited}", began.elapsed());
                if !said.starts_with(&format!("ok {rows} id ")) {
                    wrong.push(format!("{rows} rows, {what} in number {at}, memory held by others: {held}: {said}"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Many change rows at once, each in a table of its own. What a change writes and locks is counted in the same memory.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a7_many_changes_at_once() {
    let n = Node::start().await;
    let mut wrong = Vec::new();
    for connections in [1, 20, 40] {
        for (what, q) in [
            ("INSERT of 9,000 rows", "INSERT INTO own SELECT a.n * 10 + b.n, 1, 'text' FROM s a JOIN s b ON b.n <= 3"),
            ("INSERT of 16 MB", "INSERT INTO own SELECT id, 1, b FROM b WHERE n <= 2000"),
            ("UPDATE", "INSERT INTO own SELECT n, 1, 'text' FROM s; UPDATE own SET v = v + 1; UPDATE own SET v = v + LENGTH(REPEAT('x', 1000)) WHERE id > 5"),
            ("UPDATE of long rows", "INSERT INTO own SELECT id, 1, b FROM b WHERE n <= 1000; UPDATE own SET v = v + 1, s = CONCAT(s, 'x')"),
        ] {
            // Their tables first: what is measured is the changes.
            let mut c = n.connect(Some("test")).await.0;
            for k in 0..connections {
                all(&mut c, &format!("DROP TABLE IF EXISTS own_{k}; CREATE TABLE own_{k} (id INT PRIMARY KEY, v INT, s TEXT, KEY v (v))")).await;
            }
            let began = Instant::now();
            let mut jobs = tokio::task::JoinSet::new();
            for k in 0..connections {
                let n = n.clone();
                jobs.spawn(async move {
                    let mut c = n.connect(Some("test")).await.0;
                    let said = c.run(&q.replace("own", &format!("own_{k}"))).await;
                    said.lines().find(|l| failed(l)).map_or("done".to_string(), |l| l.chars().take(90).collect::<String>())
                });
            }
            let mut said = BTreeMap::new();
            while let Some(one) = jobs.join_next().await {
                *said.entry(one.unwrap()).or_insert(0) += 1;
            }
            println!("{connections} at once, {what}: {said:?} in {:.1?}; held now {}", began.elapsed(), n.room.0.held());
            if said.keys().any(|k| k != "done") {
                wrong.push(format!("{connections} at once, {what}: {said:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// FOUND_ROWS(), ROW_COUNT() and LAST_INSERT_ID() after one that began again, and its snapshot in a transaction.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a3_what_is_seen_and_said_afterwards() {
    let n = Node::start().await;
    let mut c = n.connect(Some("test")).await.0;
    all(&mut c, "CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, k INT, v BIGINT); INSERT INTO t (k, v) VALUES (1, 1), (2, 2)").await;
    let sum = large("s.n = 2900");
    let mut wrong = Vec::new();
    for (what, before, q, after, is) in [
        ("a snapshot", "BEGIN; SELECT COUNT(*) FROM t", format!("SELECT (SELECT COUNT(*) FROM t) AS c, SUM({sum}) > 0 AS l FROM s"), "SELECT COUNT(*) FROM t", "2|1"),
        ("FOUND_ROWS()", "SELECT 1", format!("SELECT SQL_CALC_FOUND_ROWS n, {sum} AS l FROM s ORDER BY l, n LIMIT 1"), "SELECT FOUND_ROWS()", "1|1"),
        ("LAST_INSERT_ID()", "INSERT INTO t (k, v) VALUES (3, 3)", format!("INSERT INTO t (id, k, v) SELECT 1000 + n, n, {sum} FROM s"), "SELECT LAST_INSERT_ID(), ROW_COUNT()", "ok 3000 id 4000"),
    ] {
        let (mut c, id) = n.connect(Some("test")).await;
        all(&mut c, before).await;
        let holders = n.held().await;
        let j = tokio::spawn(async move { let said = c.run(&q).await; (c, said) });
        let waits = n.waits(id).await;
        let mut other = n.connect(Some("test")).await.0;
        all(&mut other, "INSERT INTO t (k, v) VALUES (9, 9)").await;
        holders.go().await;
        let (mut c, said) = j.await.unwrap();
        let then = c.run(after).await;
        println!("{what}: waited {waits}, {said:?}, {after}: {then:?}");
        c.run("ROLLBACK").await;
        all(&mut other, "DELETE FROM t WHERE k > 2").await;
        if said != is || !waits {
            wrong.push(format!("{what}: {said}, not {is}; waited {waits}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// One that waits for memory ends when it is told to or its time is over, and whoever goes away leaves nothing behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a4_waiting_ends() {
    let n = Node::start().await;
    let before = n.room.0.held();
    let mut wrong = Vec::new();
    // One that can begin again waits in the queue; one that can't where it is.
    for (what, more) in [("in the queue", ""), ("where it is", ", @x := n")] {
        let q = format!("SELECT SUM(l) FROM (SELECT {} AS l{more} FROM s) x", large("n = 2900"));
        for how in ["KILL QUERY", "KILL CONNECTION", "max_execution_time", "gone"] {
            let (mut c, id) = n.connect(Some("test")).await;
            if how == "max_execution_time" {
                all(&mut c, "SET max_execution_time = 700").await;
            }
            let holders = n.held().await;
            let sql = q.clone();
            let began = Instant::now();
            let j = tokio::spawn(async move { let said = c.run(&sql).await; (said, began.elapsed()) });
            tokio::time::sleep(Duration::from_millis(500)).await;
            let told = Instant::now();
            match how {
                "max_execution_time" => {}
                "gone" => j.abort(),
                _ => { n.connect(None).await.0.run(&format!("{} {id}", how.replace("CONNECTION", ""))).await; }
            }
            let ended = tokio::time::timeout(Duration::from_secs(12), j).await;
            println!("{what}, {how}: {ended:?} {:?} after it was told", told.elapsed());
            let fine = match &ended {
                Ok(Ok((said, _))) => how != "gone" && (said.starts_with("1317") || said.starts_with("3024") || how == "KILL CONNECTION" && failed(said)),
                Ok(Err(e)) => how == "gone" && e.is_cancelled(),
                Err(_) => false,
            };
            // (One that waits where it is has its thread until its wait is over, for a client that is gone too.)
            let most = if how == "gone" && !more.is_empty() { 11_000 } else { 800 };
            if !(fine || how == "gone") || told.elapsed() > Duration::from_millis(most) {
                wrong.push(format!("{what}, {how}: {ended:?} after {:?}", told.elapsed()));
            }
            holders.go().await;
            // Whoever comes next is served, and nothing is held by nobody.
            let mut c = n.connect(Some("test")).await.0;
            let said = c.run(&q).await;
            drop(c);
            tokio::time::sleep(Duration::from_millis(50)).await;
            let held = n.room.0.held();
            println!("    then {said:?}; held {held}, before all {before}");
            if failed(&said) || held > before + (1 << 20) {
                wrong.push(format!("{what}, after {how}: {said}; held {held}, {before} before"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Who has locks doesn't keep them for long while they wait for memory, however their transaction began.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a8_locks_while_it_waits() {
    let n = Node::start().await;
    let mut c = n.connect(Some("test")).await.0;
    all(&mut c, "CREATE TABLE t (id INT PRIMARY KEY, v BIGINT); INSERT INTO t VALUES (1, 0), (2, 0)").await;
    let wants = format!("SELECT SUM({}) FROM s", large("n = 2900"));
    let mut wrong = Vec::new();
    for begin in ["BEGIN", "SET autocommit = 0"] {
        let mut row = n.connect(Some("test")).await.0;
        all(&mut row, begin).await;
        all(&mut row, "UPDATE t SET v = v + 1 WHERE id = 1").await;
        let holders = n.held().await;
        let sql = wants.clone();
        let began = Instant::now();
        let j = tokio::spawn(async move { let said = row.run(&sql).await; let took = began.elapsed(); row.run("COMMIT").await; (said, took) });
        let mut other = n.connect(Some("test")).await.0;
        let asked = Instant::now();
        let its = other.run("UPDATE t SET v = v + 1 WHERE id = 1").await;
        let waited = asked.elapsed();
        let (said, took) = j.await.unwrap();
        println!("{begin}: it waits {took:.1?}: {said:?}; who wants its row has it after {waited:.1?}: {its:?}");
        if took > Duration::from_secs(4) {
            wrong.push(format!("{begin}: it kept its locks for {took:.1?}"));
        }
        holders.go().await;
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

// -- LIKE by an index

struct Dice(u64);

impl Dice {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 11) % n as u64) as usize
    }
}

/// Letters that some language takes together, takes for others, or takes for nothing.
const LETTERS: &[&str] = &["a", "A", "b", "c", "C", "h", "H", "s", "S", "z", "l", "L", "d", "D", "n", "N", "g", "y", "Y", "i", "I", "j", "J", "e", "o", "u", "t", "ß", "ä", "Å", "å", "æ", "Æ", "ö", "Ø", "ü", "ñ", "ç", "č", "š", "ž", "ł", "ı", "İ", "đ", "é", "e\u{301}", "\u{301}", "\u{ad}", "\u{200d}", "ﬁ", "œ", "д", "Д", "й", "я", "ア", "あ", "か", "が", "ー", "漢", "한", "ᄒ", "ก", "เ", "😀", " ", "  ", "-", ".", "0", "1", "\t"];
/// Those it is mostly made of, so that beginnings meet.
const OFTEN: &[&str] = &["c", "h", "C", "H", "l", "L", "s", "z", "d", "ž", "a", "e", "\u{301}", " ", "ß", "s", "å", "i", "I"];

fn word(d: &mut Dice, most: usize) -> String {
    (0..d.below(most + 1)).map(|_| if d.below(3) > 0 { OFTEN[d.below(OFTEN.len())] } else { LETTERS[d.below(LETTERS.len())] }).collect()
}

/// An index answers `LIKE` what the table answers, in every collation there is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn b1_like_by_an_index_in_every_collation() {
    let s = Arc::new(Server::start().await);
    let mut c = s.connect(Some("test")).await;
    let names: Vec<String> = c.run("SELECT COLLATION_NAME FROM information_schema.COLLATIONS WHERE CHARACTER_SET_NAME IN ('utf8mb4', 'utf8mb3', 'latin1', 'ascii', 'latin2', 'cp1250', 'gbk', 'sjis', 'big5') ORDER BY 1").await.lines().map(String::from).collect();
    println!("{} collations", names.len());
    let names = Arc::new(names);
    let mut jobs = tokio::task::JoinSet::new();
    for part in 0..4 {
        let (s, names) = (s.clone(), names.clone());
        jobs.spawn(async move {
            let mut c = s.connect(Some("test")).await;
            let (mut asked, mut found, mut wrong, mut by_range) = (0, 0, BTreeMap::<String, Vec<String>>::new(), 0);
            for (at, name) in names.iter().enumerate().filter(|(at, _)| at % 4 == part) {
                let mut d = Dice(0x9E37_79B9 + at as u64 * 7919);
                let charset = name.split('_').next().unwrap();
                let t = format!("t{at}");
                let made = c.run(&format!("CREATE TABLE {t} (id INT PRIMARY KEY, g INT, a VARCHAR(30) CHARACTER SET {charset} COLLATE {name}, KEY a (a), KEY p (a(2)), KEY d (a DESC), KEY g (g, a), KEY l ((LOWER(a))))")).await;
                if failed(&made) {
                    wrong.entry("no table".into()).or_default().push(format!("{name}: {made}"));
                    continue;
                }
                let words: Vec<String> = (0..500).map(|_| word(&mut d, 5)).collect();
                let rows: Vec<String> = words.iter().enumerate().map(|(n, w)| format!("({n}, {}, '{w}')", n % 3)).collect();
                c.run(&format!("INSERT IGNORE INTO {t} VALUES {}", rows.join(", "))).await;
                c.run(&format!("ANALYZE TABLE {t}")).await;
                for q in 0..60 {
                    // As a row begins, or by chance; in another case; with wildcards behind it.
                    let mut p = if d.below(4) > 0 { let w: Vec<char> = words[d.below(words.len())].chars().collect(); w[..d.below(w.len() + 1)].iter().collect() } else { word(&mut d, 3) };
                    p = match d.below(4) { 0 => p.to_uppercase(), 1 => p.to_lowercase(), _ => p };
                    p.push_str(["%", "%", "%", "_%", "%h%", "", "_", "\\\\%%"][d.below(8)]);
                    let (index, column, and) = [("a", "a", ""), ("p", "a", ""), ("d", "a", ""), ("g", "a", " AND g = 1"), ("l", "LOWER(a)", "")][d.below(5)];
                    let of = |hint: &str| format!("SELECT id FROM {t} {hint} WHERE {column} LIKE '{p}'{and} ORDER BY id");
                    let (scan, by) = (c.run(&of("USE INDEX ()")).await, c.run(&of(&format!("FORCE INDEX ({index})"))).await);
                    asked += 1;
                    found += scan.lines().count();
                    if q < 3 {
                        by_range += c.run(&format!("EXPLAIN {}", of(&format!("FORCE INDEX ({index})")))).await.contains("range") as usize;
                    }
                    if scan != by {
                        let known = index == "p" && !name.ends_with("_ci") ;
                        wrong.entry(format!("{index}{}", if known { ", known" } else { "" })).or_default().push(format!("{name}: {}: the index {} rows, the table {}", of(&format!("FORCE INDEX ({index})")), by.lines().count(), scan.lines().count()));
                    }
                }
                c.run(&format!("DROP TABLE {t}")).await;
            }
            (asked, found, by_range, wrong)
        });
    }
    let mut bad = Vec::new();
    while let Some(one) = jobs.join_next().await {
        let (asked, found, by_range, wrong) = one.unwrap();
        println!("{asked} asked, {found} rows found, {by_range} of the first by a range");
        for (what, l) in wrong {
            println!("  {what}: {} wrong, as {:#?}", l.len(), &l[..l.len().min(4)]);
            if !what.ends_with("known") {
                bad.push(format!("{what}: {}", l.len()));
            }
        }
    }
    assert!(bad.is_empty(), "{bad:?}");
}

/// The same where the pattern isn't a constant, has an escape of its own, or is in a join, a change or partitions.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn b2_like_by_an_index_in_other_places() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "SET cte_max_recursion_depth = 5000; CREATE TABLE t (id INT PRIMARY KEY, a VARCHAR(30), g INT, KEY a (a), KEY g (g, a)); CREATE TABLE p (id INT, a VARCHAR(30), KEY a (a)) PARTITION BY HASH (id) PARTITIONS 3;
        CREATE TABLE w (n INT PRIMARY KEY, x VARCHAR(30), y VARCHAR(30) COLLATE utf8mb4_bin, z CHAR(5), i INT); INSERT INTO w VALUES (1, 'ab', 'aB', 'a', 1), (2, '', '', '', 12), (3, NULL, NULL, NULL, NULL), (4, 'a%', 'a_', 'A', 3), (5, 'c\\\\', 'b ', 'b', 0), (6, 'Zz', 'zZ', 'q', 5);
        INSERT INTO t WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 2000) SELECT n, CONCAT(ELT(n % 9 + 1, 'ab', 'aB', 'a%', 'a_b', 'c\\\\x', 'Zz', '', ' a', '12'), IF(n % 4, n % 13, '')), n % 3 FROM q; INSERT INTO p SELECT id, a FROM t; INSERT INTO t VALUES (9001, NULL, 1); ANALYZE TABLE t, p, w").await;
    let mut wrong = Vec::new();
    let mut found = 0;
    for q in [
        "SELECT w.n, COUNT(t.id), SUM(t.id) FROM w LEFT JOIN t {} ON t.a LIKE CONCAT(w.x, '%') GROUP BY w.n ORDER BY w.n", "SELECT w.n, COUNT(t.id), SUM(t.id) FROM w JOIN t {} ON t.a LIKE CONCAT(w.y, '%') GROUP BY w.n ORDER BY w.n",
        "SELECT w.n, COUNT(t.id), SUM(t.id) FROM w JOIN t {} ON t.a LIKE CONCAT(w.z, '%') GROUP BY w.n ORDER BY w.n", "SELECT w.n, COUNT(t.id), SUM(t.id) FROM w JOIN t {} ON t.a LIKE CONCAT(w.i, '%') GROUP BY w.n ORDER BY w.n", "SELECT w.n, COUNT(t.id), SUM(t.id) FROM w JOIN t {} ON t.a LIKE w.x GROUP BY w.n ORDER BY w.n",
        "SELECT w.n, (SELECT COUNT(*) FROM t {} WHERE t.a LIKE CONCAT(w.x, '_%') AND t.g = 1) FROM w ORDER BY w.n",
        "SELECT id FROM t {} WHERE a LIKE 'a|%%' ESCAPE '|' ORDER BY id", "SELECT id FROM t {} WHERE a LIKE 'a|_b%' ESCAPE '|' ORDER BY id", "SELECT id FROM t {} WHERE a LIKE 'a\\_b%' ORDER BY id", "SELECT id FROM t {} WHERE a LIKE 'c\\\\\\\\%' ORDER BY id", "SELECT id FROM t {} WHERE a LIKE 'a%b' ESCAPE 'b' ORDER BY id",
        "SELECT id FROM t {} WHERE a LIKE 12 ORDER BY id", "SELECT id FROM t {} WHERE a LIKE NULL ORDER BY id", "SELECT id FROM t {} WHERE a LIKE '%' ORDER BY id", "SELECT id FROM t {} WHERE a LIKE '' ORDER BY id", "SELECT id FROM t {} WHERE a NOT LIKE 'a%' ORDER BY id", "SELECT id FROM t {} WHERE NOT a LIKE 'ab%' OR a LIKE 'Z%' ORDER BY id",
        "SELECT id FROM t {} WHERE a LIKE 'AB%' COLLATE utf8mb4_bin ORDER BY id", "SELECT id FROM t {} WHERE a COLLATE utf8mb4_bin LIKE 'aB%' ORDER BY id", "SELECT id FROM t {} WHERE a LIKE BINARY 'aB%' ORDER BY id", "SELECT id FROM t {} WHERE a LIKE _latin1'ab%' ORDER BY id", "SELECT id FROM t {} WHERE a LIKE 'ab%' AND a > 'ab5' AND a LIKE '%1' ORDER BY id",
        "SELECT id FROM t {} WHERE a LIKE 'ab%' AND g IN (0, 2) ORDER BY id", "SELECT id, a FROM t {} WHERE a LIKE 'ab%' ORDER BY a DESC, id LIMIT 40", "SELECT id FROM p {} WHERE a LIKE 'ab%' ORDER BY id", "SELECT id FROM p {} WHERE a LIKE 'zz%' AND id % 5 = 1 ORDER BY id",
    ] {
        for hint in ["", "FORCE INDEX (a)"] {
            let (scan, by) = (c.run(&q.replace("{}", "USE INDEX ()")).await, c.run(&q.replace("{}", hint)).await);
            assert!(!failed(&scan), "{q}: {scan}");
            found += scan.lines().count();
            if scan != by {
                wrong.push(format!("{q} with {hint:?}: {} rows, the table {}", by.lines().count(), scan.lines().count()));
            }
        }
    }
    // Changes find what the scan finds.
    for (q, rest) in [("DELETE FROM t WHERE a LIKE 'ab%'", "SELECT COUNT(*) FROM t USE INDEX () WHERE LEFT(a, 2) = 'ab'"), ("UPDATE t SET a = 'moved' WHERE a LIKE 'zz%'", "SELECT COUNT(*) FROM t USE INDEX () WHERE LEFT(a, 2) = 'zz'"), ("UPDATE t SET a = CONCAT(a, 'c') WHERE a LIKE 'a%'", "SELECT COUNT(*) FROM t USE INDEX () WHERE LEFT(a, 1) = 'a' AND (RIGHT(a, 1) <> 'c' OR RIGHT(a, 2) = 'cc')")] {
        let (said, left) = (c.run(q).await, c.run(rest).await);
        println!("{q}: {said}; left {left}");
        if left != "0" {
            wrong.push(format!("{q}: {said}; left {left}"));
        }
    }
    println!("{found} rows found");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Bounds of two types: BETWEEN compares its three values in one way, by an index too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn b3_between_values_of_two_types() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, s VARCHAR(20), l VARCHAR(20) CHARACTER SET latin1, i INT, d DECIMAL(8,2), dt DATETIME, KEY s (s), KEY l (l), KEY i (i), KEY d (d), KEY dt (dt), KEY f ((SUBSTRING(l, 1, 3))));
        INSERT INTO t (s, l, i, d, dt) VALUES ('abc', 'abc', 1, 1.5, '2024-01-01'), ('ABC', 'ABC', -1, 2, '2024-06-01'), ('', '', 0, 0, '2024-12-31'), ('10', '10', 10, 10, '2025-01-01'), ('9x', '9x', 9, 9.99, '1999-01-01'), ('zz', 'zz', 11, -3, NULL), (NULL, NULL, NULL, NULL, '2024-01-02'), ('1', '1', 5, 5.5, '2024-02-29'), (' a', ' a', 7, 7, '2024-02-28'), ('b', 'b', 100, 100, '2030-01-01')").await;
    let mut wrong = Vec::new();
    let mut asked = 0;
    let ends = ["'ABC'", "10", "'9'", "0", "'zz'", "1.5", "'2024-02-29'", "20240601", "'x'", "NULL", "''", "-1", "'10.5'", "1e1"];
    for (column, index) in [("s", "s"), ("l", "l"), ("i", "i"), ("d", "d"), ("dt", "dt"), ("SUBSTRING(l, 1, 3)", "f")] {
        for low in ends {
            for high in ends {
                for not in ["", "NOT "] {
                    let q = |hint: &str| format!("SELECT GROUP_CONCAT(id ORDER BY id) FROM t {hint} WHERE {column} {not}BETWEEN {low} AND {high}");
                    let (scan, by) = (c.run(&q("USE INDEX ()")).await, c.run(&q(&format!("FORCE INDEX ({index})"))).await);
                    asked += 1;
                    if scan != by {
                        wrong.push(format!("{column} {not}BETWEEN {low} AND {high}: by the index {by}, by the table {scan}"));
                    }
                }
            }
        }
    }
    println!("{asked} asked, {} wrong", wrong.len());
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// -- LIMIT

/// With a LIMIT come the rows that come without, from there on and so many.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c1_limit_is_a_part_of_all() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "CREATE TABLE t (id INT PRIMARY KEY, k INT, g INT, s VARCHAR(20), KEY k (k), KEY g (g, k));
        CREATE TABLE u (id INT, k INT, KEY k (k)); CREATE TABLE p (id INT, k INT, KEY k (k)) PARTITION BY HASH (id) PARTITIONS 4;
        SET cte_max_recursion_depth = 5000;
        INSERT INTO t WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 3000) SELECT n, n * 7919 % 1009, n % 7, CONCAT('s', n % 50) FROM q;
        INSERT INTO u SELECT id, k FROM t; INSERT INTO p SELECT id, k FROM t; ANALYZE TABLE t, u, p").await;
    let mut wrong = Vec::new();
    let mut asked = 0;
    for q in [
        "SELECT id FROM t ORDER BY id", "SELECT id FROM t WHERE k > 900 ORDER BY id", "SELECT id, k FROM t WHERE s = 's7' ORDER BY id DESC", "SELECT id, k FROM t FORCE INDEX (k) WHERE id % 3 = 0 ORDER BY k, id",
        "SELECT k, id FROM t WHERE g = 3 ORDER BY k, id", "SELECT k, id FROM t WHERE g IN (1, 5) ORDER BY g, k, id", "SELECT DISTINCT g FROM t ORDER BY g", "SELECT g, COUNT(*) FROM t GROUP BY g HAVING COUNT(*) > 1 ORDER BY g",
        "SELECT a.id, b.id FROM t a JOIN t b ON b.k = a.k AND b.id <> a.id ORDER BY a.id, b.id", "SELECT a.id, b.id FROM t a LEFT JOIN u b ON b.k = a.id AND b.id < 100 ORDER BY a.id, b.id",
        "SELECT a.id FROM t a WHERE EXISTS (SELECT 1 FROM u WHERE u.k = a.id) ORDER BY a.id", "SELECT a.id, (SELECT b.id FROM u b WHERE b.k = a.k ORDER BY b.id LIMIT 1) AS x FROM t a WHERE a.g = 2 ORDER BY a.id",
        "SELECT id FROM t WHERE id < 40 UNION ALL SELECT id FROM u WHERE id < 40", "SELECT id FROM t WHERE id < 700 UNION SELECT id + 300 FROM u WHERE id < 700 ORDER BY 1", "SELECT x.id FROM (SELECT id, k FROM t WHERE k < 500 ORDER BY id LIMIT 600) x WHERE x.k % 2 = 0 ORDER BY x.id",
        "SELECT id, SUM(k) OVER (ORDER BY id) FROM t ORDER BY id", "SELECT id FROM t WHERE k > 100 ORDER BY id FOR UPDATE", "SELECT id FROM t FORCE INDEX (k) WHERE k BETWEEN 100 AND 400 AND id % 2 = 1 ORDER BY k, id LOCK IN SHARE MODE", "SELECT id, k FROM p WHERE k % 5 = 1 ORDER BY id, k", "SELECT id FROM p FORCE INDEX (k) ORDER BY k, id",
        "WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 900) SELECT n FROM q WHERE n % 4 = 0",
    ] {
        let whole = c.run(q).await;
        assert!(!failed(&whole), "{q}: {whole}");
        let whole: Vec<&str> = whole.lines().collect();
        for (from, count) in [(0, 0), (0, 1), (0, 2), (1, 1), (0, 7), (5, 7), (0, 127), (0, 128), (0, 129), (100, 28), (0, 256), (200, 300), (0, 1000), (whole.len().saturating_sub(1), 1), (whole.len().saturating_sub(3), 10), (whole.len(), 5), (0, 100_000)] {
            let (a, b) = match q.find(" FOR UPDATE").or(q.find(" LOCK IN")) { Some(n) => q.split_at(n), None => (q, "") };
            let said = c.run(&format!("{a} LIMIT {from}, {count}{b}")).await;
            let is: Vec<&str> = whole.iter().skip(from).take(count).copied().collect();
            asked += 1;
            if said.lines().collect::<Vec<_>>() != is {
                wrong.push(format!("{a} LIMIT {from}, {count}{b}: {} rows, not {}: {:?}", said.lines().count(), is.len(), said.lines().zip(&is).find(|(a, b)| a != *b)));
            }
        }
        // As a prepared one, and as a derived table whose rows are looked through more than once.
        let said = c.run(&format!("SELECT COUNT(*) FROM (SELECT 1 AS o UNION ALL SELECT 2) y JOIN (SELECT * FROM ({}) z LIMIT 150) x", q.replace(" FOR UPDATE", "").replace(" LOCK IN SHARE MODE", ""))).await;
        let is = whole.len().min(150) * 2;
        if said != is.to_string() && !said.starts_with("1060") {
            wrong.push(format!("twice over 150 of {q}: {said}, not {is}"));
        }
    }
    println!("{asked} asked");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Which rows a LIMIT locks, as performance_schema.data_locks of 8.4.13 has them: those it looked at on the way, and
/// none behind them. (An UPDATE that sorts locks all it finds there too.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c2_limit_locks_no_row_behind_it() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "CREATE TABLE t (id INT PRIMARY KEY, k INT, v INT, KEY k (k)); INSERT INTO t VALUES (1, 10, 0), (2, 20, 0), (3, 30, 0), (4, 40, 0), (5, 50, 0), (6, 60, 0), (7, 70, 0), (8, 80, 0);
        CREATE TABLE jobs (id INT PRIMARY KEY, state VARCHAR(10), at INT, body VARCHAR(20), KEY s (state, at)); INSERT INTO jobs SELECT id, IF(id < 7, 'new', 'done'), 100 - id, 'text' FROM t;
        CREATE TABLE big (id INT AUTO_INCREMENT PRIMARY KEY, state VARCHAR(10), body VARCHAR(100), KEY s (state)); SET cte_max_recursion_depth = 10000;
        INSERT INTO big WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 5000) SELECT n, IF(n > 4000, 'new', 'done'), REPEAT('b', 50) FROM q;
        CREATE TABLE plain (id INT AUTO_INCREMENT PRIMARY KEY, state VARCHAR(10), body VARCHAR(100)); INSERT INTO plain SELECT * FROM big; ANALYZE TABLE t, jobs, big, plain").await;
    for q in ["SELECT * FROM big WHERE state = 'new' ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED", "SELECT id FROM big WHERE state = 'new' ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED", "SELECT * FROM big WHERE state = 'new' LIMIT 1 FOR UPDATE SKIP LOCKED",
        "UPDATE big SET state = 'mine' WHERE state = 'new' ORDER BY id LIMIT 1", "SELECT * FROM plain WHERE state = 'done' ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED", "SELECT id FROM plain WHERE state = 'done' ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED"] {
        let table = if q.contains("big") { "big" } else { "plain" };
        c.run("BEGIN").await;
        let said = c.run(q).await.lines().count();
        let mut other = s.connect(Some("test")).await;
        let free = other.run(&format!("SELECT id FROM {table} USE INDEX () WHERE id > 0 ORDER BY id FOR UPDATE SKIP LOCKED")).await.lines().count();
        c.run("ROLLBACK").await;
        println!("{q}: {said} rows, locked are {}; {:?}", 5000 - free, c.run(&format!("EXPLAIN {q}")).await);
    }
    let mut wrong = Vec::new();
    for (level, table, q, free) in [
        ("REPEATABLE READ", "t", "SELECT id FROM t ORDER BY id LIMIT 3 FOR UPDATE", "4, 5, 6, 7, 8"),
        ("REPEATABLE READ", "t", "SELECT id FROM t WHERE id % 2 = 0 ORDER BY id LIMIT 2 FOR UPDATE", "5, 6, 7, 8"),
        ("REPEATABLE READ", "t", "SELECT * FROM t WHERE id % 2 = 0 ORDER BY id LIMIT 2 FOR UPDATE", "5, 6, 7, 8"),
        ("REPEATABLE READ", "t", "SELECT id FROM t WHERE v = 0 ORDER BY id LIMIT 2 FOR UPDATE", "3, 4, 5, 6, 7, 8"),
        ("REPEATABLE READ", "t", "SELECT id FROM t FORCE INDEX (k) WHERE k > 15 ORDER BY k LIMIT 1, 2 FOR UPDATE", "1, 5, 6, 7, 8"),
        ("REPEATABLE READ", "t", "UPDATE t SET v = v + 1 ORDER BY id LIMIT 3", "4, 5, 6, 7, 8"),
        ("REPEATABLE READ", "t", "UPDATE t SET v = v + 1 WHERE v = 0 ORDER BY id LIMIT 3", "4, 5, 6, 7, 8"),
        ("REPEATABLE READ", "t", "DELETE FROM t ORDER BY id LIMIT 2", "3, 4, 5, 6, 7, 8"),
        ("REPEATABLE READ", "t", "SELECT id FROM t ORDER BY id LIMIT 2 FOR UPDATE SKIP LOCKED", "3, 4, 5, 6, 7, 8"),
        ("READ COMMITTED", "t", "SELECT id FROM t WHERE id % 2 = 0 ORDER BY id LIMIT 2 FOR UPDATE", "1, 3, 5, 6, 7, 8"),
        ("REPEATABLE READ", "jobs", "SELECT id FROM jobs WHERE state = 'new' ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED", "2, 3, 4, 5, 6, 7, 8"),
        ("REPEATABLE READ", "jobs", "SELECT * FROM jobs WHERE state = 'new' ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED", "2, 3, 4, 5, 6, 7, 8"),
        ("REPEATABLE READ", "jobs", "SELECT * FROM jobs WHERE state = 'new' ORDER BY at LIMIT 1 FOR UPDATE SKIP LOCKED", "1, 2, 3, 4, 5, 7, 8"),
        ("READ COMMITTED", "jobs", "SELECT * FROM jobs WHERE state = 'new' ORDER BY at LIMIT 1 FOR UPDATE SKIP LOCKED", "1, 2, 3, 4, 5, 7, 8"),
        ("REPEATABLE READ", "jobs", "SELECT * FROM jobs WHERE state = 'new' AND at < 200 ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED", "2, 3, 4, 5, 6, 7, 8"),
        ("REPEATABLE READ", "jobs", "UPDATE jobs SET state = 'mine' WHERE state = 'new' ORDER BY id LIMIT 1", "7, 8"),
    ] {
        c.run(&format!("SET SESSION TRANSACTION ISOLATION LEVEL {level}")).await;
        c.run("BEGIN").await;
        let said = c.run(q).await;
        let mut other = s.connect(Some("test")).await;
        let its = other.run(&format!("SELECT id FROM {table} USE INDEX () WHERE id > 0 ORDER BY id FOR UPDATE SKIP LOCKED")).await.lines().collect::<Vec<_>>().join(", ");
        c.run("ROLLBACK").await;
        let plan = c.run(&format!("EXPLAIN {q}")).await;
        println!("{level}: {q}: {said:?}; free are {its}; {plan:?}");
        // (More of them free than 8.4.13 leaves is as good.)
        if !free.split(", ").all(|f| its.split(", ").any(|i| i == f)) {
            wrong.push(format!("{level}: {q}: free are {its:?}, not {free:?}; {plan}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The queries that job queues ask for the next one, on tables of every size: what one worker locks the others don't
/// get. Beside what 8.4.13 locks (performance_schema.data_locks), at REPEATABLE READ and READ COMMITTED alike.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c3_the_next_job() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "SET cte_max_recursion_depth = 10000").await;
    let mut wrong = Vec::new();
    for (at, n) in [2, 5, 20, 200, 2000].into_iter().enumerate() {
        all(&mut c, &format!("DROP TABLE IF EXISTS l, r, j;
            CREATE TABLE l (id BIGINT UNSIGNED AUTO_INCREMENT PRIMARY KEY, queue VARCHAR(255) NOT NULL, payload LONGTEXT NOT NULL, attempts TINYINT UNSIGNED NOT NULL, reserved_at INT UNSIGNED, available_at INT UNSIGNED NOT NULL, created_at INT UNSIGNED NOT NULL, KEY jobs_queue_index (queue));
            INSERT INTO l (queue, payload, attempts, available_at, created_at) WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < {n}) SELECT 'default', REPEAT('p', 300), 0, 1690000000 + n, 1690000000 FROM q;
            CREATE TABLE r (id BIGINT AUTO_INCREMENT PRIMARY KEY, job_id BIGINT NOT NULL, queue_name VARCHAR(255) NOT NULL, priority INT NOT NULL DEFAULT 0, created_at DATETIME(6) NOT NULL, UNIQUE KEY job (job_id), KEY poll_all (priority, job_id), KEY poll (queue_name, priority, job_id));
            INSERT INTO r (job_id, queue_name, created_at) WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < {n}) SELECT n, 'default', '2024-01-01' FROM q;
            CREATE TABLE j (id INT AUTO_INCREMENT PRIMARY KEY, state VARCHAR(10) NOT NULL, run_at INT NOT NULL, body VARCHAR(200), KEY s (state, run_at));
            INSERT INTO j (state, run_at, body) WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < {n}) SELECT 'new', 1690000000 + n, REPEAT('b', 100) FROM q;
            ANALYZE TABLE l, r, j")).await;
        for (what, q, is) in [
        ("Laravel", "SELECT * FROM l WHERE queue = 'default' AND ((reserved_at IS NULL AND available_at <= 1700000000) OR (reserved_at <= 1600000000)) ORDER BY id ASC LIMIT 1 FOR UPDATE SKIP LOCKED", [1, 1, 1, 1, 1]),
        ("Solid Queue", "SELECT r.id, r.job_id FROM r WHERE queue_name = 'default' ORDER BY priority ASC, job_id ASC LIMIT 1 FOR UPDATE SKIP LOCKED", [1, 1, 1, 1, 1]),
        ("Solid Queue, all queues", "SELECT r.id, r.job_id FROM r ORDER BY priority ASC, job_id ASC LIMIT 1 FOR UPDATE SKIP LOCKED", [1, 1, 1, 1, 1]),
        ("by state", "SELECT * FROM j WHERE state = 'new' ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED", [1, 1, 1, 1, 1]),
        ("by state, its number", "SELECT id FROM j WHERE state = 'new' ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED", [1, 1, 1, 1, 1]),
        ("by state, five", "SELECT id FROM j WHERE state = 'new' ORDER BY id LIMIT 5 FOR UPDATE SKIP LOCKED", [2, 5, 20, 200, 5]),
        ("by state and time", "SELECT * FROM j WHERE state = 'new' AND run_at <= 1700000000 ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED", [1, 1, 1, 1, 1]),
        ("without an order", "SELECT * FROM j WHERE state = 'new' LIMIT 1 FOR UPDATE SKIP LOCKED", [1, 1, 1, 1, 1])] {
            let is: [usize; 5] = is;
            let table = q.split(" FROM ").nth(1).unwrap().split(' ').next().unwrap();
            for level in ["REPEATABLE READ", "READ COMMITTED"] {
                all(&mut c, &format!("SET SESSION TRANSACTION ISOLATION LEVEL {level}; BEGIN")).await;
                let said = c.run(q).await;
                assert!(!failed(&said), "{q}: {said}");
                let mut other = s.connect(Some("test")).await;
                let next = other.run(q).await.lines().count();
                let locked = n - other.run(&format!("SELECT id FROM {table} USE INDEX () WHERE id > 0 ORDER BY id FOR UPDATE SKIP LOCKED")).await.lines().count();
                c.run("ROLLBACK").await;
                // (Fewer than 8.4.13 locks is as good: the next worker gets more.)
                if locked > is[at] {
                    wrong.push(format!("{what}, {n} rows, {level}: {locked} are locked, not {}; the next worker gets {next}: {}", is[at], c.run(&format!("EXPLAIN {q}")).await));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

// -- CHECK TABLE

/// It finds nothing where nothing is wrong, whatever the table is like, also while others write.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d1_check_table_of_sound_tables() {
    let s = Arc::new(Server::start().await);
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "SET cte_max_recursion_depth = 5000; CREATE TABLE seed (n INT PRIMARY KEY);
        INSERT INTO seed WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 3000) SELECT n FROM q;
        CREATE TABLE a (id INT AUTO_INCREMENT PRIMARY KEY, s VARCHAR(40), n INT, j JSON, x INT AS (n * 2) VIRTUAL, y INT AS (n + 1) STORED, KEY s (s), KEY p (s(3)), KEY e (s DESC, n), UNIQUE KEY u (n, id), KEY f ((LOWER(s))), KEY xy (x, y), FULLTEXT KEY w (s));
        INSERT INTO a (s, n, j) SELECT CONCAT(IF(n % 2, 'É', 'e'), 'cho ', n % 90), n % 100, JSON_OBJECT('a', JSON_ARRAY(n % 5, n % 7)) FROM seed;
        CREATE TABLE h (a INT, b VARCHAR(20), KEY b (b)); INSERT INTO h SELECT n % 5, IF(n % 9, CONCAT('b', n % 30), NULL) FROM seed;
        CREATE TABLE p (a INT, b VARCHAR(20), KEY b (b)) PARTITION BY RANGE (a) (PARTITION p0 VALUES LESS THAN (1000), PARTITION p1 VALUES LESS THAN MAXVALUE); INSERT INTO p SELECT n, CONCAT('b', n % 30) FROM seed;
        UPDATE a SET n = n + 1, s = UPPER(s) WHERE id % 3 = 0; DELETE FROM a WHERE id % 11 = 0; UPDATE p SET a = a + 900 WHERE a % 4 = 0; UPDATE h SET b = 'x' WHERE a = 2;
        ALTER TABLE h ADD KEY ab (a, b), ADD COLUMN c INT DEFAULT 7, ADD KEY c (c)").await;
    let mut jobs = tokio::task::JoinSet::new();
    let until = Instant::now() + Duration::from_secs(4);
    for w in 0..3 {
        let s = s.clone();
        jobs.spawn(async move {
            let mut c = s.connect(Some("test")).await;
            let mut k = 0;
            while Instant::now() < until {
                k += 1;
                c.run(&format!("INSERT INTO a (s, n, j) VALUES ('new {k}', {k}, '{{\"a\": [{k}]}}')")).await;
                c.run(&format!("UPDATE a SET s = CONCAT('w', {k}), n = n + 1 WHERE id = {}", k * 3 + w)).await;
                c.run(&format!("UPDATE p SET a = 2500 - a WHERE a = {}", (k * 7 + w) % 2500)).await;
                c.run(&format!("DELETE FROM h WHERE a = 1 AND b = 'b{}' LIMIT 1", k % 30)).await;
            }
        });
    }
    let mut looks = 0;
    while Instant::now() < until {
        for how in ["", " QUICK", " EXTENDED"] {
            let said = c.run(&format!("CHECK TABLE a, h, p{how}")).await;
            assert_eq!(said, "test.a|check|status|OK\ntest.h|check|status|OK\ntest.p|check|status|OK", "beside others");
            looks += 1;
        }
    }
    while let Some(j) = jobs.join_next().await {
        j.unwrap();
    }
    println!("looked {looks} times");
}

/// And it finds what is: an entry that is gone, one too many, one of another row, a row that is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn d2_check_table_of_damaged_ones() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "CREATE TABLE t (id INT PRIMARY KEY, a INT, b VARCHAR(20), KEY a (a), KEY b (b)); INSERT INTO t VALUES (1, 1, 'one'), (2, 2, 'two')").await;
    let db = s.engine.stored().clone();
    let entries = async || {
        let tx = db.begin(TxOptions::default()).unwrap();
        let mut scan = tx.scan(KeyRange::new(vec![], vec![0xff; 9]), ScanOptions::default()).unwrap();
        let mut all = BTreeMap::new();
        loop {
            let b = scan.next_batch().await.unwrap();
            if b.is_empty() { break; }
            for n in 0..b.len() { all.insert(b.key(n).to_vec(), b.value(n).to_vec()); }
        }
        drop(scan);
        tx.rollback().await.unwrap();
        all
    };
    let before = entries().await;
    all(&mut c, "INSERT INTO t VALUES (3, 3, 'three')").await;
    let after = entries().await;
    let new: Vec<_> = after.iter().filter(|(k, _)| !before.contains_key(*k)).collect();
    println!("{} new entries: {new:?}", new.len());
    println!("sound: {}", c.run("CHECK TABLE t").await);
    let mut wrong = Vec::new();
    for (k, v) in &new {
        let tx = db.begin(TxOptions::default()).unwrap();
        tx.load(Bytes::from((*k).clone()), None).await.unwrap();
        tx.commit().await.unwrap();
        let said = c.run("CHECK TABLE t").await;
        println!("without {k:?}: {said:?}");
        if !said.contains("Corrupt") { wrong.push(format!("without {k:?}: {said}")); }
        let tx = db.begin(TxOptions::default()).unwrap();
        tx.load(Bytes::from((*k).clone()), Some(Bytes::from((*v).clone()))).await.unwrap();
        tx.commit().await.unwrap();
        let said = c.run("CHECK TABLE t").await;
        if said != "test.t|check|status|OK" { wrong.push(format!("with it again: {said}")); }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
