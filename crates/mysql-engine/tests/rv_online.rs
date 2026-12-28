//! Review rv-engine, second look: ALTER TABLE beside writers. Each test that fails is a finding.
//! They take a quarter of an hour in debug: `cargo test --release -p mysql-engine --test rv_online`
#![cfg(not(debug_assertions))]

mod support;


use futures::StreamExt;
use futures::stream::BoxStream;
use kv_store::{KeyRange, ScanOptions, Span, Store, StoreOptions, TxOptions};
use mysql_engine::{Access, ClientOptions, Engine, Login, Options, Work, WorkOptions};
use object_store::path::Path;
use object_store::{CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore, PutMultipartOptions, PutOptions, PutPayload, PutResult};
use pg_storage::{Objects, StorageConfig};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering::SeqCst};
use std::time::{Duration, Instant};
use support::{Client, Server};
use tenant_log::{Log, LogConfig};

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

const TENANT: &str = "mysql/my-test";

fn failed(said: &str) -> bool {
    said.lines().any(|l| l.split(' ').next().is_some_and(|w| w.len() == 4 && w.parse::<u32>().is_ok()))
}

async fn all(c: &mut Client, sql: &str) {
    for s in sql.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        let said = c.run(s).await;
        assert!(!failed(&said), "{s}: {said}");
    }
}

/// The tables and indexes that have rows in the store, and no definition: `(table, index, rows)`.
async fn nobodys(db: &kv_store::Db) -> Vec<(u32, u32, u64)> {
    let tx = db.begin(TxOptions::default()).unwrap();
    let mut known = BTreeSet::new();
    let mut scan = tx.scan(KeyRange::from(Span::prefix(vec![2])), ScanOptions::default()).unwrap();
    loop {
        let b = scan.next_batch().await.unwrap();
        if b.is_empty() {
            break;
        }
        for (_, v) in b.iter() {
            let j: serde_json::Value = serde_json::from_slice(v).unwrap();
            let t = j.get("Table").or_else(|| j.get("table")).unwrap_or(&j);
            let (Some(id), Some(indexes)) = (t["id"].as_u64(), t["indexes"].as_array()) else { continue };
            known.extend(indexes.iter().map(|i| (id as u32, i["id"].as_u64().unwrap() as u32)));
        }
    }
    assert!(!known.is_empty(), "no table was read from the catalog: this looks at nothing");
    let mut out: Vec<(u32, u32, u64)> = Vec::new();
    let mut scan = tx.scan(KeyRange::from(Span::prefix(vec![16])), ScanOptions { keys_only: true, ..ScanOptions::default() }).unwrap();
    loop {
        let b = scan.next_batch().await.unwrap();
        if b.is_empty() {
            break;
        }
        for (k, _) in b.iter() {
            let id = |at: usize| u32::from_be_bytes(k[at..at + 4].try_into().unwrap());
            let its = (id(1), id(5));
            match out.last_mut() {
                Some(l) if (l.0, l.1) == its => l.2 += 1,
                _ => out.push((its.0, its.1, 1)),
            }
        }
    }
    out.retain(|(t, i, _)| !known.contains(&(*t, *i)));
    out
}

/// The same of a server, which ends for it.
async fn left(s: Server) -> Vec<(u32, u32, u64)> {
    s.engine.close().await.unwrap();
    let db = s.store.open(TENANT).await.unwrap();
    let out = nobodys(&db).await;
    drop(db);
    out
}

struct Dice(u64);

impl Dice {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0 * 48_271 % 2_147_483_647;
        self.0 % n
    }
}

const COLUMNS: &str = "id INT NOT NULL, a BIGINT, b VARCHAR(40), u INT NOT NULL, d DECIMAL(12,3), p INT, x TEXT";
const ROWS: u64 = 12_000;

/// `t` is altered and `s` isn't: whoever writes to one does the same to the other in the same transaction.
async fn twins(c: &mut Client) {
    all(c, &format!(
        "CREATE TABLE p (id INT PRIMARY KEY); CREATE TABLE src (n INT);
         CREATE TABLE t ({COLUMNS}, PRIMARY KEY (id), UNIQUE KEY u (u), KEY b (b), KEY p (p), CONSTRAINT tp FOREIGN KEY (p) REFERENCES p (id) ON DELETE SET NULL ON UPDATE CASCADE);
         CREATE TABLE s ({COLUMNS}, PRIMARY KEY (id), UNIQUE KEY u (u), KEY p (p), CONSTRAINT sp FOREIGN KEY (p) REFERENCES p (id) ON DELETE SET NULL ON UPDATE CASCADE);
         SET cte_max_recursion_depth = 100000;
         INSERT INTO p WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 400) SELECT n FROM q;
         INSERT INTO s WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < {ROWS}) SELECT n, n * 3, CONCAT('Row ', n % 500), n, n / 7, n % 400 + 1, REPEAT(CHAR(65 + n % 26), n % 50) FROM q;
         INSERT INTO t SELECT * FROM s"
    )).await;
    // (One statement.)
    let said = c.run("CREATE TRIGGER both_of_them AFTER INSERT ON src FOR EACH ROW BEGIN INSERT INTO t (id, a, b, u) VALUES (NEW.n, 1, 'trigger', NEW.n); INSERT INTO s (id, a, b, u) VALUES (NEW.n, 1, 'trigger', NEW.n); UPDATE t SET a = a + NEW.n WHERE id < 20; UPDATE s SET a = a + NEW.n WHERE id < 20; END").await;
    assert!(!failed(&said), "{said}");
}

/// What a writer does in one transaction: to `t` and to `s`.
fn change(d: &mut Dice, new: u64) -> Vec<String> {
    let id = d.below(ROWS + 200) + 1;
    let both = |sql: String| vec![sql.replace("@@", "t"), sql.replace("@@", "s")];
    match d.below(17) {
        0 => both(format!("INSERT INTO @@ (id, a, b, u, d, p, x) VALUES ({new}, {new}, 'New', {new}, 1.5, {}, 'n')", id % 400 + 1)),
        1 => both(format!("UPDATE @@ SET a = {new}, b = 'changed', d = d + 1 WHERE id = {id}")),
        2 => both(format!("DELETE FROM @@ WHERE id = {id}")),
        3 => both(format!("UPDATE @@ SET id = {new} WHERE id = {id}")),
        4 => both(format!("UPDATE @@ SET u = -{new} WHERE id = {id}")),
        5 => both(format!("REPLACE INTO @@ (id, a, b, u, d, p, x) VALUES ({id}, 7, 'replaced', {id}, 2, NULL, 'r')")),
        6 => both(format!("INSERT INTO @@ (id, a, b, u) VALUES ({id}, 8, 'twice', -{new}) ON DUPLICATE KEY UPDATE a = a + 1, x = CONCAT(COALESCE(x, ''), 'd')")),
        7 => both(format!("INSERT IGNORE INTO @@ (id, a, b, u) VALUES ({id}, 9, 'ignored', {id}), ({new}, 9, 'ignored', {new})")),
        8 => vec![format!("DELETE FROM p WHERE id = {}", id % 400 + 1)],
        9 => vec![format!("UPDATE p SET id = {new} WHERE id = {}", id % 400 + 1)],
        10 => vec![format!("INSERT INTO src VALUES ({new})")],
        11 => both(format!("UPDATE @@ JOIN p ON p.id = @@.p SET @@.a = @@.a + p.id, @@.x = 'joined' WHERE @@.id BETWEEN {id} AND {}", id + 10)),
        12 => both(format!("UPDATE @@ SET b = UPPER(b), p = NULL WHERE id BETWEEN {id} AND {}", id + 30)),
        // Undone in the middle, and then something else.
        13 => {
            let mut out = vec!["SAVEPOINT here".to_string()];
            out.extend(both(format!("UPDATE @@ SET a = -1, u = u + 100000000 WHERE id BETWEEN {id} AND {}", id + 5)));
            out.push("ROLLBACK TO here".into());
            out.extend(both(format!("UPDATE @@ SET d = 3.333 WHERE id = {id}")));
            out
        }
        // Two rows change their unique values.
        14 => both(format!("UPDATE @@ SET u = -u WHERE id IN ({id}, {})", id + 1)),
        15 => vec![format!("UPDATE t SET a = 0 WHERE id = {id}"), "ROLLBACK".into()],
        // (Locked: at READ COMMITTED somebody may change them between the one and the other.)
        _ => both(format!("INSERT INTO @@ (id, a, b, u, d) SELECT id + {new}, a, b, u + {new}, d FROM s WHERE id BETWEEN {id} AND {} FOR SHARE", id + 3)),
    }
}

struct Writers {
    stop: Arc<AtomicBool>,
    done: Arc<AtomicU64>,
    all: Vec<tokio::task::JoinHandle<Duration>>,
}

async fn writers(s: &Server, n: u64, seed: u64) -> Writers {
    let (stop, done) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
    let mut tasks = Vec::new();
    for w in 0..n {
        let (mut c, stop, done) = (s.connect(Some("test")).await, stop.clone(), done.clone());
        tasks.push(tokio::spawn(async move {
            c.run("SET innodb_lock_wait_timeout = 5").await;
            if w % 2 == 1 {
                c.run("SET SESSION TRANSACTION ISOLATION LEVEL READ COMMITTED").await;
            }
            let mut d = Dice(seed * 7919 + w * 104_729 + 1);
            let mut slowest = Duration::ZERO;
            for turn in 1.. {
                if stop.load(SeqCst) {
                    break;
                }
                let new = 1_000_000 * (w + 1) + turn * 20;
                let began = Instant::now();
                c.run("BEGIN").await;
                let mut end = "COMMIT";
                for sql in change(&mut d, new) {
                    let said = c.run(&sql).await;
                    if failed(&said) {
                        let code = &said[..4];
                        assert!(["1062", "1213", "1205", "1452", "1451"].contains(&code), "{sql}: {said}");
                        end = "ROLLBACK";
                        break;
                    }
                }
                let said = c.run(end).await;
                assert!(!failed(&said), "{end}: {said}");
                slowest = slowest.max(began.elapsed());
                done.fetch_add(1, SeqCst);
            }
            slowest
        }));
    }
    Writers { stop, done, all: tasks }
}

impl Writers {
    async fn stop(self) -> Duration {
        self.stop.store(true, SeqCst);
        let mut slowest = Duration::ZERO;
        for w in self.all {
            slowest = slowest.max(w.await.unwrap());
        }
        slowest
    }
}

/// While nobody writes: `t` has the rows that `s` has, by its key and by each index's entries alone.
async fn compare(c: &mut Client, indexes: &[(&str, &str)]) -> String {
    // (A writer that has one of them and wants the other makes it a circle, as it may.)
    let (began, mut refused) = (Instant::now(), 0);
    loop {
        let said = c.run("LOCK TABLES t READ, s READ").await;
        if !failed(&said) {
            eprintln!("   LOCK TABLES took {:?}, refused {refused} times", began.elapsed());
            break;
        }
        refused += 1;
        assert!(said.starts_with("1213 "), "{said}");
    }
    let mut wrong = String::new();
    let lines = |t: &str| t.lines().map(String::from).collect::<BTreeSet<_>>();
    let shown = "id, a, b, u, d + 0.000, p, x";
    let (ours, theirs) = (c.run(&format!("SELECT {shown} FROM t USE INDEX ()")).await, c.run(&format!("SELECT {shown} FROM s USE INDEX ()")).await);
    if ours.lines().count() != theirs.lines().count() || lines(&ours) != lines(&theirs) {
        let (a, b) = (lines(&ours), lines(&theirs));
        wrong += &format!("rows: only in t {:?}, only in s {:?}\n", a.difference(&b).take(5).collect::<Vec<_>>(), b.difference(&a).take(5).collect::<Vec<_>>());
    }
    for (index, columns) in indexes {
        let by = c.run(&format!("SELECT id, {columns} FROM t FORCE INDEX ({index})")).await;
        let table = c.run(&format!("SELECT id, {columns} FROM t USE INDEX ()")).await;
        if by.lines().count() != table.lines().count() || lines(&by) != lines(&table) {
            let (a, b) = (lines(&by), lines(&table));
            wrong += &format!("{index}: {} entries of {} rows; only in the index {:?}, only in the table {:?}\n", by.lines().count(), table.lines().count(), a.difference(&b).take(5).collect::<Vec<_>>(), b.difference(&a).take(5).collect::<Vec<_>>());
        }
    }
    all(c, "UNLOCK TABLES").await;
    wrong
}

/// Every kind of ALTER beside every kind of writer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn o1_rows_and_entries_are_those_of_a_table_that_was_never_altered() {
    let mut wrong = Vec::new();
    for seed in 1..=std::env::var("RV_SEEDS").ok().and_then(|s| s.parse().ok()).unwrap_or(2u64) {
        let s = Server::start().await;
        let mut c = s.connect(Some("test")).await;
        let began = Instant::now();
        twins(&mut c).await;
        eprintln!("the tables took {:?}", began.elapsed());
        let w = writers(&s, 6, seed).await;
        let mut other = s.connect(Some("test")).await;
        let mut indexes = vec![("u", "u"), ("b", "b"), ("p", "p")];
        for (sql, add, gone) in [
            ("ALTER TABLE t ADD KEY ka (a, b(3)), LOCK=NONE", vec![("ka", "a")], ""),
            ("ALTER TABLE t ADD UNIQUE KEY u2 (u, a)", vec![("u2", "u, a")], ""),
            ("ALTER TABLE t ADD KEY kf ((LOWER(b))), ADD KEY kd (d DESC)", vec![("kd", "d")], ""),
            ("ALTER TABLE t MODIFY a DECIMAL(30, 0), ADD COLUMN g BIGINT AS (u * 2) STORED, ADD UNIQUE KEY kg (g)", vec![("kg", "g")], ""),
            ("ALTER TABLE t DROP KEY b, DROP PRIMARY KEY, ADD PRIMARY KEY (u, id), ADD UNIQUE KEY kid (id)", vec![("kid", "id")], "b"),
            ("ALTER TABLE t MODIFY b VARCHAR(60) COLLATE utf8mb4_bin, ADD COLUMN n INT NOT NULL DEFAULT 5 FIRST", vec![], ""),
            ("ALTER TABLE t DROP PRIMARY KEY, DROP KEY u, ADD UNIQUE KEY u (u)", vec![], ""),
            ("ALTER TABLE t ADD PRIMARY KEY (id)", vec![], ""),
        ] {
            let before = w.done.load(SeqCst);
            let began = Instant::now();
            let mut circles = 0;
            let said = loop {
                let tried = Instant::now();
                let said = {
                    let mut run = std::pin::pin!(c.run(sql));
                    loop {
                        match tokio::time::timeout(Duration::from_secs(10), &mut run).await {
                            Ok(said) => break said,
                            // Who waits for whom, as anybody could ask.
                            Err(_) => println!("   {:?} so far, {} transactions meanwhile:\n{}", tried.elapsed(), w.done.load(SeqCst) - before, other.run("SELECT OBJECT_NAME, LOCK_TYPE, LOCK_STATUS, OWNER_THREAD_ID FROM performance_schema.metadata_locks; SHOW FULL PROCESSLIST").await),
                        }
                    }
                };
                if !said.starts_with("1213 ") || circles == 20 {
                    break said;
                }
                println!("   {said} after {:?}", tried.elapsed());
                circles += 1;
            };
            let took = began.elapsed();
            let meanwhile = w.done.load(SeqCst) - before;
            if failed(&said) {
                wrong.push(format!("seed {seed}: {sql}: {said}"));
                break;
            }
            indexes.retain(|(n, _)| *n != gone);
            indexes.extend(add);
            let began = Instant::now();
            let diff = compare(&mut c, &indexes.iter().filter(|(n, _)| !(sql.contains("DROP PRIMARY") && *n == "PRIMARY")).cloned().collect::<Vec<_>>()).await;
            println!("seed {seed}, {meanwhile} transactions in {took:?}, {circles} circles: {sql}\n   {said} {diff}");
            eprintln!("   comparing took {:?}", began.elapsed());
            if !diff.is_empty() {
                wrong.push(format!("seed {seed}: {sql}:\n{diff}"));
                break;
            }
        }
        println!("the slowest transaction: {:?}", w.stop().await);
        drop((c, other));
        let left = left(s).await;
        if !left.is_empty() {
            wrong.push(format!("seed {seed}: rows that are nobody's (table, index, rows): {left:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// NULLs become numbers, another one each time the row is looked at.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn o2_nulls_that_get_numbers() {
    let mut wrong = Vec::new();
    for (sql, count) in [("ALTER TABLE t MODIFY n INT NOT NULL AUTO_INCREMENT", "n"), ("ALTER TABLE t MODIFY n INT NOT NULL AUTO_INCREMENT, DROP PRIMARY KEY, ADD PRIMARY KEY (n)", "PRIMARY")] {
        let s = Server::start().await;
        let mut c = s.connect(Some("test")).await;
        all(&mut c, "CREATE TABLE t (id INT PRIMARY KEY, n INT, v INT, KEY n (n), KEY id (id)); SET cte_max_recursion_depth = 100000; INSERT INTO t WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 20000) SELECT n, NULL, 0 FROM q").await;
        let stop = Arc::new(AtomicBool::new(false));
        let mut writers = Vec::new();
        for w in 0..4u64 {
            let (mut c, stop) = (s.connect(Some("test")).await, stop.clone());
            writers.push(tokio::spawn(async move {
                let (mut d, mut n) = (Dice(w * 31 + 5), 0);
                while !stop.load(SeqCst) {
                    let said = c.run(&format!("UPDATE t SET v = v + 1 WHERE id = {}", d.below(20_000) + 1)).await;
                    assert!(!failed(&said), "{said}");
                    n += 1;
                }
                n
            }));
        }
        let said = c.run(sql).await;
        stop.store(true, SeqCst);
        let mut changes = 0;
        for w in writers {
            changes += w.await.unwrap();
        }
        let seen = [c.run("SELECT COUNT(*) FROM t FORCE INDEX (id)").await, c.run(&format!("SELECT COUNT(*) FROM t FORCE INDEX ({count})")).await, c.run("SELECT COUNT(DISTINCT id), COUNT(DISTINCT n) FROM t FORCE INDEX (PRIMARY)").await];
        println!("{sql}: {said}; {changes} changes; counted by id, by {count}, and distinct: {seen:?}; {}", c.run("CHECK TABLE t").await);
        if said != "ok 20000" || seen != ["20000", "20000", "20000|20000"] {
            wrong.push(format!("{sql}: {said}: 20,000 rows are {seen:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Definitions that change at once: one after the other, and nothing of theirs is left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn o3_two_definitions_at_once() {
    let mut wrong = Vec::new();
    for (n, pair) in [
        ("ALTER TABLE t ADD KEY k1 (a)", "ALTER TABLE t ADD KEY k2 (d)"),
        ("ALTER TABLE t ADD KEY k1 (a)", "ALTER TABLE t MODIFY a DECIMAL(20, 0)"),
        ("ALTER TABLE t MODIFY a DECIMAL(20, 0)", "TRUNCATE TABLE t"),
        ("ALTER TABLE t MODIFY a DECIMAL(20, 0)", "DROP TABLE t"),
        ("ALTER TABLE t ADD KEY k1 (a)", "DROP TABLE t"),
        ("ALTER TABLE t MODIFY a DECIMAL(20, 0)", "RENAME TABLE t TO t2"),
        ("ALTER TABLE t ADD KEY k1 (a)", "RENAME TABLE p TO p2"),
        ("ALTER TABLE t MODIFY a DECIMAL(20, 0)", "DROP DATABASE test"),
        ("ALTER TABLE t MODIFY a DECIMAL(20, 0)", "CREATE TRIGGER late BEFORE UPDATE ON t FOR EACH ROW SET NEW.x = 'late'"),
        ("ALTER TABLE t MODIFY a DECIMAL(20, 0)", "CREATE TABLE late (id INT PRIMARY KEY, t INT, FOREIGN KEY (t) REFERENCES t (id))"),
        ("ALTER TABLE t MODIFY a DECIMAL(20, 0)", "ALTER TABLE p MODIFY id INT COMMENT 'x', ADD COLUMN y INT"),
        ("ALTER TABLE t MODIFY id BIGINT NOT NULL", "CREATE TABLE late (id INT PRIMARY KEY, t INT, FOREIGN KEY (t) REFERENCES t (id))"),
    ].into_iter().enumerate() {
        let s = Server::start().await;
        let mut c = s.connect(Some("test")).await;
        twins(&mut c).await;
        all(&mut c, "CREATE TABLE stays (id INT)").await;
        let (mut one, mut two) = (s.connect(Some("test")).await, s.connect(Some("test")).await);
        let first = pair.0.to_string();
        let job = tokio::spawn(async move { one.run(&first).await });
        tokio::time::sleep(Duration::from_millis(5 + 7 * (n as u64 % 4))).await;
        let second = two.run(pair.1).await;
        let first = job.await.unwrap();
        println!("{} | {}: {first} | {second}", pair.0, pair.1);
        for t in ["t", "t2"] {
            let shown = c.run(&format!("SHOW CREATE TABLE test.{t}")).await;
            if failed(&shown) {
                continue;
            }
            let rows = c.run(&format!("SELECT COUNT(*) FROM test.{t} FORCE INDEX (PRIMARY)")).await;
            for k in ["k1", "k2", "u"].iter().filter(|k| shown.contains(&format!("KEY `{k}`"))) {
                let by = c.run(&format!("SELECT COUNT(*) FROM test.{t} FORCE INDEX ({k})")).await;
                if by != rows {
                    wrong.push(format!("{pair:?}: {t}.{k} has {by} of {rows}"));
                }
            }
            if rows != "12000" && !pair.1.starts_with("TRUNCATE") {
                wrong.push(format!("{pair:?}: {t} has {rows} rows"));
            }
            if !failed(&first) && pair.0.contains("DECIMAL") && !shown.contains("`a` decimal(20,0)") || !failed(&second) && pair.1.contains("k2") && !shown.contains("`k2`") {
                wrong.push(format!("{pair:?}: {first}, {second}, and the table is {shown}"));
            }
        }
        if !failed(&second) && pair.1.contains("TRIGGER") {
            c.run("UPDATE t SET a = 1 WHERE id = 1").await;
            let x = c.run("SELECT x FROM t WHERE id = 1").await;
            if x != "late" {
                wrong.push(format!("{pair:?}: the trigger is gone: {x}"));
            }
        }
        drop((c, two));
        c = s.connect(None).await;
        c.run("CREATE DATABASE IF NOT EXISTS test; CREATE TABLE IF NOT EXISTS test.stays (id INT)").await;
        drop(c);
        let left = left(s).await;
        if !left.is_empty() {
            wrong.push(format!("{pair:?}: rows that are nobody's (table, index, rows): {left:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// KILL at any moment, with writers beside: the table is as it was, or as it was to be.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn o4_killed_at_any_moment() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    twins(&mut c).await;
    let w = writers(&s, 3, 9).await;
    let (mut wrong, mut killed) = (Vec::new(), 0);
    let mut d = Dice(77);
    for n in 0..24u64 {
        let sql = ["ALTER TABLE t ADD KEY tmp (a, d)", "ALTER TABLE t MODIFY x MEDIUMTEXT, ADD KEY tmp (a, d)", "ALTER TABLE t ADD UNIQUE KEY tmp (u, d), MODIFY d DECIMAL(12,3) COMMENT 'x'"][n as usize % 3];
        let mut one = s.connect(Some("test")).await;
        let killer = one.0.killer();
        let job = tokio::spawn(async move { one.run(sql).await });
        tokio::time::sleep(Duration::from_millis(d.below(400))).await;
        if n % 2 == 0 { killer.kill_query() } else { killer.kill_connection() }
        let said = job.await.unwrap();
        killed += failed(&said) as u32;
        let there = c.run("SHOW CREATE TABLE t").await.contains("KEY `tmp`");
        if there == failed(&said) {
            wrong.push(format!("{sql}: {said}, and the index is there: {there}"));
        }
        let mut indexes = vec![("u", "u"), ("b", "b"), ("p", "p")];
        if there {
            indexes.push(("tmp", "d"));
        }
        let diff = compare(&mut c, &indexes).await;
        if !diff.is_empty() {
            wrong.push(format!("{sql}, {said}: {diff}"));
        }
        if there {
            all(&mut c, "ALTER TABLE t DROP KEY tmp").await;
        }
    }
    w.stop().await;
    println!("{killed} of 24 were killed");
    drop(c);
    let left = left(s).await;
    assert!(wrong.is_empty() && left.is_empty(), "{}\nrows that are nobody's: {left:?}", wrong.join("\n"));
}

// -- storage that fails, and nodes that go

/// A bucket whose reads can be made to fail.
#[derive(Debug)]
struct Bucket {
    inner: Arc<dyn ObjectStore>,
    /// So many writes more, and then reads fail; negative: never.
    after: AtomicI64,
    refused: AtomicU64,
}

impl std::fmt::Display for Bucket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "a bucket")
    }
}

#[async_trait::async_trait]
impl ObjectStore for Bucket {
    async fn put_opts(&self, l: &Path, p: PutPayload, o: PutOptions) -> object_store::Result<PutResult> {
        let r = self.inner.put_opts(l, p, o).await;
        let _ = self.after.try_update(SeqCst, SeqCst, |n| (n > 0).then(|| n - 1));
        r
    }
    async fn put_multipart_opts(&self, l: &Path, o: PutMultipartOptions) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(l, o).await
    }
    async fn get_opts(&self, l: &Path, o: GetOptions) -> object_store::Result<GetResult> {
        if self.after.load(SeqCst) == 0 {
            self.refused.fetch_add(1, SeqCst);
            return Err(object_store::Error::Generic { store: "test", source: "503 Slow Down".into() });
        }
        self.inner.get_opts(l, o).await
    }
    fn delete_stream(&self, l: BoxStream<'static, object_store::Result<Path>>) -> BoxStream<'static, object_store::Result<Path>> {
        self.inner.delete_stream(l)
    }
    fn list(&self, p: Option<&Path>) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        self.inner.list(p).boxed()
    }
    async fn list_with_delimiter(&self, p: Option<&Path>) -> object_store::Result<ListResult> {
        self.inner.list_with_delimiter(p).await
    }
    async fn copy_opts(&self, a: &Path, b: &Path, o: CopyOptions) -> object_store::Result<()> {
        self.inner.copy_opts(a, b, o).await
    }
}

struct Node {
    engine: Arc<Engine>,
    store: Arc<Store>,
    _spill: tempfile::TempDir,
}

async fn node(objects: Objects, new: bool) -> Node {
    node_with(objects, new, StoreOptions::default().cache_bytes).await
}

/// `cache`: what all of the node's databases keep of their tables in memory.
async fn node_with(objects: Objects, new: bool, cache: usize) -> Node {
    let dir = tempfile::tempdir().unwrap();
    static NODES: AtomicU32 = AtomicU32::new(1);
    let log = Log::start(&format!("node{}", NODES.fetch_add(1, SeqCst)), objects, LogConfig { min_gap: Duration::ZERO, ..LogConfig::default() }).await.unwrap();
    // Another node may have it open still, and there is no lease here that would say so.
    if !new {
        log.fence(TENANT).await.unwrap();
    }
    let store = Store::new(log, StoreOptions { spill_dir: Some(dir.path().into()), cache_bytes: cache, ..StoreOptions::default() }).unwrap();
    if new {
        store.create(TENANT, Duration::from_secs(3600)).await.unwrap();
    }
    let work = Work::new(WorkOptions::new(dir.path())).unwrap();
    let engine = Engine::open(Options { store: store.clone(), tenant: TENANT.into(), work, directory: None, sleepers: None, room: None }).await.unwrap();
    Node { engine, store, _spill: dir }
}

impl Node {
    async fn connect(&self, database: Option<&str>) -> Client {
        static NEXT: AtomicU32 = AtomicU32::new(100_000);
        let login = Login {
            connection_id: NEXT.fetch_add(1, SeqCst), user: "app".into(), host: "localhost".into(), access: Access::Full, database: database.map(Into::into), collation: 255,
            options: ClientOptions { multi_statements: true, ..ClientOptions::default() }, ..Login::default()
        };
        Client(self.engine.connect(login).await.unwrap())
    }
}

/// The definition is stored, and then storage doesn't answer one read: what of the table is left?
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn o5_a_read_that_fails_after_the_definition_is_stored() {
    let mut wrong = Vec::new();
    for sql in ["ALTER TABLE t ADD KEY ka (a)", "ALTER TABLE t MODIFY a DECIMAL(20, 0)"] {
        let dir = tempfile::tempdir().unwrap();
        let plain = Objects::new(&StorageConfig::Local(dir.path().into())).unwrap();
        let mut bucket = None;
        let objects = plain.wrap(|inner| {
            let b = Arc::new(Bucket { inner, after: AtomicI64::new(-1), refused: AtomicU64::new(0) });
            bucket = Some(b.clone());
            b
        });
        let bucket = bucket.unwrap();
        {
            let n = node(objects.clone(), true).await;
            let mut c = n.connect(None).await;
            all(&mut c, "CREATE DATABASE test; USE test; CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, a BIGINT); SET cte_max_recursion_depth = 100000; INSERT INTO t (a) WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 20000) SELECT n FROM q").await;
            drop(c);
            n.engine.close().await.unwrap();
        }
        // Another node, or the same after an hour. What it reads doesn't stay in memory, as when other databases,
        // or the table's own rows, take the cache while a long ALTER is at work.
        let n = node_with(objects, false, 64 << 10).await;
        let (mut c, mut other, mut ddl) = (n.connect(Some("test")).await, n.connect(Some("test")).await, n.connect(Some("test")).await);
        let id = ddl.run("SELECT CONNECTION_ID()").await;
        let job = tokio::spawn(async move { ddl.run(sql).await });
        // It has begun, and its end waits for a reader.
        while !failed(&other.run("SELECT 1").await) && other.run(&format!("SELECT COUNT(*) FROM performance_schema.metadata_locks WHERE OBJECT_NAME = 't' AND LOCK_TYPE = 'SHARED_READ' AND OWNER_THREAD_ID = {id}")).await == "0" {
            assert!(!job.is_finished(), "it was over before anybody could look");
            tokio::task::yield_now().await;
        }
        all(&mut c, "BEGIN; SELECT a FROM t WHERE id = 5").await;
        while other.run("SELECT COUNT(*) FROM performance_schema.metadata_locks WHERE LOCK_STATUS = 'PENDING'").await == "0" {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // The next thing that is written is the definition.
        bucket.after.store(1, SeqCst);
        all(&mut c, "ROLLBACK").await;
        let said = tokio::time::timeout(Duration::from_secs(120), job).await.expect("it ends").unwrap();
        bucket.after.store(-1, SeqCst);
        tokio::time::sleep(Duration::from_millis(200)).await;
        let shown = c.run("SHOW CREATE TABLE t").await.replace('\n', " ");
        let rows = c.run("SELECT COUNT(*), SUM(a) FROM t FORCE INDEX (PRIMARY)").await;
        let by = if shown.contains("`ka`") { c.run("SELECT COUNT(*) FROM t FORCE INDEX (ka)").await } else { "20000".into() };
        println!("{sql}: {said}; {} reads were refused; {shown}: rows {rows}, by the index {by}", bucket.refused.load(SeqCst));
        // (Nothing is read any more once the definition is stored.)
        if rows != "20000|200010000" || by != "20000" {
            wrong.push(format!("{sql}: {said}: of 20,000 rows there are {rows}, and {by} in the index"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The database goes to another node while its table is altered: at any moment.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn o6_another_node_takes_over() {
    let (mut wrong, mut leaves) = (Vec::new(), Vec::new());
    for n in 0..10u64 {
        let sql = ["ALTER TABLE t ADD KEY ka (a)", "ALTER TABLE t MODIFY a DECIMAL(20, 0)"][n as usize % 2];
        let dir = tempfile::tempdir().unwrap();
        let objects = Objects::new(&StorageConfig::Local(dir.path().into())).unwrap();
        let old = node(objects.clone(), true).await;
        let mut c = old.connect(None).await;
        all(&mut c, "CREATE DATABASE test; USE test; CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, a BIGINT, KEY id (id)); SET cte_max_recursion_depth = 100000; INSERT INTO t (a) WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 30000) SELECT n FROM q").await;
        let mut writer = old.connect(Some("test")).await;
        let acknowledged = Arc::new(AtomicU64::new(0));
        let a = acknowledged.clone();
        let writes = tokio::spawn(async move {
            for n in 1u64.. {
                if writer.run(&format!("UPDATE t SET a = a + 1000000 WHERE id = {n}")).await != "ok 1" {
                    return n;
                }
                a.store(n, SeqCst);
            }
            0
        });
        let job = tokio::spawn(async move { c.run(sql).await });
        tokio::time::sleep(Duration::from_millis(20 + n * 23)).await;
        let began = Instant::now();
        let new = node(objects, false).await;
        eprintln!("the new node is there after {:?}", began.elapsed());
        let said = tokio::time::timeout(Duration::from_secs(5), job).await.map_or("nothing for five seconds".into(), |j| j.unwrap());
        eprintln!("the ALTER on the old one: {said}, after {:?}", began.elapsed());
        let ended = tokio::time::timeout(Duration::from_secs(5), writes).await.is_ok();
        eprintln!("its writer has ended: {ended}, after {:?}", began.elapsed());
        let written = acknowledged.load(SeqCst);
        let mut c = new.connect(Some("test")).await;
        let shown = c.run("SHOW CREATE TABLE t").await.replace('\n', " ");
        let done = shown.contains("`ka`") || shown.contains("decimal");
        let seen = [c.run("SELECT COUNT(*) FROM t FORCE INDEX (PRIMARY)").await, c.run("SELECT COUNT(*) FROM t FORCE INDEX (id)").await, c.run(&format!("SELECT COUNT(*) FROM t WHERE id <= {written} AND a > 1000000")).await];
        let by = if shown.contains("`ka`") { c.run("SELECT COUNT(*) FROM t FORCE INDEX (ka)").await } else { "30000".into() };
        if seen != ["30000".to_string(), "30000".into(), written.to_string()] || by != "30000" || !failed(&said) && !done {
            wrong.push(format!("{sql}: {said}; {written} changes were acknowledged; counted by the key, by id, and the changed ones: {seen:?}; by ka {by}; {shown}"));
        }
        drop(c);
        new.engine.close().await.unwrap();
        let db = new.store.open(TENANT).await.unwrap();
        let left = nobodys(&db).await;
        println!("{sql} after {} ms: {said}; done: {done}; {written} changes; nobody's: {left:?}", 20 + n * 23);
        if !left.is_empty() {
            leaves.push(format!("{sql}: {left:?}"));
        }
    }
    println!("left after a day of the new node, too, as nothing looks for it but the next large ALTER or temporary table: {leaves:?}");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    assert!(leaves.is_empty(), "rows that are nobody's, and are paid for (table, index, rows): {leaves:?}");
}

/// The first two that make something after a start: one of them drops what an earlier life left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn o7_the_sweep_takes_nothing_of_this_life() {
    let mut s = Server::start().await;
    let mut lost = 0;
    let rounds = 150;
    for _ in 0..rounds {
        s = s.restart().await;
        let mut jobs = Vec::new();
        for _ in 0..4 {
            let mut c = s.connect(Some("test")).await;
            jobs.push(tokio::spawn(async move {
                all(&mut c, "CREATE TEMPORARY TABLE x (id INT PRIMARY KEY); INSERT INTO x VALUES (1), (2), (3)").await;
                tokio::time::sleep(Duration::from_millis(20)).await;
                let n = c.run("SELECT COUNT(*) FROM x").await;
                c.run("DROP TEMPORARY TABLE x").await;
                n
            }));
        }
        for j in jobs {
            lost += (j.await.unwrap() != "3") as u32;
        }
    }
    assert_eq!(lost, 0, "of {} temporary tables, so many lost their rows to the sweep of a session beside them", rounds * 4);
}

/// Who began to read before it goes on reading what there was, or is told that he can't.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn o8_an_old_snapshot() {
    let mut wrong = Vec::new();
    for sql in ["ALTER TABLE t ADD KEY ka (a)", "ALTER TABLE t MODIFY a DECIMAL(20, 0)", "ALTER TABLE t ADD COLUMN z INT DEFAULT 3", "ALTER TABLE t DROP COLUMN d", "ALTER TABLE t MODIFY a BIGINT NOT NULL"] {
        let s = Server::start().await;
        let mut c = s.connect(Some("test")).await;
        twins(&mut c).await;
        let mut old = s.connect(Some("test")).await;
        all(&mut old, "START TRANSACTION WITH CONSISTENT SNAPSHOT").await;
        all(&mut c, "UPDATE t SET a = -5 WHERE id <= 100; DELETE FROM t WHERE id > 11000; INSERT INTO t (id, a, u) VALUES (50000, 1, 50000)").await;
        let truth = old.run("SELECT COUNT(*), SUM(id) FROM s").await;
        let job = tokio::spawn(async move { (c.run(sql).await, c) });
        let mut answers = std::collections::BTreeMap::new();
        for turn in 0..400 {
            for q in ["SELECT COUNT(*), SUM(id) FROM t", "SELECT COUNT(*), SUM(id) FROM t FORCE INDEX (u)", "SELECT COUNT(*) FROM t WHERE a = -5"] {
                // (Each in a transaction that never used the table before: it would hold the ALTER up.)
                if turn > 0 && q.ends_with("(u)") {
                    continue;
                }
                let said = old.run(q).await;
                *answers.entry((q, said)).or_insert(0) += 1;
            }
            if job.is_finished() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        old.run("SELECT COUNT(*) FROM t").await;
        println!("{sql}: {answers:?}");
        for (q, said) in answers.keys() {
            let right = if q.ends_with("-5") { "0" } else { &truth };
            if said != right && !said.starts_with("1412 ") {
                wrong.push(format!("{sql}: {q} is {said}, not {right}"));
            }
        }
        old.run("COMMIT").await;
        let (said, mut c) = job.await.unwrap();
        // And one that begins to read only when all is done.
        all(&mut c, "UPDATE t SET a = 1 WHERE a IS NULL").await;
        println!("   {said}");
        let mut late = s.connect(Some("test")).await;
        all(&mut late, "START TRANSACTION WITH CONSISTENT SNAPSHOT").await;
        let before = c.run("SELECT COUNT(*) FROM t").await;
        all(&mut c, "DELETE FROM t WHERE id < 10; ALTER TABLE t ADD KEY kz (u, id), ADD COLUMN zz INT; INSERT INTO t (id, a, u) VALUES (60000, 1, 60000)").await;
        let after = late.run("SELECT COUNT(*) FROM t FORCE INDEX (kz)").await;
        if after != before && !after.starts_with("1412 ") {
            wrong.push(format!("{sql}: a snapshot of {before} rows counts {after} afterwards"));
        }
        assert!(!failed(&said), "{sql}: {said}");
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A key that two rows get while its index is made: it is made whole, or not at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn o9_duplicates_that_come_and_go() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    all(&mut c, "CREATE TABLE t (id INT PRIMARY KEY, a INT, KEY id (id)); SET cte_max_recursion_depth = 100000; INSERT INTO t WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 15000) SELECT n, n FROM q").await;
    let stop = Arc::new(AtomicBool::new(false));
    let mut jobs = Vec::new();
    for w in 0..4u64 {
        let (mut c, stop) = (s.connect(Some("test")).await, stop.clone());
        jobs.push(tokio::spawn(async move {
            let mut d = Dice(w + 3);
            while !stop.load(SeqCst) {
                // Now and then two rows have one value for some milliseconds, seen by all.
                let id = d.below(3000) * 4 + w + 1;
                let at = d.below(15_000) + 1;
                for sql in [format!("UPDATE t SET a = {at} WHERE id = {id}"), format!("UPDATE t SET a = {id} WHERE id = {id}")] {
                    while c.run(&sql).await.starts_with("1213") {}
                }
                tokio::time::sleep(Duration::from_millis(3)).await;
            }
            for id in (0..3000).map(|n| n * 4 + w + 1) {
                c.run(&format!("UPDATE t SET a = {id} WHERE id = {id} AND a <> {id}")).await;
            }
        }));
    }
    let (mut made, mut refused, mut wrong) = (0, 0, Vec::new());
    for _ in 0..25 {
        let said = c.run("ALTER TABLE t ADD UNIQUE KEY ua (a)").await;
        match said.starts_with("1062 Duplicate entry '") {
            true => refused += 1,
            false if said == "ok 0" => {
                made += 1;
                all(&mut c, "LOCK TABLES t READ").await;
                let seen = [c.run("SELECT COUNT(*) FROM t FORCE INDEX (PRIMARY)").await, c.run("SELECT COUNT(*), COUNT(DISTINCT a) FROM t FORCE INDEX (ua)").await, c.run("SELECT SUM(CRC32(CONCAT_WS(',', id, a))) FROM t FORCE INDEX (ua)").await.eq(&c.run("SELECT SUM(CRC32(CONCAT_WS(',', id, a))) FROM t FORCE INDEX (PRIMARY)").await).to_string()];
                if seen != ["15000", "15000|15000", "true"] {
                    wrong.push(format!("{seen:?}"));
                }
                all(&mut c, "UNLOCK TABLES; ALTER TABLE t DROP KEY ua").await;
            }
            false => wrong.push(said),
        }
    }
    stop.store(true, SeqCst);
    for j in jobs {
        j.await.unwrap();
    }
    println!("{made} were made, {refused} refused");
    drop(c);
    let left = left(s).await;
    assert!(wrong.is_empty() && left.is_empty(), "{wrong:?}; nobody's: {left:?}");
}


/// Where AUTO_INCREMENT goes on, when the node is gone right after the ALTER was answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn o10_numbers_after_a_crash() {
    let mut wrong = Vec::new();
    for (sql, next) in [("ALTER TABLE t AUTO_INCREMENT = 5000", "5000"), ("ALTER TABLE t MODIFY a BIGINT", "11"), ("ALTER TABLE t ADD KEY (a)", "11"), ("ALTER TABLE t MODIFY a BIGINT, AUTO_INCREMENT = 700", "700")] {
        let dir = tempfile::tempdir().unwrap();
        let objects = Objects::new(&StorageConfig::Local(dir.path().into())).unwrap();
        let old = node(objects.clone(), true).await;
        let mut c = old.connect(None).await;
        all(&mut c, "CREATE DATABASE test; USE test; CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, a INT); INSERT INTO t (a) VALUES (1), (2), (3), (4), (5), (6), (7), (8), (9), (10); DELETE FROM t WHERE id > 5").await;
        all(&mut c, sql).await;
        // It is never closed: another node opens the database.
        let new = node(objects, false).await;
        let mut c = new.connect(Some("test")).await;
        all(&mut c, "INSERT INTO t (a) VALUES (0)").await;
        let id = c.run("SELECT MAX(id) FROM t").await;
        println!("{sql}: the next number is {id}");
        if id != next {
            wrong.push(format!("{sql}: the next number is {id}, not {next}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The node goes when all is made and the end waits for a reader: what was made is nobody's from then on.
/// Is it gone some time without somebody asking for another ALTER?
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn o11_what_a_lost_alter_leaves() {
    let dir = tempfile::tempdir().unwrap();
    let objects = Objects::new(&StorageConfig::Local(dir.path().into())).unwrap();
    let old = node(objects.clone(), true).await;
    let mut c = old.connect(None).await;
    all(&mut c, "CREATE DATABASE test; USE test; CREATE TABLE t (id INT PRIMARY KEY, a BIGINT); SET cte_max_recursion_depth = 100000; INSERT INTO t WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 30000) SELECT n, n FROM q").await;
    let (mut reader, mut other, mut ddl) = (old.connect(Some("test")).await, old.connect(Some("test")).await, old.connect(Some("test")).await);
    let id = ddl.run("SELECT CONNECTION_ID()").await;
    let job = tokio::spawn(async move { ddl.run("ALTER TABLE t MODIFY a DECIMAL(20, 0)").await });
    while other.run(&format!("SELECT COUNT(*) FROM performance_schema.metadata_locks WHERE OBJECT_NAME = 't' AND LOCK_TYPE = 'SHARED_READ' AND OWNER_THREAD_ID = {id}")).await == "0" {
        assert!(!job.is_finished(), "it was over before anybody could look");
        tokio::task::yield_now().await;
    }
    all(&mut reader, "BEGIN; SELECT a FROM t WHERE id = 5").await;
    while other.run("SELECT COUNT(*) FROM performance_schema.metadata_locks WHERE LOCK_STATUS = 'PENDING'").await == "0" {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let mut seen = Vec::new();
    for life in 1..=3 {
        let new = node(objects.clone(), false).await;
        let mut c = new.connect(Some("test")).await;
        // It is used, and a small table is altered, as on any day.
        all(&mut c, &format!("UPDATE t SET a = a + 1 WHERE id < 100; CREATE TABLE small{life} (id INT PRIMARY KEY); INSERT INTO small{life} VALUES (1); ALTER TABLE small{life} ADD COLUMN x INT, ADD KEY (x); ANALYZE TABLE t")).await;
        assert_eq!(c.run("SELECT COUNT(*) FROM t").await, "30000");
        drop(c);
        new.engine.close().await.unwrap();
        let db = new.store.open(TENANT).await.unwrap();
        seen.push(nobodys(&db).await);
        db.close().await.unwrap();
    }
    println!("nobody's (table, index, rows), after each of three lives of the database: {seen:?}");
    assert!(seen.last().unwrap().is_empty(), "a whole copy stays, and is paid for: {seen:?}");
}
