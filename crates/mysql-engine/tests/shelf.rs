//! What stays in memory of a database's definitions is counted in its part of the node's, and goes when that is needed:
//! the answers stay the same, and only the time they take is another.

mod support;

use budget::{Budget, Hold, Share, Who};
use mysql_engine::Room;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};
use std::time::Duration;
use support::{Client, Server};

/// What the whole process holds.
struct Live;

static LIVE: AtomicIsize = AtomicIsize::new(0);

// SAFETY: the system's, with an addition beside each call.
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

/// As in rolld: what a body takes once it is compiled is counted by its thread.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<Live> = thread_heap::Counting(Live);

/// They measure the whole process.
static ALONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const MB: usize = 1 << 20;
/// What a database has here.
const SHARE: usize = 16 * MB;

struct Of(Arc<Budget>);

impl Room for Of {
    fn hold(&self) -> Hold {
        self.0.nothing(&self.who())
    }
    fn who(&self) -> Who {
        Who::new("a", "a")
    }
}

async fn node() -> (Server, Arc<Of>) {
    let room = Arc::new(Of(Budget::new(Share { node: 4 * SHARE, owner: SHARE, database: SHARE })));
    (Server::within(room.clone()).await, room)
}

/// Compiled it takes a megabyte.
fn list(from: usize) -> String {
    (from..from + 9000).map(|n| n.to_string()).collect::<Vec<_>>().join(",")
}

async fn ok(c: &mut Client, sql: &str) {
    let said = c.run(sql).await;
    assert!(said.lines().all(|l| l.starts_with("ok ")), "{}: {said}", sql.chars().take(100).collect::<String>());
}

#[tokio::test(flavor = "multi_thread")]
async fn compiled_bodies_are_counted_and_the_oldest_go() {
    let _alone = ALONE.lock().await;
    let (s, room) = node().await;
    let mut c = s.connect(Some("test")).await;
    const MANY: usize = 20;
    for i in 0..MANY {
        let l = list(5000 + i);
        ok(&mut c, &format!("CREATE FUNCTION f{i}(x INT) RETURNS INT DETERMINISTIC RETURN x IN ({l})")).await;
        ok(&mut c, &format!("CREATE PROCEDURE p{i}() SET @a = {} IN ({l})", 5000 + i)).await;
        ok(&mut c, &format!("CREATE TABLE t{i} (id INT, n INT); CREATE TRIGGER g{i} BEFORE INSERT ON t{i} FOR EACH ROW SET NEW.n = NEW.id IN ({l})")).await;
    }
    drop(c);
    // A database is loaded without them.
    let s = s.restart().await;
    let mut c = s.connect(Some("test")).await;
    c.run("SELECT 1").await;
    assert_eq!(s.engine.kept(), (0, 0, 0));
    let (live, held) = (LIVE.load(Relaxed), room.0.held());
    for round in 0..2 {
        for i in 0..MANY {
            assert_eq!(c.run(&format!("SELECT f{i}({}), f{i}(1)", 5000 + i)).await, "1|0");
            assert_eq!(c.run(&format!("CALL p{i}(); SELECT @a")).await, "ok 0\n1");
            assert_eq!(c.run(&format!("INSERT INTO t{i} (id) VALUES (1), ({}); SELECT SUM(n) FROM t{i}; TRUNCATE t{i}", 5000 + i)).await, "ok 2\n1\nok 0");
        }
        let (live, held) = ((LIVE.load(Relaxed) - live) / MB as isize, (room.0.held() - held) / MB);
        println!("round {round}: {live} MB more, {held} MB counted, {:?}", s.engine.kept());
        assert!(room.0.held() <= SHARE && held > SHARE / MB / 2, "{held} MB are counted");
        // (The rest is the store's, which has written and read all these texts.)
        assert!(live <= held as isize + 16, "{live} MB are held, {held} MB counted");
    }
    // The newest are there still.
    let before = s.engine.kept();
    c.run(&format!("SELECT f{}(1)", MANY - 1)).await;
    assert_eq!(s.engine.kept(), before);
    // Whoever needs the room has it: they are no reason to refuse anybody.
    assert_eq!(c.run("SELECT LENGTH(GROUP_CONCAT(x)) FROM (SELECT REPEAT('x', 4000000) AS x) d").await, "1024");
    let (.., bodies) = s.engine.kept();
    assert!(bodies < before.2, "{bodies} of {}", before.2);
}

/// One that runs isn't touched, whatever becomes of it meanwhile, nor what it calls.
/// (It isn't long: whoever waits behind it for more than 40 seconds is refused, and a crowded machine takes four times as long.)
#[tokio::test(flavor = "multi_thread")]
async fn a_program_at_work_stays() {
    let _alone = ALONE.lock().await;
    let (s, room) = node().await;
    let mut c = s.connect(Some("test")).await;
    let l = list(1);
    ok(&mut c, &format!("CREATE FUNCTION inner_one(x INT) RETURNS INT DETERMINISTIC RETURN x IN ({l})")).await;
    ok(&mut c, &format!("CREATE FUNCTION outer_one(x INT) RETURNS INT DETERMINISTIC BEGIN DECLARE n INT DEFAULT 0; WHILE n < 8 DO SET n = n + inner_one(n + 1); END WHILE; RETURN n + (x IN ({l})); END")).await;
    ok(&mut c, "CREATE TABLE t (id INT, n INT); CREATE TRIGGER g BEFORE INSERT ON t FOR EACH ROW SET NEW.n = outer_one(NEW.id)").await;
    ok(&mut c, "CREATE PROCEDURE changes() SELECT 1").await;
    for i in 0..40 {
        ok(&mut c, &format!("CREATE FUNCTION f{i}(x INT) RETURNS INT DETERMINISTIC RETURN x IN ({})", list(i))).await;
    }
    let others: Vec<_> = (0..3).map(|n| {
        let mut c = tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(s.connect(Some("test"))));
        tokio::spawn(async move {
            for i in 0..40 {
                assert_eq!(c.run(&format!("SELECT f{}(20000)", (i * 7 + n) % 40)).await, "0");
            }
        })
    }).collect();
    let mut d = s.connect(Some("test")).await;
    let changing = tokio::spawn(async move {
        for i in 0..100 {
            ok(&mut d, &format!("DROP PROCEDURE changes; CREATE PROCEDURE changes() SELECT {i}")).await;
            assert_eq!(d.run("CALL changes()").await, format!("{i}\nok 0"));
        }
    });
    for _ in 0..4 {
        assert_eq!(c.run("SELECT outer_one(1), outer_one(0)").await, "9|8");
    }
    for o in others {
        o.await.unwrap();
    }
    // (One with triggers can't begin again when others have the memory: it has it to itself here, and what is kept goes.)
    for i in 0..3 {
        assert_eq!(c.run("INSERT INTO t (id) VALUES (1), (2), (0); SELECT GROUP_CONCAT(n ORDER BY id) FROM t; TRUNCATE t").await, "ok 3\n8,9,9\nok 0");
        for n in 0..12 {
            assert_eq!(c.run(&format!("SELECT f{}(20000)", i * 12 + n)).await, "0");
        }
    }
    changing.await.unwrap();
    drop(c);
    // All that was held for them goes with the database.
    s.engine.close().await.unwrap();
    drop(s);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(room.0.spare(), 0);
}

/// One that needs more than there is to be compiled is refused as a statement would be, and the next one isn't.
#[tokio::test(flavor = "multi_thread")]
async fn one_too_large_is_refused() {
    let _alone = ALONE.lock().await;
    let (s, room) = node().await;
    let mut c = s.connect(Some("test")).await;
    let l = (0..25_000).map(|n| n.to_string()).collect::<Vec<_>>().join(",");
    ok(&mut c, &format!("CREATE FUNCTION large(x INT) RETURNS INT DETERMINISTIC RETURN x IN ({l})")).await;
    ok(&mut c, "CREATE FUNCTION small(x INT) RETURNS INT DETERMINISTIC RETURN x + 1").await;
    assert_eq!(c.run("SELECT small(large(7))").await, "2");
    // Most of the memory is somebody's: then there isn't enough for it, whatever else goes.
    let held = room.0.take(&room.who(), SHARE - 2 * MB).unwrap();
    let said = c.run("SELECT large(7)").await;
    assert!(said.starts_with("1041 "), "{said}");
    assert_eq!(c.run("SELECT small(1)").await, "2");
    drop(held);
    assert_eq!(c.run("SELECT large(7), small(1)").await, "1|2");
}

/// Tables go like bodies, and nobody sees it: not a transaction that uses them, nor who changes them meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn definitions_of_tables_are_counted_and_the_oldest_go() {
    let _alone = ALONE.lock().await;
    let (s, room) = node().await;
    let mut c = s.connect(Some("test")).await;
    // Each takes about 350 KB in memory.
    const MANY: usize = 60;
    let columns = |i: usize| (0..800).map(|n| format!("a_column_with_a_long_name_{n} INT COMMENT '{}'", "x".repeat(200 + i % 7))).collect::<Vec<_>>().join(",");
    for i in 0..MANY {
        ok(&mut c, &format!("CREATE TABLE t{i} (id INT PRIMARY KEY, k INT, KEY (k), {})", columns(i))).await;
        ok(&mut c, &format!("INSERT INTO t{i} (id, k) VALUES (1, {i}), (2, 2)")).await;
        ok(&mut c, &format!("CREATE VIEW v{i} AS SELECT id, k FROM t{i} WHERE id = 1")).await;
    }
    ok(&mut c, "INSERT INTO t0 (id, k) WITH RECURSIVE q AS (SELECT 3 AS n UNION ALL SELECT n + 1 FROM q WHERE n < 900) SELECT n, n % 90 FROM q; ").await;
    drop(c);
    let s = s.restart().await;
    let mut c = s.connect(Some("test")).await;
    c.run("SELECT 1").await;
    assert_eq!(s.engine.kept(), (0, 0, 0));
    let held = room.0.held();
    let mut other = s.connect(Some("test")).await;
    for round in 0..2 {
        ok(&mut c, "START TRANSACTION").await;
        for i in 0..MANY {
            assert_eq!(c.run(&format!("SELECT k FROM v{i}; UPDATE t{i} SET k = k + 1 WHERE id = 1; SELECT k FROM t{i} WHERE id = 1")).await, format!("{}\nok 1\n{}", i + round, i + round + 1));
            // (Whoever changes a table waits for the transactions that use it.)
            if i == MANY / 2 {
                ok(&mut c, "COMMIT; START TRANSACTION").await;
            }
            ok(&mut other, &format!("ALTER TABLE t{} COMMENT 'round {round}'", (i + MANY / 2) % MANY)).await;
        }
        ok(&mut c, "COMMIT").await;
        assert!(room.0.held() <= SHARE && room.0.held() - held > SHARE / 2, "{} MB are counted", (room.0.held() - held) / MB);
    }
    // What was learned of a table's values isn't lost.
    let plan = c.run("EXPLAIN SELECT * FROM t0 WHERE k = 5").await;
    assert!(plan.contains("|ref|k|"), "{plan}");
    drop(room.0.take(&room.who(), room.0.left(&room.who())).unwrap());
    assert_eq!(s.engine.kept().0, 0);
    assert_eq!(c.run("EXPLAIN SELECT * FROM t0 WHERE k = 5").await, plan);
    // Room for whoever needs it.
    assert_eq!(c.run("SELECT LENGTH(GROUP_CONCAT(x)) FROM (SELECT REPEAT('x', 4000000) AS x) d").await, "1024");
    // What is counted is what is held. (Of tables that are only read: what was written is the store's until it is merged.)
    drop((c, other));
    let s = s.restart().await;
    let mut c = s.connect(Some("test")).await;
    let (live, held) = (LIVE.load(Relaxed), room.0.held());
    for i in 0..MANY {
        assert_eq!(c.run(&format!("SELECT k FROM v{i}")).await, format!("{}", i + 2));
    }
    let (live, held) = ((LIVE.load(Relaxed) - live) / MB as isize, (room.0.held() - held) / MB);
    println!("{live} MB more, {held} MB counted, {:?}", s.engine.kept());
    assert!(room.0.held() <= SHARE && held > SHARE / MB / 2, "{held} MB are counted");
    assert!(live <= held as isize + 8, "{live} MB are held, {held} MB counted");
}

/// A snapshot from before another connection's ALTER sees its own rows, or 1412: the same whether the table's old and new
/// definitions are in memory still or were given up meanwhile. (Which of the two is docs/mysql/README.md's.)
#[tokio::test(flavor = "multi_thread")]
async fn an_older_snapshot_isnt_given_a_newer_table() {
    let _alone = ALONE.lock().await;
    let (s, room) = node().await;
    let mut c = s.connect(Some("test")).await;
    let mut other = s.connect(Some("test")).await;
    ok(&mut c, "CREATE TABLE elsewhere (id INT)").await;
    const CHANGED: &str = "1412 Table definition has changed, please retry transaction";
    for (alter, seen) in [
        ("MODIFY n BIGINT", CHANGED), ("ADD INDEX (n)", CHANGED), ("DROP COLUMN n, ADD COLUMN n INT DEFAULT 5, ALGORITHM=COPY", CHANGED), ("ADD COLUMN c INT DEFAULT 7", "1|1|7"),
        ("COMMENT 'x'", "1|1"), ("RENAME COLUMN n TO m", "1|1"), ("DROP INDEX s", "1|1"),
    ] {
        for read_before in [false, true] {
            for given_up in [false, true] {
                ok(&mut other, "DROP TABLE IF EXISTS t; CREATE TABLE t (id INT PRIMARY KEY, n INT, KEY s (id, n)); INSERT INTO t VALUES (1, 1)").await;
                // (One that was read is in use until the transaction ends, so ALTER would wait: another one reads it.)
                if read_before {
                    other.run("SELECT * FROM t").await;
                }
                c.run("START TRANSACTION WITH CONSISTENT SNAPSHOT; SELECT * FROM elsewhere").await;
                let give_up = || {
                    let all = room.0.take(&room.who(), room.0.left(&room.who())).unwrap();
                    drop(all);
                    assert_eq!(s.engine.kept().0, 0);
                };
                if given_up {
                    give_up();
                }
                let said = other.run(&format!("INSERT INTO t VALUES (2, 2); ALTER TABLE t {alter}; INSERT INTO t (id) VALUES (3); SELECT COUNT(*) FROM t")).await;
                assert!(said.ends_with("\n3"), "{alter}: {said}");
                if given_up {
                    give_up();
                }
                for _ in 0..2 {
                    assert_eq!(c.run("SELECT * FROM t").await, seen, "{alter}, read before: {read_before}, given up: {given_up}");
                }
                c.run("COMMIT").await;
                assert_eq!(c.run("SELECT COUNT(*) FROM t").await, "3");
            }
        }
    }
}

/// Under LOCK TABLES a function is compiled while the statement that calls it is bound, which holds what its text became by
/// then. None of those waits for the others with that.
#[tokio::test(flavor = "multi_thread")]
async fn statements_that_compile_dont_wait_for_each_other() {
    let _alone = ALONE.lock().await;
    let (s, _room) = node().await;
    let mut c = s.connect(Some("test")).await;
    ok(&mut c, "CREATE TABLE t (id INT); INSERT INTO t VALUES (7000)").await;
    const MANY: usize = 6;
    for i in 0..MANY {
        ok(&mut c, &format!("CREATE FUNCTION f{i}(x INT) RETURNS INT DETERMINISTIC RETURN x IN ({})", list(i))).await;
    }
    let began = std::time::Instant::now();
    let mut all = Vec::new();
    for i in 0..MANY {
        let mut c = s.connect(Some("test")).await;
        all.push(tokio::spawn(async move {
            ok(&mut c, "LOCK TABLES t READ").await;
            let l = list(5000);
            for n in 0..3 {
                assert_eq!(c.run(&format!("SELECT f{}(id), id IN ({l}) FROM t", (i + n) % MANY)).await, "1|1");
            }
        }));
    }
    for a in all {
        a.await.unwrap();
    }
    println!("{MANY} connections took {:.1} s", began.elapsed().as_secs_f64());
}

/// A statement that fires triggers can't begin again: what they fire in turn is compiled in the middle of it. It waits for the
/// memory that another statement has, but two of them don't wait for each other: one is refused, and the other goes on.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_compiled_in_the_middle_of_a_statement_waits_where_it_is() {
    let _alone = ALONE.lock().await;
    let (s, room) = node().await;
    let mut c = s.connect(Some("test")).await;
    let list = |n: usize| (1..=n).map(|n| n.to_string()).collect::<Vec<_>>().join(",");
    ok(&mut c, "CREATE TABLE t (id INT); INSERT INTO t VALUES (7)").await;
    for i in 0..2 {
        ok(&mut c, &format!("CREATE TABLE a{i} (id INT); CREATE TABLE b{i} (id INT, n INT)")).await;
        ok(&mut c, &format!("CREATE TRIGGER a{i} BEFORE INSERT ON a{i} FOR EACH ROW INSERT INTO b{i} (id) VALUES (NEW.id)")).await;
        ok(&mut c, &format!("CREATE TRIGGER b{i} BEFORE INSERT ON b{i} FOR EACH ROW SET NEW.n = NEW.id IN ({})", list(15_000))).await;
    }
    // Of 16 MB either takes 6, and 7 more while the second trigger is compiled.
    let own = list(12_000);
    let fires = |i: usize| format!("INSERT INTO a{i} SELECT id FROM t WHERE id IN ({own}) AND SLEEP(0.5) = 0");
    let reads = format!("SELECT id FROM t WHERE id IN ({own}) AND SLEEP(1.5) = 0");
    for (texts, refused) in [([fires(0), reads], false), ([fires(0), fires(1)], true)] {
        // (Nothing is compiled yet.)
        drop(room.0.take(&room.who(), room.0.left(&room.who())).unwrap());
        assert_eq!(s.engine.kept().2, 0);
        let began = std::time::Instant::now();
        let mut all = Vec::new();
        for sql in texts {
            let mut c = s.connect(Some("test")).await;
            all.push(tokio::spawn(async move { c.run(&sql).await }));
        }
        let mut said = Vec::new();
        for a in all {
            said.push(a.await.unwrap());
        }
        let took = began.elapsed();
        println!("{said:?} after {took:.1?}");
        assert_eq!(said.iter().filter(|s| s.starts_with("1041 ")).count(), refused as usize, "{said:?}");
        // (Two who both waited would take ten seconds.)
        assert!(took < Duration::from_secs(8), "{took:?}");
        assert!(refused || took > Duration::from_millis(1400), "it had room at once: {took:?}");
    }
    assert_eq!(c.run("SELECT COUNT(*), SUM(n) FROM (SELECT n FROM b0 UNION ALL SELECT n FROM b1) x").await, "2|2");
}
