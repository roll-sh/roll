//! What a statement keeps is what it counts, about. A text that was read is a part of the block it was read from, or of its
//! row: whoever keeps it as it is keeps all of that. Here one row of each block is kept, by every way there is: that would
//! be fifty megabytes. **A new operator that keeps rows gets a line in `KEEPS`.**

use async_trait::async_trait;
use budget::{Budget, Hold, Share, Who};
use kv_store::{Store, StoreOptions};
use mysql_engine::{Access, ClientOptions, Column, Done, Engine, Login, Options, Room, Session, Sink, Work, WorkOptions};
use mysql_types::{Result, Value};
use pg_storage::{Objects, StorageConfig};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering::Relaxed};
use std::time::Duration;
use tenant_log::{Log, LogConfig};

struct Live;
static LIVE: AtomicIsize = AtomicIsize::new(0);

unsafe impl GlobalAlloc for Live {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LIVE.fetch_add(l.size() as isize, Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static ALLOCATOR: thread_heap::Counting<Live> = thread_heap::Counting(Live);

const MB: isize = 1 << 20;
/// Kept rows, of ten times as many: each in a block of its own.
const KEPT: usize = 1639;

const KEEPS: [(&str, &str); 20] = [
    ("a sort", "SELECT name FROM t WHERE id % 10 = 0 ORDER BY name"),
    ("a sort that keeps few", "SELECT name FROM t WHERE id % 10 = 0 ORDER BY name LIMIT 1500"),
    ("groups by the text", "SELECT name, COUNT(*) FROM t WHERE id % 10 = 0 GROUP BY name"),
    ("a group's first value", "SELECT id DIV 10, ANY_VALUE(name) FROM t WHERE id % 10 = 0 GROUP BY id DIV 10"),
    ("a group's largest and smallest", "SELECT id DIV 10, MAX(name), MIN(name) FROM t WHERE id % 10 = 0 GROUP BY id DIV 10"),
    ("GROUP_CONCAT in an order", "SELECT LENGTH(GROUP_CONCAT(name ORDER BY name DESC)) FROM t WHERE id % 10 = 0"),
    ("GROUP_CONCAT", "SELECT LENGTH(GROUP_CONCAT(name)) FROM t WHERE id % 10 = 0"),
    ("a hash join", "SELECT COUNT(a.name), COUNT(b.name) FROM (SELECT 1 AS id, name FROM t WHERE id % 10 = 0 LIMIT 100000) a JOIN t b ON a.name = b.name AND b.id % 10 = 0"),
    ("a hash join whose held side is read", "SELECT COUNT(a.name), COUNT(b.name) FROM t a LEFT JOIN t b ON a.name = CONCAT(b.name, '') AND b.id % 10 = 0 WHERE a.id < 100"),
    ("a derived table", "SELECT COUNT(name) FROM (SELECT name FROM t WHERE id % 10 = 0 LIMIT 100000) x"),
    ("DISTINCT", "SELECT DISTINCT name FROM t WHERE id % 10 = 0"),
    ("a UNION", "SELECT name FROM t WHERE id % 10 = 0 UNION SELECT 'x'"),
    ("a window", "SELECT name, ROW_NUMBER() OVER (ORDER BY name), FIRST_VALUE(name) OVER (ORDER BY id) FROM t WHERE id % 10 = 0"),
    ("INSERT … SELECT", "INSERT INTO other SELECT id, name FROM t WHERE id % 10 = 0"),
    ("binary values in a group's document", "SELECT JSON_LENGTH(JSON_ARRAYAGG(bin)) FROM t WHERE id % 10 = 0"),
    ("documents of binary values, sorted", "SELECT JSON_ARRAY(bin) FROM t WHERE id % 10 = 0 ORDER BY n + 0"),
    // (From here on the kept rows lie beside each other, ten to a block.)
    ("UPDATE", "UPDATE t SET n = n + 1 WHERE id % 10 = 0"),
    // (Computed first and kept then: a sort would have only the rows' numbers, and compute these at the end.)
    ("parts of large texts in a derived table", "SELECT COUNT(l), COUNT(r), COUNT(m), COUNT(i) FROM (SELECT LEFT(body, 10000) l, RIGHT(body, 9000) r, SUBSTRING(body, 5, 9000) m, TRIM(LEADING 'x' FROM SUBSTRING_INDEX(body, 'y', 1)) i FROM docs LIMIT 1000) x"),
    ("a part of a large text as a group's largest", "SELECT id, MAX(LEFT(body, 10000)) FROM docs GROUP BY id"),
    ("the children of a row that goes", "DELETE FROM parents WHERE id = 0; SELECT ROW_COUNT(), COUNT(*) FROM kids WHERE parent = 1"),
];

struct Of(Arc<Budget>);

impl Room for Of {
    fn hold(&self) -> Hold {
        self.0.nothing(&self.who())
    }
    fn who(&self) -> Who {
        Who::new("a", "a")
    }
}

/// How many rows there were.
#[derive(Default)]
struct Rows(usize);

#[async_trait]
impl Sink for Rows {
    async fn columns(&mut self, _: &[Column]) -> Result<()> {
        Ok(())
    }
    async fn rows(&mut self, rows: &[Vec<Value>]) -> Result<()> {
        self.0 += rows.len();
        Ok(())
    }
    async fn done(&mut self, d: &Done) -> Result<()> {
        self.0 += d.affected_rows as usize;
        Ok(())
    }
}

async fn run(s: &mut Session, sql: &str) -> usize {
    let mut rows = Rows::default();
    s.execute(sql.as_bytes(), &mut rows).await.unwrap_or_else(|e| panic!("{sql}: {} {}", e.code, e.message));
    rows.0
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_is_kept_is_what_is_counted() {
    let dir = tempfile::tempdir().unwrap();
    let spill = dir.path().join("spill");
    std::fs::create_dir(&spill).unwrap();
    let work = Work::new(WorkOptions::new(spill.clone())).unwrap();
    let log = Log::start("test", Objects::new(&StorageConfig::Local(dir.path().into())).unwrap(), LogConfig { min_gap: Duration::ZERO, ..LogConfig::default() }).await.unwrap();
    // (Next to no cache, or it would have the blocks.)
    let store = Store::new(log, StoreOptions { spill_dir: Some(spill), cache_bytes: 1 << 20, ..StoreOptions::default() }).unwrap();
    store.create("mysql/a", Duration::from_secs(3600)).await.unwrap();
    let room = Arc::new(Of(Budget::new(Share { node: 512 << 20, owner: 256 << 20, database: 256 << 20 })));
    let engine = Engine::open(Options { store, tenant: "mysql/a".into(), work, directory: None, sleepers: None, room: Some(room.clone()) }).await.unwrap();
    let login = Login { user: "app".into(), host: "localhost".into(), access: Access::Full, collation: 255, options: ClientOptions { multi_statements: true, ..ClientOptions::default() }, ..Login::default() };
    let mut s = engine.connect(login).await.unwrap();
    // Rows of 3.2 KB, ten to a block, in tables: a transaction of so much is written there at once.
    run(&mut s, "CREATE DATABASE test; USE test; CREATE TABLE t (id INT PRIMARY KEY, n INT, name VARCHAR(40), pad VARCHAR(4000), bin VARBINARY(40)); CREATE TABLE other (id INT PRIMARY KEY, name VARCHAR(40))").await;
    run(&mut s, "SET cte_max_recursion_depth = 100000, group_concat_max_len = 1000000").await;
    let rows = KEPT * 10;
    run(&mut s, &format!("INSERT INTO t WITH RECURSIVE c AS (SELECT 0 AS i UNION ALL SELECT i + 1 FROM c WHERE i < {}) SELECT i, i, CONCAT('name ', LPAD(i, 8, '0')), REPEAT(MD5(i), 100), MD5(i) FROM c", rows - 1)).await;

    // (The children of each are every tenth row.)
    run(&mut s, "CREATE TABLE parents (id INT PRIMARY KEY); INSERT INTO parents VALUES (0), (1), (2), (3), (4), (5), (6), (7), (8), (9)").await;
    run(&mut s, "CREATE TABLE kids (id INT PRIMARY KEY, parent INT, name VARCHAR(40), pad VARCHAR(4000), FOREIGN KEY (parent) REFERENCES parents (id) ON DELETE CASCADE)").await;
    run(&mut s, "INSERT INTO kids SELECT id, id % 10, name, pad FROM t").await;

    // (A megabyte each.)
    run(&mut s, "CREATE TABLE docs (id INT PRIMARY KEY, n INT, body LONGTEXT)").await;
    run(&mut s, "INSERT INTO docs SELECT id, n, CONCAT('xx', REPEAT(MD5(id), 300), 'y', REPEAT(MD5(id), 32768)) FROM t WHERE id < 50").await;

    let mut wrong = Vec::new();
    for (what, sql) in KEEPS {
        let base = LIVE.load(Relaxed) - room.0.held() as isize;
        let over = Arc::new(AtomicBool::new(false));
        // The most that was there beyond what was counted, and the most that was counted.
        let looks = std::thread::spawn({
            let (over, room) = (over.clone(), room.clone());
            move || {
                let (mut beyond, mut counted) = (0, 0);
                while !over.load(Relaxed) {
                    let held = room.0.held() as isize;
                    beyond = beyond.max(LIVE.load(Relaxed) - base - held);
                    counted = counted.max(held);
                    std::thread::sleep(Duration::from_micros(200));
                }
                (beyond, counted)
            }
        });
        let some = run(&mut s, sql).await;
        over.store(true, Relaxed);
        let (beyond, counted) = looks.join().unwrap();
        println!("{:>5} MB beyond {:>4} MB counted, {some} rows: {what}", beyond / MB, counted / MB);
        assert!(some > 0, "{what}");
        // (Blocks that are being read, and what is written of an UPDATE: 9 MB at most.)
        if beyond > 3 * counted + 16 * MB {
            wrong.push(format!("{what}: {} MB beyond {} MB counted", beyond / MB, counted / MB));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
