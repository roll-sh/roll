//! A COMMIT that waits because storage is behind: who can end it, and what its client is told. The rows it says are gone are gone,
//! and once they may be stored nobody says that they aren't.

#[path = "../../tenant-log/tests/common/mod.rs"]
mod bucket;

use async_trait::async_trait;
use bucket::{Bucket, Faults};
use kv_store::{Store, StoreOptions};
use mysql_engine::{Access, ClientOptions, Column, Done, Engine, Login, Options, Session, Sink, Work, WorkOptions};
use mysql_types::{Result, Value};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};
use tenant_log::Log;
use tokio::task::JoinHandle;

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

struct Node {
    engine: Arc<Engine>,
    bucket: Arc<Bucket>,
    store: Arc<Store>,
    dir: tempfile::TempDir,
}

impl Node {
    async fn start(options: StoreOptions) -> Node {
        let dir = tempfile::tempdir().unwrap();
        let bucket = Bucket::new(1, Faults::default());
        let log = Log::start("test", bucket.objects(), bucket::quick()).await.unwrap();
        let store = Store::new(log, options).unwrap();
        store.create("mysql/a", Duration::from_secs(3600)).await.unwrap();
        let engine = Node::open(&store, &dir).await;
        Node { engine, bucket, store, dir }
    }

    async fn open(store: &Arc<Store>, dir: &tempfile::TempDir) -> Arc<Engine> {
        let work = Work::new(WorkOptions::new(dir.path())).unwrap();
        Engine::open(Options { store: store.clone(), tenant: "mysql/a".into(), work, directory: None, sleepers: None, room: None }).await.unwrap()
    }

    /// Its database may have 2 MB of commits that aren't in tables yet, and has 1.4 MB of them: storage takes none.
    async fn full() -> Node {
        let n = Node::start(StoreOptions { memtable_bytes: 1 << 20, memtables_bytes: 8 << 20, large_value: 10 << 20, ..StoreOptions::default() }).await;
        let mut s = n.session().await;
        assert_eq!(run(&mut s, "CREATE DATABASE test; USE test; CREATE TABLE t (id INT PRIMARY KEY, b LONGTEXT); CREATE TABLE u (id INT PRIMARY KEY)").await, "");
        n.bucket.hold(Some("mysql/a/o/"));
        for id in 0..4 {
            assert_eq!(run(&mut s, &format!("INSERT INTO t VALUES ({id}, '{}')", noise(350_000))).await, "");
        }
        n
    }

    async fn session(&self) -> Session {
        // (Locks of names and the process list go by it.)
        static NEXT: AtomicU32 = AtomicU32::new(1);
        let options = ClientOptions { multi_statements: true, ..ClientOptions::default() };
        let login = Login { connection_id: NEXT.fetch_add(1, Relaxed), user: "app".into(), host: "localhost".into(), access: Access::Full, collation: 255, options, ..Login::default() };
        self.engine.connect(login).await.unwrap()
    }

    /// `sql` runs, and doesn't come to its end by itself.
    async fn waits(&self, before: &str, sql: &str) -> (mysql_engine::Killer, JoinHandle<(Session, String, Duration)>) {
        let mut s = self.session().await;
        assert_eq!(run(&mut s, "USE test").await, "");
        assert_eq!(run(&mut s, before).await, "");
        let (killer, sql) = (s.killer(), sql.to_string());
        let running = tokio::spawn(async move {
            let began = Instant::now();
            let said = run(&mut s, &sql).await;
            (s, said, began.elapsed())
        });
        tokio::time::sleep(Duration::from_millis(700)).await;
        if running.is_finished() {
            panic!("it didn't wait: {:?} after {before:.60}", running.await.unwrap().1);
        }
        (killer, running)
    }
}

/// The text of every value, a comma between two and a line for a row.
#[derive(Default)]
struct Text(String);

#[async_trait]
impl Sink for Text {
    async fn columns(&mut self, _: &[Column]) -> Result<()> {
        Ok(())
    }
    async fn rows(&mut self, rows: &[Vec<Value>]) -> Result<()> {
        for r in rows {
            self.0 += &r.iter().map(|v| if let Value::Bytes(b) = v { String::from_utf8_lossy(b).into_owned() } else { format!("{v:?}") }).collect::<Vec<_>>().join(",");
            self.0.push('\n');
        }
        Ok(())
    }
    async fn done(&mut self, _: &Done) -> Result<()> {
        Ok(())
    }
}

async fn run(s: &mut Session, sql: &str) -> String {
    let mut sink = Text::default();
    match s.execute(sql.as_bytes(), &mut sink).await {
        Ok(()) => sink.0,
        Err(e) => format!("{}{} {}", sink.0, e.code, e.message),
    }
}

fn writes() -> String {
    format!("BEGIN; INSERT INTO t VALUES (100, '{}')", noise(700_000))
}

/// Letters that don't pack.
fn noise(n: usize) -> String {
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    (0..n).map(|_| { x ^= x << 13; x ^= x >> 7; x ^= x << 17; char::from(b'a' + (x % 26) as u8) }).collect()
}

const KILLED: &str = "1317 Query execution was interrupted. The transaction was rolled back";
const SOON: Duration = Duration::from_secs(2);

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_commit_that_is_killed_while_it_waits_leaves_nothing_and_says_so() {
    let n = Node::full().await;
    let (killer, commits) = n.waits(&writes(), "COMMIT").await;
    let began = Instant::now();
    killer.kill_query();
    let (mut s, said, _) = commits.await.unwrap();
    assert_eq!(said, KILLED);
    assert!(began.elapsed() < SOON, "{:?}", began.elapsed());
    // The connection goes on, without a transaction: a second COMMIT has nothing to do.
    assert_eq!(run(&mut s, "COMMIT; SELECT COUNT(*) FROM t WHERE id = 100").await, "Int(0)\n");
    // A statement that commits by itself.
    let (killer, inserts) = n.waits("DO 1", &format!("INSERT INTO t VALUES (101, '{}')", noise(700_000))).await;
    killer.kill_query();
    assert_eq!(inserts.await.unwrap().1, KILLED);
    // In a program no handler takes it for something to go on after.
    let program = "CREATE PROCEDURE p(b LONGTEXT) BEGIN DECLARE CONTINUE HANDLER FOR SQLEXCEPTION SELECT 'handled'; START TRANSACTION; INSERT INTO t VALUES (102, b); COMMIT; SELECT 'went on'; END";
    let (killer, calls) = n.waits(program, &format!("CALL p('{}')", noise(700_000))).await;
    killer.kill_query();
    assert_eq!(calls.await.unwrap().1, KILLED);
    // Storage is back: the same rows can be written, and nobody has a lock of them.
    n.bucket.hold(None);
    assert_eq!(run(&mut s, "INSERT INTO t VALUES (100, 'a'), (101, 'b'), (102, 'c'); SELECT COUNT(*) FROM t").await, "Int(7)\n");
}

/// Dropping a user or a role is a commit too, and only one change of users is made at a time: KILL ends the one that waits for storage, and
/// one that waits for that.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_of_users_that_waits_can_be_killed() {
    let n = Node::full().await;
    let mut s = n.session().await;
    assert_eq!(run(&mut s, "USE test; CREATE ROLE ann").await, "");
    // Now there is so little room that whoever is about to write waits.
    assert_eq!(run(&mut s, &format!("INSERT INTO t VALUES (9, '{}')", noise(350_000))).await, "");
    let (first, drops) = n.waits("DO 1", "DROP ROLE ann").await;
    let (second, grants) = n.waits("DO 1", "GRANT SELECT ON test.* TO ann").await;
    for (killer, waits) in [(second, grants), (first, drops)] {
        let began = Instant::now();
        killer.kill_query();
        let (_, said, _) = waits.await.unwrap();
        assert!(said.starts_with("1317 "), "{said}");
        assert!(began.elapsed() < SOON, "{:?}", began.elapsed());
    }
    n.bucket.hold(None);
    assert_eq!(run(&mut s, "SELECT COUNT(*) FROM mysql.user WHERE user = 'ann'; DROP ROLE ann; SELECT COUNT(*) FROM mysql.user WHERE user = 'ann'").await, "Int(1)\nInt(0)\n");
}

/// Its rows are on their way to storage: KILL doesn't end that, or a client would write them again that are there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_commit_that_may_be_stored_already_never_says_that_it_was_rolled_back() {
    let n = Node::full().await;
    n.bucket.hold(Some("dblog/"));
    let (killer, commits) = n.waits("BEGIN; INSERT INTO u VALUES (1)", "COMMIT").await;
    killer.kill_query();
    tokio::time::sleep(SOON).await;
    assert!(!commits.is_finished(), "{:?}", commits.await.unwrap().1);
    n.bucket.hold(None);
    let (mut s, said, _) = commits.await.unwrap();
    assert_eq!(said, "");
    assert_eq!(run(&mut s, "SELECT * FROM u").await, "Int(1)\n");
}

/// Its table's name is locked until it's through: who waits for that, and all behind them, don't wait for its room.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_commit_goes_soon_when_somebody_waits_for_its_table() {
    let n = Node::full().await;
    let (_, commits) = n.waits(&writes(), "COMMIT").await;
    let (_, alters) = n.waits("DO 1", "ALTER TABLE t ADD COLUMN c INT").await;
    let (_, said, took) = commits.await.unwrap();
    assert!(said.starts_with("1041 ") && said.ends_with("The transaction was rolled back"), "{said}");
    assert!(took >= SOON && took < Duration::from_secs(5), "{took:?}");
    n.bucket.hold(None);
    let (mut s, said, _) = alters.await.unwrap();
    assert_eq!(said, "");
    assert_eq!(run(&mut s, "SELECT COUNT(*), COUNT(c) FROM t").await, "Int(4),Int(0)\n");
}

/// The console's client goes while its COMMIT is on the way. The commit goes on, and until it's over DDL that waits for the table
/// keeps waiting: an index that is made then has all of its rows, or none are there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ddl_waits_for_a_commit_that_nobody_waits_for() {
    let n = Node::start(StoreOptions::default()).await;
    let mut look = n.session().await;
    assert_eq!(run(&mut look, "CREATE DATABASE test; USE test").await, "");
    let mut committed = 0;
    for (i, (rows, ms)) in [100, 8_000].into_iter().flat_map(|rows| [0, 1, 3, 8, 20].map(|ms| (rows, ms))).enumerate() {
        assert_eq!(run(&mut look, &format!("CREATE TABLE r{i} (id INT PRIMARY KEY, k INT)")).await, "");
        let mut writer = n.session().await;
        let write = format!("USE test; SET cte_max_recursion_depth = 10000; BEGIN; INSERT INTO r{i} WITH RECURSIVE q AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM q WHERE n < {rows}) SELECT n, n FROM q");
        assert_eq!(run(&mut writer, &write).await, "");
        let mut ddl = n.session().await;
        assert_eq!(run(&mut ddl, "USE test").await, "");
        let adds = tokio::spawn(async move { run(&mut ddl, &format!("ALTER TABLE r{i} ADD INDEX (k)")).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!adds.is_finished(), "it waits for the transaction");
        let _ = tokio::time::timeout(Duration::from_millis(ms), run(&mut writer, "COMMIT")).await;
        drop(writer);
        assert_eq!(adds.await.unwrap(), "");
        let count = async |look: &mut Session, index: &str, key: &str| run(look, &format!("SELECT COUNT(*) FROM r{i} FORCE INDEX ({index}) WHERE {key} > 0")).await;
        let (all, found) = (count(&mut look, "PRIMARY", "id").await, count(&mut look, "k", "k").await);
        assert_eq!(all, found, "{rows} rows, the client gone after {ms} ms");
        assert!(all == format!("Int({rows})\n") || all == "Int(0)\n", "{all}");
        committed += u32::from(all != "Int(0)\n");
    }
    assert!(committed > 0);
}

/// A right is taken away, and whoever did it is gone before that is stored. Another one is given meanwhile: the first doesn't come back
/// with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_right_that_was_taken_away_isnt_given_back_with_another() {
    let n = Node::start(StoreOptions::default()).await;
    let mut s = n.session().await;
    assert_eq!(run(&mut s, "CREATE DATABASE test; CREATE ROLE r; GRANT SELECT ON test.* TO r").await, "");
    assert!(run(&mut s, "SHOW GRANTS FOR r").await.contains("GRANT SELECT"));
    n.bucket.hold(Some("dblog/"));
    let mut c = n.session().await;
    let revoked = tokio::time::timeout(Duration::from_millis(700), run(&mut c, "REVOKE SELECT ON test.* FROM r")).await;
    assert!(revoked.is_err(), "it was stored: {revoked:?}");
    let gives = tokio::spawn(async move {
        let said = run(&mut s, "GRANT INSERT ON test.* TO r").await;
        (s, said)
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    n.bucket.hold(None);
    let (mut s, said) = gives.await.unwrap();
    assert_eq!(said, "");
    assert_eq!(run(&mut s, "SHOW GRANTS FOR r").await, "GRANT USAGE ON *.* TO `r`@`%`\nGRANT INSERT ON `test`.* TO `r`@`%`\n");
}

/// Whoever changes a definition, or takes a right away, may be gone while that is being stored. This node goes by what is stored then,
/// as whoever opens the database next.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_is_known_is_what_is_stored_also_when_nobody_waited() {
    let mut n = Node::start(StoreOptions::default()).await;
    let mut s = n.session().await;
    assert_eq!(run(&mut s, "CREATE DATABASE test; USE test").await, "");
    n.bucket.faults.lock().latency = Duration::from_millis(40);
    let table = "CREATE TABLE NAME (id INT PRIMARY KEY, k INT); INSERT INTO NAME VALUES (1, 1), (2, 2)";
    let mut looks = Vec::new();
    for (kind, (make, change, look)) in [
        (table, "ALTER TABLE NAME ADD INDEX (k)", "SELECT COUNT(*) FROM NAME FORCE INDEX (k) WHERE k > 0"),
        (table, "ALTER TABLE NAME MODIFY k BIGINT, ADD COLUMN c INT", "SELECT COUNT(*), COUNT(c) FROM NAME"),
        (table, "DROP TABLE NAME", "SELECT COUNT(*) FROM NAME"),
        ("CREATE ROLE NAME; GRANT SELECT ON test.* TO NAME", "REVOKE SELECT ON test.* FROM NAME", "SHOW GRANTS FOR NAME"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut whole = Duration::MAX;
        for i in 0..9 {
            let named = |sql: &str| sql.replace("NAME", &format!("n{kind}{i}"));
            assert_eq!(run(&mut s, &named(make)).await, "", "{}", named(make));
            // (So that it's known.)
            run(&mut s, &named(look)).await;
            let mut c = n.session().await;
            assert_eq!(run(&mut c, "USE test").await, "");
            // The first says how long it takes, and those who change the others go a little earlier each.
            let began = Instant::now();
            let ended = tokio::time::timeout(whole.saturating_sub(Duration::from_millis(8 * i)), run(&mut c, &named(change))).await;
            if i == 0 {
                assert_eq!(ended.unwrap(), "", "{}", named(change));
                whole = began.elapsed();
            }
            looks.push(named(look));
        }
    }
    // (Commits are stored in their order, and this one is the last.)
    assert_eq!(run(&mut s, "CREATE TABLE last (id INT)").await, "");
    drop(s);
    tokio::time::sleep(Duration::from_millis(100)).await;
    n.bucket.faults.lock().latency = Duration::ZERO;
    let mut said = Vec::new();
    for _ in 0..2 {
        let mut s = n.session().await;
        assert_eq!(run(&mut s, "USE test").await, "");
        let mut all = Vec::new();
        for look in &looks {
            all.push(run(&mut s, look).await);
        }
        drop(s);
        said.push(all);
        n.engine.close().await.unwrap();
        n.engine = Node::open(&n.store, &n.dir).await;
    }
    let wrong: Vec<_> = looks.iter().zip(said[0].iter().zip(&said[1])).filter(|(_, (known, stored))| known != stored).collect();
    assert!(wrong.is_empty(), "what this node said, and whoever opened it next: {wrong:#?}");
}
