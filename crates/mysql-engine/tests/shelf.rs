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
const SHARE: usize = 32 * MB;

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
    const MANY: usize = 60;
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
    assert_eq!(s.engine.kept(), (0, 0));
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
        // (The rest is the store's, which has read all these texts.)
        assert!(live <= held as isize + 12, "{live} MB are held, {held} MB counted");
    }
    // The newest are there still.
    let before = s.engine.kept();
    c.run(&format!("SELECT f{}(1)", MANY - 1)).await;
    assert_eq!(s.engine.kept(), before);
    // Whoever needs the room has it: they are no reason to refuse anybody.
    assert_eq!(c.run("SELECT LENGTH(GROUP_CONCAT(x)) FROM (SELECT REPEAT('x', 20000000) AS x) d").await, "1024");
    let (_, bodies) = s.engine.kept();
    assert!(bodies < before.1 / 2, "{bodies} of {}", before.1);
}

/// One that runs isn't touched, whatever becomes of it meanwhile, nor what it calls.
#[tokio::test(flavor = "multi_thread")]
async fn a_program_at_work_stays() {
    let _alone = ALONE.lock().await;
    let (s, room) = node().await;
    let mut c = s.connect(Some("test")).await;
    let l = list(1);
    ok(&mut c, &format!("CREATE FUNCTION inner_one(x INT) RETURNS INT DETERMINISTIC RETURN x IN ({l})")).await;
    ok(&mut c, &format!("CREATE FUNCTION outer_one(x INT) RETURNS INT DETERMINISTIC BEGIN DECLARE n INT DEFAULT 0; WHILE n < 400 DO SET n = n + inner_one(n + 1); END WHILE; RETURN n + (x IN ({l})); END")).await;
    ok(&mut c, "CREATE TABLE t (id INT, n INT); CREATE TRIGGER g BEFORE INSERT ON t FOR EACH ROW SET NEW.n = outer_one(NEW.id)").await;
    ok(&mut c, "CREATE PROCEDURE changes() SELECT 1").await;
    for i in 0..40 {
        ok(&mut c, &format!("CREATE FUNCTION f{i}(x INT) RETURNS INT DETERMINISTIC RETURN x IN ({})", list(i))).await;
    }
    let others: Vec<_> = (0..3).map(|n| {
        let mut c = tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(s.connect(Some("test"))));
        tokio::spawn(async move {
            for i in 0..80 {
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
    for _ in 0..6 {
        assert_eq!(c.run("SELECT outer_one(1), outer_one(0)").await, "401|400");
        assert_eq!(c.run("INSERT INTO t (id) VALUES (1), (2), (0); SELECT GROUP_CONCAT(n ORDER BY id) FROM t; TRUNCATE t").await, "ok 3\n400,401,401\nok 0");
    }
    for o in others {
        o.await.unwrap();
    }
    changing.await.unwrap();
    drop(c);
    // All that was held for them goes with the database.
    let engine = s.engine.clone();
    drop(s);
    engine.close().await.unwrap();
    drop(engine);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(room.0.spare(), 0);
}

/// One that needs more than there is to be compiled is refused as a statement would be, and the next one isn't.
#[tokio::test(flavor = "multi_thread")]
async fn one_too_large_is_refused() {
    let _alone = ALONE.lock().await;
    let (s, room) = node().await;
    let mut c = s.connect(Some("test")).await;
    let l = (0..40_000).map(|n| n.to_string()).collect::<Vec<_>>().join(",");
    ok(&mut c, &format!("CREATE FUNCTION large(x INT) RETURNS INT DETERMINISTIC RETURN x IN ({l})")).await;
    ok(&mut c, "CREATE FUNCTION small(x INT) RETURNS INT DETERMINISTIC RETURN x + 1").await;
    assert_eq!(c.run("SELECT small(large(7))").await, "2");
    // Most of the memory is somebody's: then there isn't enough for it, whatever else goes.
    let held = room.0.take(&room.who(), SHARE / 4 * 3).unwrap();
    let said = c.run("SELECT large(7)").await;
    assert!(said.starts_with("1041 "), "{said}");
    assert_eq!(c.run("SELECT small(1)").await, "2");
    drop(held);
    assert_eq!(c.run("SELECT large(7), small(1)").await, "1|2");
}
