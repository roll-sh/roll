//! Review rv-engine, fifth look: what came with the six corrections. Each test that fails is a finding.
//!
//! `cargo test --profile fleet -p mysql-engine --test rv_fifth -- --test-threads=1 --nocapture`
#![allow(dead_code)]

mod support;

use async_trait::async_trait;
use budget::{Budget, Hold, Share, Who};
use kv_store::{Store, StoreOptions};
use mysql_engine::{Access, ClientOptions, Column, Done, Engine, Login, Options, Room, Sink, Work, WorkOptions};
use mysql_types::{Result, Value};
use pg_storage::{Objects, StorageConfig};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};
use support::{Client, Server};
use tenant_log::{Log, LogConfig};
use tokio::sync::Notify;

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

/// A long text is handed on once for the statement, not again for each row that a trigger or a function runs for, nor
/// for each step of a long program.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e1_long_texts_and_what_runs_for_each_row() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "SET cte_max_recursion_depth = 100000; CREATE TABLE t (id INT PRIMARY KEY, n INT); INSERT INTO t WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 10000) SELECT n, 0 FROM q; CREATE TABLE log (n INT)").await;
    c.run("CREATE TRIGGER g BEFORE UPDATE ON t FOR EACH ROW BEGIN SET NEW.n = OLD.n + 1; SET @x = 1; IF NEW.n < 0 THEN INSERT INTO log VALUES (1); END IF; END").await;
    c.run("CREATE FUNCTION f(x INT) RETURNS INT READS SQL DATA RETURN (SELECT COUNT(*) FROM log) + x").await;
    let pad = |n: usize| format!("/* {} */", "x".repeat(n));
    for (name, n) in [("short", 10), ("long", 40_000)] {
        c.run(&format!("CREATE PROCEDURE p_{name}() BEGIN DECLARE i INT DEFAULT 0; {} WHILE i < 10000 DO SET i = i + 1; UPDATE log SET n = i WHERE n = i; END WHILE; END", pad(n))).await;
    }
    let mut wrong = Vec::new();
    for (what, short, long) in [
        ("a trigger", format!("UPDATE t SET n = n + 1 {}", pad(10)), format!("UPDATE t SET n = n + 1 {}", pad(40_000))),
        ("a function", format!("SELECT SUM(f(n)) FROM t {}", pad(10)), format!("SELECT SUM(f(n)) FROM t {}", pad(40_000))),
        ("a program", "CALL p_short()".into(), "CALL p_long()".into()),
    ] {
        let mut took = Vec::new();
        for q in [short, long] {
            let mut least = Duration::MAX;
            for _ in 0..3 {
                let (mut one, q) = (s.connect(Some("test")).await, q.clone());
                let began = Instant::now();
                let said = tokio::spawn(async move { one.run(&q).await }).await.unwrap();
                assert!(!failed(&said), "{what}: {said}");
                least = least.min(began.elapsed());
            }
            took.push(least);
        }
        println!("{what}, 10,000 times: {:.0?} with a short text, {:.0?} with one of 40 KB", took[0], took[1]);
        if took[1] > took[0] * 2 + Duration::from_millis(100) {
            wrong.push(format!("{what}: {:.0?}, and {:.0?} with a text of 40 KB", took[0], took[1]));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// While nothing may be written nothing is, whatever the way, and what only reads goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2_nothing_is_written_while_it_may_not() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, n INT, KEY n (n)); INSERT INTO t (n) VALUES (1), (2), (3); CREATE TABLE u (id INT PRIMARY KEY, n INT) PARTITION BY RANGE (id) (PARTITION a VALUES LESS THAN (10), PARTITION b VALUES LESS THAN (20)); INSERT INTO u VALUES (1, 1), (11, 1);
        CREATE TABLE v (id INT); CREATE VIEW w AS SELECT * FROM t; CREATE ROLE other; CREATE ROLE r").await;
    c.run("CREATE PROCEDURE p() BEGIN INSERT INTO t (n) VALUES (9); END").await;
    c.run("CREATE PROCEDURE q() BEGIN DECLARE CONTINUE HANDLER FOR SQLEXCEPTION BEGIN END; INSERT INTO t (n) VALUES (9); CREATE TABLE made (a INT); TRUNCATE v; END").await;
    c.run("CREATE FUNCTION f() RETURNS INT BEGIN INSERT INTO t (n) VALUES (9); RETURN 1; END").await;
    let mut open = s.connect(Some("test")).await;
    all(&mut open, "BEGIN; INSERT INTO t (n) VALUES (100)").await;
    let mut begun = s.connect(Some("test")).await;
    all(&mut begun, "BEGIN; SELECT * FROM t").await;
    let state = async |c: &mut Client| {
        let mut all = Vec::new();
        for q in ["SELECT id, n FROM t ORDER BY id", "SELECT * FROM u ORDER BY id", "SELECT * FROM v", "SELECT table_name, table_comment, engine FROM information_schema.tables WHERE table_schema = 'test' ORDER BY 1", "SELECT routine_name FROM information_schema.routines WHERE routine_schema = 'test' ORDER BY 1", "SELECT event_name FROM information_schema.events", "SELECT trigger_name FROM information_schema.triggers", "SHOW CREATE TABLE t", "SHOW CREATE TABLE u", "SHOW DATABASES", "SELECT user, host FROM mysql.user ORDER BY 1", "SHOW GRANTS FOR other", "SHOW CREATE VIEW w", "SELECT schema_name, default_character_set_name FROM information_schema.schemata ORDER BY 1"] {
            all.push(format!("{q}: {}", c.run(q).await));
        }
        all
    };
    let before = state(&mut c).await;
    s.engine.may_write(false);
    let mut wrong = Vec::new();
    for q in ["INSERT INTO t (n) VALUES (4)", "INSERT IGNORE INTO t (id, n) VALUES (1, 4), (50, 1)", "INSERT INTO t (n) SELECT n FROM t", "REPLACE INTO t VALUES (1, 7)", "INSERT INTO t VALUES (1, 1) ON DUPLICATE KEY UPDATE n = 5", "UPDATE t SET n = 9", "UPDATE t, u SET t.n = 9, u.n = 9 WHERE t.id = u.id", "UPDATE w SET n = 8", "DELETE FROM t WHERE id = 1", "DELETE t, u FROM t JOIN u ON t.id = u.id", "TRUNCATE TABLE t", "CALL p()", "CALL q()", "SELECT f()", "DO f()", "SET @a = f()", "DELETE FROM w WHERE id = 1",
        "CREATE TABLE x (a INT)", "CREATE TABLE x AS SELECT * FROM t", "CREATE TABLE x LIKE t", "DROP TABLE v", "ALTER TABLE t ADD c INT", "ALTER TABLE t COMMENT = 'x'", "ALTER TABLE t AUTO_INCREMENT = 1000", "ALTER TABLE u TRUNCATE PARTITION a", "ALTER TABLE u DROP PARTITION b", "ALTER TABLE u REBUILD PARTITION a", "ALTER TABLE u ADD PARTITION (PARTITION c VALUES LESS THAN (30))", "CREATE INDEX i ON t (n, id)", "DROP INDEX n ON t", "RENAME TABLE v TO y", "CREATE VIEW z AS SELECT 1", "ALTER VIEW w AS SELECT 1", "DROP VIEW w", "CREATE DATABASE other", "ALTER DATABASE test CHARACTER SET latin1", "DROP DATABASE test",
        "CREATE PROCEDURE n() SELECT 1", "DROP PROCEDURE p", "ALTER PROCEDURE p COMMENT 'x'", "CREATE TRIGGER g BEFORE INSERT ON t FOR EACH ROW SET NEW.n = 1", "CREATE EVENT e ON SCHEDULE EVERY 1 SECOND DO INSERT INTO t (n) VALUES (1)", "CREATE ROLE more", "CREATE USER more", "DROP USER other", "GRANT SELECT ON test.* TO other", "REVOKE ALL PRIVILEGES, GRANT OPTION FROM other", "ALTER USER other ACCOUNT LOCK", "RENAME USER other TO another", "SET PASSWORD FOR other = 'aB3$aB3$aB3$2'", "GRANT r TO other", "SET DEFAULT ROLE ALL TO other", "PREPARE s FROM 'DELETE FROM t'; EXECUTE s", "OPTIMIZE TABLE t", "ANALYZE TABLE t", "ALTER TABLE t ENGINE = InnoDB", "ALTER TABLE t FORCE",
        "BEGIN; DELETE FROM t; COMMIT", "SET autocommit = 0; DELETE FROM t; COMMIT; SET autocommit = 1", "CREATE TEMPORARY TABLE tt (a INT); INSERT INTO tt VALUES (1); INSERT INTO t (n) SELECT a FROM tt; DROP TEMPORARY TABLE tt", "CREATE TEMPORARY TABLE tt (a INT); BEGIN; INSERT INTO tt VALUES (1); DELETE FROM t; COMMIT; DROP TEMPORARY TABLE tt", "LOCK TABLES t WRITE; DELETE FROM t; UNLOCK TABLES"] {
        let mut one = s.connect(Some("test")).await;
        all(&mut one, "SET lock_wait_timeout = 1, innodb_lock_wait_timeout = 1").await;
        let said = one.run(q).await;
        one.run("ROLLBACK").await;
        let now = state(&mut c).await;
        let differ: Vec<_> = before.iter().zip(&now).filter(|(a, b)| a != b).collect();
        println!("{} {}: {}", if differ.is_empty() { "nothing" } else { "WRITTEN" }, q.chars().take(110).collect::<String>(), said.replace('\n', " / ").chars().take(130).collect::<String>());
        if !differ.is_empty() {
            wrong.push(format!("{q}: {said}: {differ:?}"));
            break;
        }
    }
    println!("reads: {:?}", c.run("SELECT COUNT(*) FROM t; CREATE TEMPORARY TABLE tt (a INT); INSERT INTO tt VALUES (1), (2); UPDATE tt SET a = 3; SELECT * FROM tt; SET @a = 1; SELECT n FROM t WHERE id = 1 FOR UPDATE").await);
    let said = open.run("INSERT INTO t (n) VALUES (101); COMMIT").await;
    println!("begun and written before: {said:?}");
    if failed(&said) { wrong.push(format!("one that had written: {said}")); }
    let said = begun.run("INSERT INTO t (n) VALUES (102)").await;
    println!("begun and only read: {said:?}");
    if !said.starts_with("1290") { wrong.push(format!("one that had only read: {said}")); }
    // What went into a temporary table opens no way to the others.
    let mut one = s.connect(Some("test")).await;
    let said = one.run("CREATE TEMPORARY TABLE tt (a INT); BEGIN; INSERT INTO tt VALUES (1); INSERT INTO t (n) VALUES (77); COMMIT").await;
    println!("begun, and written to a temporary table: {said:?}");
    if !said.contains("1290") {
        wrong.push(format!("a transaction that wrote to a temporary table: {said}"));
        c.run("DELETE FROM t WHERE n = 77").await;
    }
    s.engine.may_write(true);
    let said = c.run("INSERT INTO t (n) VALUES (5); SELECT COUNT(*) FROM t WHERE n <> 77").await;
    if !said.ends_with("\n6") { wrong.push(format!("open again: {said}")); }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The first rows in an order are the right ones however little memory there is, with equal ones among them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e3_the_first_rows_when_memory_is_short() {
    let n = Node::start().await;
    let mut c = n.connect(Some("test")).await.0;
    let mut wrong = Vec::new();
    let mut asked = 0;
    let mut plain = Vec::new();
    for held in [false, true] {
        // (All but some MB of it.)
        let holders = if held { Some(n.held().await) } else { None };
        for (k, order) in ["n * 7919 % 3001", "n * 7919 % 3001 DESC", "n % 50, n", "n % 50 DESC, n * 13 % 3001", "n DESC", "n", "LEFT(b, 1), n", "LEFT(b, 1) DESC, n DESC", "IF(n % 3, NULL, n), n", "IF(n % 3, NULL, n) DESC, n", "n % 7"].into_iter().enumerate() {
            for (l, limit) in ["1", "2", "30, 40", "200", "300", "900, 100", "2990, 50", "1400"].into_iter().enumerate() {
                // Of equal ones any may come: what they are ordered by is the same.
                let what = if order == "n % 7" { "n % 7" } else { "n" };
                let q = format!("SELECT {what}, LENGTH(b) FROM b ORDER BY {order} LIMIT {limit}");
                let said = c.run(&q).await;
                asked += 1;
                if !held {
                    // Beside a sort of numbers alone, which fits.
                    let small = c.run(&format!("SELECT {what}, 8000 FROM (SELECT n, LEFT(b, 1) AS b FROM b) x ORDER BY {order} LIMIT {limit}")).await;
                    if said != small { wrong.push(format!("{q}: {} rows, not as of short rows", said.lines().count())); }
                    plain.push(said);
                } else if said != plain[k * 8 + l] {
                    wrong.push(format!("{q}, with little memory: {} rows, {:?}", said.lines().count(), said.chars().take(100).collect::<String>()));
                }
            }
        }
        if let Some(h) = holders { h.go().await; }
    }
    println!("{asked} asked");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A function that only reads begins again with the statement around it, whatever it handles; and nothing that another
/// one did is there twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e4_functions_begin_again() {
    let n = Node::start().await;
    let mut c = n.connect(Some("test")).await.0;
    all(&mut c, "CREATE TABLE seen (n INT)").await;
    for f in [
        "CREATE FUNCTION handles(x INT) RETURNS BIGINT READS SQL DATA BEGIN DECLARE v BIGINT DEFAULT -5; DECLARE CONTINUE HANDLER FOR SQLEXCEPTION SET v = -1; SELECT LENGTH(REPEAT('x', IF(x = 2900, 40000000, 1))) INTO v; RETURN v; END",
        "CREATE FUNCTION assigns(x INT) RETURNS BIGINT READS SQL DATA BEGIN SET @calls = @calls + 1; RETURN LENGTH(REPEAT('x', IF(x = 2900, 40000000, 1))); END",
        "CREATE FUNCTION writes(x INT) RETURNS BIGINT MODIFIES SQL DATA BEGIN INSERT INTO seen VALUES (x); RETURN LENGTH(REPEAT('x', IF(x = 2900, 40000000, 1))); END",
        "CREATE FUNCTION calls(x INT) RETURNS BIGINT READS SQL DATA RETURN handles(x) + 0",
    ] {
        assert_eq!(c.run(f).await, "ok 0");
    }
    let mut wrong = Vec::new();
    for (what, q, after, right) in [
        ("one with a handler", "SELECT SUM(handles(n)) FROM s", "SELECT 1", "40002999|1"), ("one in another", "SELECT SUM(calls(n)) FROM s", "SELECT 1", "40002999|1"),
        ("one that assigns", "SELECT SUM(assigns(n)) FROM s", "SELECT @calls", "40002999|3000"), ("one that writes", "SELECT SUM(writes(n)) FROM s", "SELECT COUNT(*) FROM seen", "40002999|3000"),
        ("an assignment", "SELECT SUM(l) FROM (SELECT LENGTH(REPEAT('x', IF(n = 2900, 40000000, 1))) AS l, @calls := @calls + 1 FROM s) x", "SELECT @calls", "40002999|3000"), ("a variable that is read", "SELECT SUM(LENGTH(REPEAT('x', IF(n = 2900, 40000000, 1)))) + @calls FROM s", "SELECT @calls", "40002999|0"),
        ("SELECT INTO", "SELECT SUM(LENGTH(REPEAT('x', IF(n = 2900, 40000000, 1)))) INTO @r FROM s", "SELECT @r", "ok 1|40002999"), ("SET", "SET @r = (SELECT SUM(LENGTH(REPEAT('x', IF(n = 2900, 40000000, 1)))) FROM s)", "SELECT @r", "ok 0|40002999"),
    ] {
        let (mut one, id) = n.connect(Some("test")).await;
        all(&mut one, "TRUNCATE seen; SET @calls = 0").await;
        let holders = n.held().await;
        let sql = q.to_string();
        let j = tokio::spawn(async move { let said = one.run(&sql).await; (one, said) });
        let waited = n.waits(id).await;
        holders.go().await;
        let (mut one, said) = j.await.unwrap();
        let then = one.run(after).await;
        println!("{what}: waited {waited}: {said:?}, then {then:?}");
        // One that can't begin again waits where it is, and may be refused: but nothing may be half there.
        if format!("{said}|{then}") != right {
            wrong.push(format!("{what}: {said}, then {then}, not {right}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Workers empty a queue that others fill, and each job is done once; and asking an empty one is cheap, however many
/// jobs it has behind it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e5_a_queue_at_work() {
    let mut wrong = Vec::new();
    for (keys, key) in [("state", ", KEY s (state)"), ("state and time", ", KEY s (state, run_at)"), ("no key", "")] {
        for how in ["FOR UPDATE SKIP LOCKED", "FOR UPDATE"] {
            let s = std::sync::Arc::new(Server::start().await);
            let mut c = s.connect(Some("test")).await;
            all(&mut c, &format!("CREATE TABLE j (id INT AUTO_INCREMENT PRIMARY KEY, state VARCHAR(10) NOT NULL DEFAULT 'new', run_at INT NOT NULL DEFAULT 0, done_by INT, times INT NOT NULL DEFAULT 0{key}); CREATE TABLE did (job INT, KEY (job)); SET cte_max_recursion_depth = 100000;
                INSERT INTO j (state, run_at) WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 5000) SELECT 'done', n FROM q; INSERT INTO j (run_at) WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 600) SELECT n FROM q; ANALYZE TABLE j")).await;
            let began = Instant::now();
            let mut workers = tokio::task::JoinSet::new();
            for w in 0..4 {
                let s = s.clone();
                workers.spawn(async move {
                    let mut c = s.connect(Some("test")).await;
                    let (mut done, mut empty, mut again) = (0, 0, 0);
                    while empty < 30 {
                        c.run("BEGIN").await;
                        let got = c.run(&format!("SELECT id FROM j WHERE state = 'new' ORDER BY id LIMIT 1 {how}")).await;
                        let ok = match got.parse::<u32>() {
                            Ok(id) => {
                                empty = 0;
                                let said = c.run(&format!("UPDATE j SET state = 'done', done_by = {w}, times = times + 1 WHERE id = {id}; INSERT INTO did VALUES ({id}); COMMIT")).await;
                                done += !failed(&said) as u32;
                                !failed(&said)
                            }
                            Err(_) if got.is_empty() => { empty += 1; tokio::time::sleep(Duration::from_millis(5)).await; false }
                            Err(_) => { assert!(got.starts_with("1213"), "{got}"); false }
                        };
                        if !ok { again += 1; c.run("ROLLBACK").await; }
                    }
                    (done, again)
                });
            }
            let mut fills = s.connect(Some("test")).await;
            let mut longest = Duration::ZERO;
            for k in 0..200 {
                let at = Instant::now();
                let said = fills.run(&format!("INSERT INTO j (run_at) VALUES ({k})")).await;
                assert!(!failed(&said) || said.starts_with("1213"), "{said}");
                longest = longest.max(at.elapsed());
            }
            let each = workers.join_all().await;
            let took = began.elapsed();
            let left = c.run("SELECT COUNT(*) FROM j WHERE state = 'new'").await;
            let twice = c.run("SELECT COUNT(*) FROM j WHERE times > 1").await;
            let sums = c.run("SELECT (SELECT COUNT(*) FROM did), (SELECT COUNT(DISTINCT job) FROM did), (SELECT SUM(times) FROM j)").await;
            // Nothing is left: how long an answer of nothing takes, beside one of a table that is empty.
            let mut ask = async |q: &str| {
                let at = Instant::now();
                for _ in 0..200 { assert!(!failed(&c.run(q).await)); }
                at.elapsed() / 200
            };
            let (idle, plain) = (ask(&format!("SELECT id FROM j WHERE state = 'new' ORDER BY id LIMIT 1 {how}")).await, ask("SELECT 1").await);
            let total: u32 = each.iter().map(|e| e.0).sum();
            println!("key: {keys}, {how}: {total} jobs in {took:.1?} by {each:?}; left {left}, twice {twice}, {sums}; the longest INSERT {longest:.0?}; an empty queue answers in {idle:.0?} (SELECT 1: {plain:.0?})");
            if left != "0" || twice != "0" || sums != format!("{total}|{total}|{total}") {
                wrong.push(format!("key: {keys}, {how}: left {left}, twice {twice}, {sums}, {total} done"));
            }
            if !key.is_empty() && idle > Duration::from_millis(5) {
                wrong.push(format!("key: {keys}, {how}: an empty queue answers in {idle:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A queue as it is after some weeks: the finished jobs come first, and those that wait are the last. (What 8.4.13
/// locks there, by performance_schema.data_locks.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e6_the_next_job_behind_the_finished_ones() {
    let mut wrong = Vec::new();
    for (waiting, selects, updates) in [(0, 0, 0), (10, 10, 10), (150, 150, 150), (600, 600, 600), (3_000, 20_001, 3_000)] {
        let s = Server::start().await;
        let mut c = s.connect(Some("test")).await;
        all(&mut c, &format!("CREATE TABLE j (id INT AUTO_INCREMENT PRIMARY KEY, state VARCHAR(10) NOT NULL DEFAULT 'new', run_at INT NOT NULL DEFAULT 0, KEY s (state, run_at)); SET cte_max_recursion_depth = 100000;
            INSERT INTO j (state, run_at) WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 20000) SELECT 'done', n FROM q")).await;
        if waiting > 0 {
            all(&mut c, &format!("INSERT INTO j (run_at) WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < {waiting}) SELECT n FROM q")).await;
        }
        all(&mut c, "ANALYZE TABLE j").await;
        for (q, theirs) in [("SELECT id FROM j WHERE state = 'new' ORDER BY id LIMIT 1 FOR UPDATE SKIP LOCKED", selects), ("UPDATE j SET run_at = -1 WHERE state = 'new' ORDER BY id LIMIT 1", updates)] {
            all(&mut c, "BEGIN").await;
            let at = Instant::now();
            let said = c.run(q).await;
            let took = at.elapsed();
            let mut other = s.connect(Some("test")).await;
            let free = other.run("SELECT id FROM j USE INDEX () WHERE id > 0 ORDER BY id FOR UPDATE SKIP LOCKED").await.lines().count();
            all(&mut c, "ROLLBACK").await;
            let locked = 20_000 + waiting - free;
            println!("{waiting} wait behind 20,000: {locked} are locked (8.4.13: {theirs}) in {took:.1?}: {q}: {said:?}");
            if locked > theirs * 2 + 20 {
                wrong.push(format!("{waiting} wait: {locked} locked, not {theirs}, in {took:.1?}: {q}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// As in rolld: an engine opens only where the allocator counts.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);
