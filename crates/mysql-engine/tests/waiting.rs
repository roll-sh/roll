//! Statements that each fit into their database's memory and don't fit together: every one is answered, in the order they
//! come, and one that can never fit is refused at once.

use async_trait::async_trait;
use budget::{Budget, Hold, Share, Who};
use kv_store::{Store, StoreOptions};
use mysql_engine::{Access, ClientOptions, Column, Done, Engine, Login, Options, Param, Process, Room, Session, Sink, Sleepers, Work, WorkOptions};
use mysql_types::{Collation, Result, Type, Value};
use pg_storage::{Objects, StorageConfig};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};
use tenant_log::{Log, LogConfig};
use tokio::sync::Barrier;

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

/// What a database may have on a node of 8 GB.
const SHARE: usize = 96 << 20;

/// A database's part of a node: the owner is of the same name.
struct Of(Arc<Budget>, &'static str);

impl Room for Of {
    fn hold(&self) -> Hold {
        self.0.nothing(&self.who())
    }
    fn who(&self) -> Who {
        Who::new(self.1, self.1)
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
        Node::with(SHARE).await
    }

    async fn with(share: usize) -> Node {
        Node::on(&Budget::new(Share { node: 512 << 20, owner: 128 << 20, database: share }), "a").await
    }

    /// Database `name` on a node whose memory it has with others.
    async fn on(all: &Arc<Budget>, name: &'static str) -> Node {
        Node::beside(all, name, None).await
    }

    /// The same with connections that are asleep.
    async fn beside(all: &Arc<Budget>, name: &'static str, sleepers: Option<Arc<dyn Sleepers>>) -> Node {
        let share = all.share().database;
        let dir = tempfile::tempdir().unwrap();
        let spill = dir.path().join("spill");
        std::fs::create_dir(&spill).unwrap();
        let work = Work::new(WorkOptions { statement_most: share, ..WorkOptions::new(spill.clone()) }).unwrap();
        let objects = Objects::new(&StorageConfig::Local(dir.path().into())).unwrap();
        let log = Log::start("test", objects, LogConfig { min_gap: Duration::ZERO, ..LogConfig::default() }).await.unwrap();
        let store = Store::new(log, StoreOptions { spill_dir: Some(spill), ..StoreOptions::default() }).unwrap();
        store.create("mysql/a", Duration::from_secs(3600)).await.unwrap();
        let room = Arc::new(Of(all.clone(), name));
        let engine = Engine::open(Options { store, tenant: "mysql/a".into(), work, directory: None, sleepers, room: Some(room.clone()) }).await.unwrap();
        let n = Node { engine, room, _dir: dir };
        let made = "CREATE DATABASE test; CREATE TABLE test.t (id INT PRIMARY KEY, n INT); INSERT INTO test.t VALUES (1, 1), (2, 2); CREATE TABLE test.u (id INT PRIMARY KEY, n INT)";
        assert_eq!(run(&mut n.session(None).await, made).await, "");
        n
    }

    /// What is held but for what is kept to spare: compiled triggers and tables' definitions.
    fn held(&self) -> usize {
        SHARE - self.room.0.left(&self.room.who())
    }

    async fn session(&self, database: Option<&str>) -> Session {
        let options = ClientOptions { multi_statements: true, ..ClientOptions::default() };
        // (Locks of names and the process list go by it.)
        static NEXT: AtomicU32 = AtomicU32::new(1);
        let login = Login { connection_id: NEXT.fetch_add(1, Relaxed), user: "app".into(), host: "localhost".into(), access: Access::Full, database: database.map(Into::into), collation: 255, options, ..Login::default() };
        self.engine.connect(login).await.unwrap()
    }

    /// `n` connections say `sql(i)` at the same moment. What they were answered, and how long the last one took.
    async fn at_once(&self, n: usize, sql: impl Fn(usize) -> String) -> (Vec<String>, Duration) {
        let (said, took): (Vec<String>, Vec<Duration>) = self.each_at_once(n, sql).await.into_iter().unzip();
        (said, took.into_iter().max().unwrap_or_default())
    }

    /// The same, with how long each one took.
    async fn each_at_once(&self, n: usize, sql: impl Fn(usize) -> String) -> Vec<(String, Duration)> {
        let all = Arc::new(Barrier::new(n + 1));
        let mut running = Vec::new();
        for i in 0..n {
            let (mut s, sql, all) = (self.session(Some("test")).await, sql(i), all.clone());
            running.push(tokio::spawn(async move {
                all.wait().await;
                let began = Instant::now();
                (run(&mut s, &sql).await, began.elapsed())
            }));
        }
        all.wait().await;
        futures::future::join_all(running).await.into_iter().map(|s| s.unwrap()).collect()
    }
}

async fn run(s: &mut Session, sql: &str) -> String {
    let mut sink = Text::default();
    match s.execute(sql.as_bytes(), &mut sink).await {
        Ok(()) => sink.0,
        Err(e) => sink.0 + &format!("{} {}", e.code, e.message),
    }
}

fn list(n: usize) -> String {
    (0..n).map(|i| i.to_string()).collect::<Vec<_>>().join(",")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn whoever_fits_alone_is_answered_however_many_come_at_once() {
    let n = Node::start().await;
    // As many as fit by twos, by fives, and only alone: 475 bytes for a number.
    for (connections, numbers) in [(8, 40_000), (5, 60_000), (5, 100_000), (5, 180_000), (50, 40_000)] {
        let list = list(numbers);
        let (said, took) = n.at_once(connections, |_| format!("SELECT COUNT(*) FROM t WHERE n IN ({list})")).await;
        println!("{connections} at once with {numbers} numbers: {took:.1?}");
        assert_eq!(said, vec!["2\n"; connections], "{connections} at once with {numbers} numbers, {took:?}");
    }
    // It changes rows, and is one of several statements in a text: those before it were answered, and aren't again.
    let numbers = list(60_000);
    let (said, _) = n.at_once(6, |i| format!("SELECT {i}; INSERT INTO u SELECT id + {}, n FROM t WHERE n IN ({numbers}); SELECT ROW_COUNT(); SELECT COUNT(*) FROM t WHERE n IN ({numbers}); SELECT 'end'", i * 10)).await;
    assert_eq!(said, (0..6).map(|i| format!("{i}\n2\n2\nend\n")).collect::<Vec<_>>());
    let mut s = n.session(Some("test")).await;
    assert_eq!(run(&mut s, "SELECT COUNT(*) FROM u").await, "12\n");
    // In a transaction with locks it waits for less long (2 s, so there is only one to wait for), and what it had locked stays.
    let (said, _) = n.at_once(2, |i| format!("BEGIN; UPDATE u SET n = 7 WHERE id = {}; SELECT COUNT(*) FROM t WHERE n IN ({numbers}); COMMIT", i * 10 + 1)).await;
    assert_eq!(said, vec!["2\n"; 2]);
    assert_eq!(run(&mut s, "SELECT COUNT(*) FROM u WHERE n = 7").await, "2\n");
    // Nothing of it is still counted.
    assert!(n.held() < 1 << 20, "{}", n.held());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_that_begins_again_is_one_statement() {
    let n = Node::start().await;
    let numbers = list(100_000);
    // Prepared over the protocol, with a text as its parameter: that is converted once.
    let mut running = Vec::new();
    let all = Arc::new(Barrier::new(5));
    for i in 0..5 {
        let (mut s, all) = (n.session(Some("test")).await, all.clone());
        run(&mut s, "SET NAMES latin1").await;
        let p = s.prepare(format!("SELECT COUNT(*), ? FROM t WHERE n IN ({numbers})").as_bytes()).await.unwrap();
        running.push(tokio::spawn(async move {
            let before = run(&mut s, "SHOW SESSION STATUS LIKE 'Com_select'").await;
            all.wait().await;
            let mut sink = Text::default();
            let text = Param { value: Value::bytes(b"\xe9".to_vec()), ty: Type::varchar(1, Collation::DEFAULT) };
            let out = s.execute_prepared(p.id, vec![text], &mut sink).await;
            let after = run(&mut s, "SHOW SESSION STATUS LIKE 'Com_select'").await;
            let count = |s: &str| s.trim().rsplit('\t').next().unwrap().parse::<u64>().unwrap();
            (i, out.map(|()| sink.0), count(&after) - count(&before))
        }));
    }
    for r in running {
        let (i, said, selects) = r.await.unwrap();
        assert!(said.as_ref().is_ok_and(|s| s.starts_with("2\t")), "{i}: {said:?}");
        assert_eq!(selects, 1, "{i}");
    }
    // What the statement before warned of is still what it was.
    let (said, _) = n.at_once(4, |_| format!("SELECT 1 / 0; SELECT @@warning_count, COUNT(*) FROM t WHERE n IN ({numbers})")).await;
    assert_eq!(said, vec!["Null\n1\t2\n"; 4]);
    // One that has a limit begins again with it, and the next statement of the same connection has none of it left over.
    let (said, _) = n.at_once(5, |_| format!("SET max_execution_time = 60000; SELECT COUNT(*) FROM t WHERE n IN ({numbers}); SET max_execution_time = 0; SELECT SLEEP(0.01)")).await;
    assert_eq!(said, vec!["2\n0\n"; 5]);
}

/// A statement that fires triggers can't begin again: what its triggers do waits for room where it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_a_trigger_does_waits_for_room() {
    let n = Node::start().await;
    let mut s = n.session(Some("test")).await;
    let list = list(60_000);
    for sql in [
        "CREATE TABLE fires (id INT PRIMARY KEY, n INT, s INT)".to_string(),
        format!("CREATE TRIGGER fires_i BEFORE INSERT ON fires FOR EACH ROW SET NEW.s = NEW.n IN ({list})"),
        format!("CREATE TRIGGER fires_u BEFORE UPDATE ON fires FOR EACH ROW SET NEW.s = (SELECT COUNT(*) FROM t WHERE n IN ({list}))"),
    ] {
        assert_eq!(run(&mut s, &sql).await, "");
    }
    for (sql, answer) in [("INSERT INTO fires (id, n) VALUES (1, 7); SELECT s FROM fires", "1\n"), ("UPDATE fires SET n = 8; SELECT s FROM fires", "2\n")] {
        // Somebody has most of the memory, for a second and a half.
        let (mut other, long) = (n.session(Some("test")).await, format!("SELECT COUNT(*) FROM t WHERE id = 1 AND SLEEP(1.5) = 0 AND n IN ({})", self::list(180_000)));
        let holds = tokio::spawn(async move { run(&mut other, &long).await });
        // (As long as it is being bound it would be the one to give everything back and begin again.)
        while !run(&mut s, "SHOW PROCESSLIST").await.contains("User sleep") {
            assert!(!holds.is_finished());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let began = Instant::now();
        assert_eq!(run(&mut s, sql).await, answer, "{sql} after {:?}", began.elapsed());
        println!("{:.1?}: {sql}", began.elapsed());
        assert!(began.elapsed() > Duration::from_millis(500), "it had room at once: {:?}", began.elapsed());
        assert_eq!(holds.await.unwrap(), "1\n");
    }
    assert!(n.held() < 1 << 20, "{}", n.held());
}

/// Of statements that keep the room from each other somebody goes at once, and nobody waits their ten seconds for nothing: where one
/// is refused, that one hears it, and the others are through, within twice the time that one takes `alone`, or a little `longer`.
/// Whoever had waited for nothing would need ten seconds and half of that. (If all are answered they went one after the other, and how
/// long that takes says nothing. And on a very slow machine this shows nothing.)
fn refused_at_once(got: &[(String, Duration)], alone: Duration, longer: Duration) {
    let refused = got.iter().filter(|g| g.0.starts_with("1041 ")).count();
    assert!(refused < got.len(), "{got:?}");
    let most = alone * 2 + longer;
    if most > Duration::from_secs(10) + alone / 2 {
        return println!("one alone took {alone:.1?}: this machine is too slow to show who waited for nothing");
    }
    assert!(refused == 0 || got.iter().all(|g| g.1 < most), "{got:?}, where one alone took {alone:?}");
}

/// Such statements keep what they have while they wait. If all that hold the memory waited, none would get on before their
/// time is over, and then maybe none at all: the one that would be the last is refused at once, and the others go on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn those_who_keep_what_they_have_never_all_wait_for_each_other() {
    let n = Node::start().await;
    let mut s = n.session(Some("test")).await;
    // 38 MB for the statement and 28 MB more for its trigger: one fits, and two only without their triggers.
    for sql in ["CREATE TABLE fires (id INT PRIMARY KEY, n INT, s INT)".to_string(), format!("CREATE TRIGGER fires_i BEFORE INSERT ON fires FOR EACH ROW SET NEW.s = (NEW.n IN ({})) + SLEEP(0.2)", list(85_000))] {
        assert_eq!(run(&mut s, &sql).await, "");
    }
    let own = list(80_000);
    let fires = |i: usize| format!("INSERT INTO fires SELECT id + {}, n, 0 FROM t WHERE n IN ({own})", i * 10);
    let (said, alone) = n.at_once(1, fires).await;
    assert_eq!((said, run(&mut s, "DELETE FROM fires").await), (vec![String::new()], String::new()));
    for connections in [2, 2, 2, 6] {
        let got = n.each_at_once(connections, fires).await;
        let answered = got.iter().filter(|g| g.0.is_empty()).count();
        println!("{answered} of {connections} that fire triggers, after {:.1?}; one alone {alone:.1?}", got.iter().map(|g| g.1).collect::<Vec<_>>());
        assert!(got.iter().all(|g| g.0.is_empty() || g.0.starts_with("1041 ")), "{got:?}");
        // (Six go one after the other, and may wait for that.)
        if connections == 2 {
            refused_at_once(&got, alone, Duration::ZERO);
        }
        assert!(answered > 0, "{got:?}");
        assert_eq!(run(&mut s, "SELECT COUNT(*), SUM(s) FROM fires; DELETE FROM fires").await, format!("{}\tDecimal({})\n", 2 * answered, 2 * answered));
    }
    // Many small statements whose trigger needs much: one after the other, or each would get a part and none enough.
    assert_eq!(run(&mut s, &format!("DROP TRIGGER fires_i; CREATE TRIGGER fires_i BEFORE INSERT ON fires FOR EACH ROW SET NEW.s = (NEW.n IN ({})) + SLEEP(0.01)", list(60_000))).await, "");
    let (said, took) = n.at_once(12, |i| format!("INSERT INTO fires VALUES ({i}, 1, 0)")).await;
    println!("{} of 12 small ones that fire a large trigger, after {took:.1?}", said.iter().filter(|s| s.is_empty()).count());
    assert!(said.iter().all(String::is_empty), "{said:?} after {took:?}");
    run(&mut s, "DELETE FROM fires").await;
    // Who could help both of them goes, and it turns out that they lack more than that was.
    assert_eq!(run(&mut s, &format!("DROP TRIGGER fires_i; CREATE TRIGGER fires_i BEFORE INSERT ON fires FOR EACH ROW SET NEW.s = NEW.n IN ({})", list(95_000))).await, "");
    let (own, helps) = (list(60_000), list(40_000));
    let three = |i: usize| match i {
        2 => format!("SELECT COUNT(*) FROM t WHERE id = 1 AND SLEEP(2) = 0 AND n IN ({helps})"),
        i => format!("INSERT INTO fires SELECT id + {}, n, 0 FROM t WHERE n IN ({own}) AND SLEEP(0.4) = 0", i * 10),
    };
    let short = |got: &[(String, Duration)]| got.iter().map(|g| (g.0.chars().take(4).collect::<String>(), g.1.as_millis())).collect::<Vec<_>>();
    let (said, alone) = n.at_once(1, three).await;
    assert_eq!((said, run(&mut s, "DELETE FROM fires").await), (vec![String::new()], String::new()));
    for _ in 0..3 {
        let got = n.each_at_once(3, three).await;
        println!("two that fire triggers beside one that goes: {:?}; one alone {alone:.1?}", short(&got));
        assert!(got[..2].iter().any(|g| g.0.is_empty()) && got[2].0 == "1\n", "{got:?}");
        // (That it was for nothing shows once the third has slept its two seconds and gone.)
        refused_at_once(&got, alone, Duration::from_secs(2));
        run(&mut s, "DELETE FROM fires").await;
    }
    // One that waits for what it binds beside one that waits for a value.
    for sql in ["CREATE TABLE values_of (id INT PRIMARY KEY, n INT, s INT)", "CREATE TRIGGER values_i BEFORE INSERT ON values_of FOR EACH ROW SET NEW.s = LENGTH(REPEAT(CHAR(64 + NEW.n), 30000000))"] {
        assert_eq!(run(&mut s, sql).await, "");
    }
    let own = list(78_000);
    let both = |i: usize| format!("INSERT INTO {} SELECT id, n, 0 FROM t WHERE n IN ({own}) AND SLEEP(0.2) = 0", ["fires", "values_of"][i]);
    let (said, alone) = n.at_once(1, both).await;
    assert_eq!((said, run(&mut s, "DELETE FROM fires").await), (vec![String::new()], String::new()));
    for _ in 0..3 {
        let got = n.each_at_once(2, both).await;
        println!("one for its binding and one for a value: {:?}; one alone {alone:.1?}", short(&got));
        assert!(got.iter().any(|g| g.0.is_empty()), "{got:?}");
        refused_at_once(&got, alone, Duration::ZERO);
        run(&mut s, "DELETE FROM fires; DELETE FROM values_of").await;
    }
    assert!(n.held() < 1 << 20, "{}", n.held());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_that_never_fits_is_refused_at_once() {
    let n = Node::start().await;
    let mut s = n.session(Some("test")).await;
    let sql = format!("SELECT COUNT(*) FROM t WHERE n IN ({})", list(400_000));
    let began = Instant::now();
    let said = run(&mut s, &sql).await;
    assert!(said.starts_with("1041") && said.contains("too large") && began.elapsed() < Duration::from_secs(5), "{said} after {:?}", began.elapsed());
    // Beside others that fit: they aren't kept waiting for it, nor it for long.
    let small = list(40_000);
    let (said, took) = n.at_once(9, |i| if i == 4 { sql.clone() } else { format!("SELECT COUNT(*) FROM t WHERE n IN ({small})") }).await;
    println!("one that never fits among eight that do: {took:.1?}");
    for (i, said) in said.iter().enumerate() {
        assert!(if i == 4 { said.starts_with("1041") } else { said == "2\n" }, "{i}: {said}");
    }
    assert!(took < Duration::from_secs(20), "{took:?}");
}

/// One that needs nearly all of the memory comes while somebody has a little of it, and is refused when it has most: it asks
/// for what it needs, and not for all there was then. The other one's session keeps some bytes when it is over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_that_needs_nearly_all_isnt_left_waiting_for_nobody() {
    let n = Node::start().await;
    let (small, large) = (list(30_000), list(185_000));
    let (mut a, mut b) = (n.session(Some("test")).await, n.session(Some("test")).await);
    let holds = tokio::spawn(async move { run(&mut a, &format!("SELECT COUNT(*) FROM t WHERE n IN ({small}) AND SLEEP(1) = 0")).await });
    while n.room.0.held() < 10 << 20 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let began = Instant::now();
    let said = run(&mut b, &format!("SELECT COUNT(*) FROM t WHERE n IN ({large})")).await;
    println!("one that needs nearly all, after another: {:.1?}", began.elapsed());
    assert_eq!(said, "2\n", "after {:?}", began.elapsed());
    assert!(began.elapsed() < Duration::from_secs(20), "{:?}", began.elapsed());
    assert_eq!(holds.await.unwrap(), "2\n");
}

/// Many small statements whose trigger needs much more than they do, in a quarter of the memory (they hold 19 MB, the trigger
/// one, and each needs 3 more to bind it): what is kept for one beside what it has taken is for the others when it waits, or
/// all of it would be kept and nobody get on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_that_fire_a_large_trigger_are_all_answered() {
    let n = Node::with(25 << 20).await;
    let mut s = n.session(Some("test")).await;
    for sql in ["CREATE TABLE fires (id INT PRIMARY KEY, n INT, s INT)".to_string(), format!("CREATE TRIGGER fires_i BEFORE INSERT ON fires FOR EACH ROW SET NEW.s = (NEW.n IN ({})) + SLEEP(0.01)", list(10_000))] {
        assert_eq!(run(&mut s, &sql).await, "");
    }
    let own = list(800);
    let (said, took) = n.at_once(30, |i| format!("INSERT INTO fires SELECT id + {}, n, 0 FROM t WHERE n IN ({own}) AND id = 1", i * 10)).await;
    println!("{} of 30 that fire a large trigger, after {took:.1?}", said.iter().filter(|s| s.is_empty()).count());
    assert!(said.iter().all(String::is_empty), "{said:?} after {took:?}");
}

/// Others have so much of the node that a trigger doesn't fit, whose own database has next to nothing: it waits for them as
/// for its own database's statements, and hears that the node is busy only when its time is over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_a_trigger_does_waits_for_room_on_a_full_node_too() {
    let n = Node::start().await;
    let mut s = n.session(Some("test")).await;
    assert_eq!(run(&mut s, &format!("CREATE TABLE fires (id INT PRIMARY KEY, s INT); CREATE TRIGGER fires_i BEFORE INSERT ON fires FOR EACH ROW SET NEW.s = NEW.id IN ({})", list(30_000))).await, "");
    let mut others = n.room.0.nothing(&Who::new("others", "others"));
    others.must_grow(505 << 20);
    let began = Instant::now();
    // (Its transaction has locks: its time is short.)
    let said = run(&mut s, "BEGIN; UPDATE t SET n = 1 WHERE id = 1; INSERT INTO fires VALUES (1, 0)").await;
    println!("on a full node: {said} after {:.1?}", began.elapsed());
    assert!(said.contains("1041 ") && said.contains("this node is busy") && began.elapsed() > Duration::from_millis(500), "{said} after {:?}", began.elapsed());
    assert_eq!(run(&mut s, "ROLLBACK").await, "");
    let gone = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        drop(others);
    });
    let (said, took) = n.at_once(4, |i| format!("INSERT INTO fires VALUES ({i}, 0)")).await;
    println!("four, until others are gone: {took:.1?}");
    assert_eq!(said, [""; 4], "after {took:?}");
    assert!(took > Duration::from_millis(900), "there was room at once: {took:?}");
    gone.await.unwrap();
}

/// Two databases of two owners, each with room enough by itself, and the node is what is full: they don't wait for each other
/// until their time is over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_databases_never_wait_for_each_other() {
    let all = Budget::new(Share { node: 128 << 20, owner: 128 << 20, database: SHARE });
    let (a, b) = (Node::on(&all, "a").await, Node::on(&all, "b").await);
    for n in [&a, &b] {
        let made = format!("CREATE TABLE fires (id INT PRIMARY KEY, n INT, s INT); CREATE TRIGGER fires_i BEFORE INSERT ON fires FOR EACH ROW SET NEW.s = NEW.n IN ({})", list(60_000));
        assert_eq!(run(&mut n.session(Some("test")).await, &made).await, "");
    }
    // (Each has its rows, and is there, before the other one's trigger comes.)
    let sql = format!("INSERT INTO fires SELECT id, n, 0 FROM t WHERE n IN ({}) AND SLEEP(1) = 0", list(100_000));
    let (said, alone) = a.at_once(1, |_| sql.clone()).await;
    assert_eq!((said, run(&mut a.session(Some("test")).await, "DELETE FROM fires").await), (vec![String::new()], String::new()));
    for _ in 0..3 {
        let (x, y) = tokio::join!(a.each_at_once(1, |_| sql.clone()), b.each_at_once(1, |_| sql.clone()));
        let got = [x, y].concat();
        println!("two databases: {:?}; one alone {alone:.1?}", got.iter().map(|g| (g.0.chars().take(60).collect::<String>(), g.1)).collect::<Vec<_>>());
        assert!(got.iter().all(|g| g.0.is_empty() || g.0.starts_with("1041 ")) && got.iter().filter(|g| g.0.is_empty()).count() == 1, "{got:?}");
        refused_at_once(&got, alone, Duration::ZERO);
        for n in [&a, &b] {
            run(&mut n.session(Some("test")).await, "DELETE FROM fires").await;
        }
    }
}

/// A statement that waits to be parsed, and once more to run. With locks it has ten seconds for both, also while others wait for a
/// lock that isn't one of its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_that_waits_twice_waits_no_longer() {
    let n = Node::start().await;
    let mut s = n.session(Some("test")).await;
    let others = Who::new("others", "others");
    let (mut has, mut wants) = (n.session(Some("test")).await, n.session(Some("test")).await);
    assert_eq!(run(&mut has, "SELECT GET_LOCK('l', 0)").await, "1\n");
    let wants = tokio::spawn(async move { run(&mut wants, "SELECT GET_LOCK('l', 60)").await });
    // More than there may be beside them of a large one, and then room for its tree, but not for all of it.
    let (mut much, mut rest) = (n.room.0.nothing(&others), n.room.0.nothing(&others));
    rest.must_grow(200 << 20);
    much.must_grow(56 << 20);
    let gone = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        much.shrink_to(26 << 20);
        much
    });
    assert_eq!(run(&mut s, "BEGIN; UPDATE t SET n = 1 WHERE id = 1").await, "");
    let began = Instant::now();
    let said = run(&mut s, &format!("SELECT COUNT(*) FROM t WHERE n IN ({})", list(150_000))).await;
    println!("one that waits twice: {said} after {:.1?}", began.elapsed());
    assert!(said.starts_with("1041 ") && said.contains("this node is busy"), "{said}");
    assert!((9900..12000).contains(&began.elapsed().as_millis()), "after {:?}", began.elapsed());
    assert!(!wants.is_finished());
    wants.abort();
    drop((gone.await.unwrap(), rest));
    assert_eq!(run(&mut s, "ROLLBACK").await, "");
}

/// Others give the node's memory back bit by bit: each time there is room for the place that a large statement waits for, and it
/// turns out to need more than there is then. It isn't refused before its time is over, however often that happens.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_that_finds_too_little_again_and_again_is_answered_all_the_same() {
    let n = Node::start().await;
    let mut s = n.session(Some("test")).await;
    // Half of the node is open to who holds as much as this one: 256 MB.
    let mut others = n.room.0.nothing(&Who::new("others", "others"));
    others.must_grow((256 - 10) << 20);
    let gives = tokio::spawn(async move {
        for free in [21, 74, 77, 80, 83, 256] {
            tokio::time::sleep(Duration::from_millis(700)).await;
            others.shrink_to((256 - free) << 20);
        }
    });
    let began = Instant::now();
    let said = run(&mut s, &format!("SELECT COUNT(*) FROM t WHERE n IN ({})", list(185_000))).await;
    println!("one that finds too little six times: {said} after {:.1?}", began.elapsed());
    assert_eq!(said, "2\n", "after {:?}", began.elapsed());
    assert!(began.elapsed() > Duration::from_secs(3), "it had room before: {:?}", began.elapsed());
    gives.await.unwrap();
}

/// Others keep most of the node. Of twelve who each hold a list and need five times as much for their trigger some have to go,
/// at once and one after the other, and the rest is answered: or all would hold what they lack until their time is over.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn on_a_node_that_others_have_most_are_answered() {
    let n = Node::start().await;
    let made = format!("CREATE TABLE fires (id INT PRIMARY KEY, n INT, s INT); CREATE TRIGGER fires_i BEFORE INSERT ON fires FOR EACH ROW SET NEW.s = NEW.n IN ({})", list(35_000));
    assert_eq!(run(&mut n.session(Some("test")).await, &made).await, "");
    let mut others = n.room.0.nothing(&Who::new("others", "others"));
    // 34 MB are open to who holds much: the twelve have 28, and 13 more are needed for each trigger.
    others.must_grow(222 << 20);
    let own = list(5_000);
    let (said, took) = n.at_once(12, |i| format!("INSERT INTO fires SELECT id + {}, n, 0 FROM t WHERE n IN ({own})", i * 10)).await;
    let answered = said.iter().filter(|s| s.is_empty()).count();
    println!("{answered} of 12 on a node that others have, after {took:.1?}");
    assert!(said.iter().all(|s| s.is_empty() || s.starts_with("1041 ")), "{said:?}");
    assert!(answered >= 5, "{answered} of 12 after {took:?}: {said:?}");
}

/// Somebody in the middle of their work keeps their row locks while they wait for memory: whoever wants such a row waits as much
/// longer, and gets it when they are through, or have been refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_wants_a_row_of_one_that_waits_gets_it_afterwards() {
    let n = Node::start().await;
    let mut s = n.session(Some("test")).await;
    let made = format!("CREATE TABLE fires (id INT PRIMARY KEY, n INT, s INT); INSERT INTO fires VALUES (1, 1, 0); CREATE TRIGGER fires_u BEFORE UPDATE ON fires FOR EACH ROW SET NEW.s = NEW.n IN ({})", list(30_000));
    assert_eq!(run(&mut s, &made).await, "");
    // (By itself it may wait ten seconds; in a transaction that has locks before, not one.)
    for (before, answer, goes) in [("", "", true), ("BEGIN; SELECT n FROM fires WHERE id = 1 FOR UPDATE", "1041", false)] {
        let mut others = Some(n.room.0.nothing(&Who::new("others", "others")));
        // (384 MB of the node are open to who holds little: 9 are left, for all but the trigger.)
        others.as_mut().unwrap().must_grow(375 << 20);
        let (mut a, mut b) = (n.session(Some("test")).await, n.session(Some("test")).await);
        run(&mut a, before).await;
        let waits = tokio::spawn(async move {
            let said = run(&mut a, "UPDATE fires SET n = n + 1 WHERE id = 1").await;
            run(&mut a, "ROLLBACK").await;
            said
        });
        let mut began = Instant::now();
        loop {
            let said = run(&mut s, "SHOW PROCESSLIST").await;
            if said.contains("Waiting for memory") {
                break;
            }
            assert!(!waits.is_finished() && began.elapsed() < Duration::from_secs(5), "{said}");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        began = Instant::now();
        let wants = tokio::spawn(async move { run(&mut b, "SELECT n FROM fires WHERE id = 1 FOR UPDATE").await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!wants.is_finished(), "it has the row, whose lock another one keeps");
        if goes {
            others = None;
        }
        assert_eq!(wants.await.unwrap(), "2\n");
        println!("who wanted the row had it after {:.1?}", began.elapsed());
        assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
        assert!(waits.await.unwrap().starts_with(answer));
        drop(others);
    }
}

/// Somebody in the middle has its memory, and finds that a table its trigger reads is locked. That can take long: whoever stands
/// in the queue meanwhile gets a place.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_waits_for_a_lock_holds_up_nobody_in_the_queue() {
    let n = Node::start().await;
    let mut s = n.session(Some("test")).await;
    let made = format!("CREATE TABLE locked (id INT PRIMARY KEY); CREATE TABLE fires (id INT PRIMARY KEY, s INT); CREATE TRIGGER fires_i BEFORE INSERT ON fires FOR EACH ROW SET NEW.s = (NEW.id IN ({})) + (SELECT COUNT(*) FROM locked)", list(60_000));
    assert_eq!(run(&mut s, &made).await, "");
    // Somebody has most of the database's memory, for a second and a half.
    let (mut holds, mut a, mut c) = (n.session(Some("test")).await, n.session(Some("test")).await, n.session(Some("test")).await);
    let long = format!("SELECT COUNT(*) FROM t WHERE id = 1 AND SLEEP(1.5) = 0 AND n IN ({})", list(180_000));
    let holds = tokio::spawn(async move { run(&mut holds, &long).await });
    while n.room.0.held() < 85 << 20 {
        assert!(!holds.is_finished());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let waits = tokio::spawn(async move { run(&mut a, "INSERT INTO fires VALUES (1, 0)").await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!waits.is_finished());
    assert_eq!(run(&mut s, "LOCK TABLES locked WRITE").await, "");
    let began = Instant::now();
    assert_eq!(run(&mut c, &format!("SELECT COUNT(*) FROM t WHERE n IN ({})", list(120_000))).await, "2\n");
    println!("the one in the queue was answered after {:.1?}; the other one is through: {}", began.elapsed(), waits.is_finished());
    assert!(began.elapsed() < Duration::from_secs(8), "{:?}", began.elapsed());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!waits.is_finished(), "the table is locked");
    assert_eq!(run(&mut s, "UNLOCK TABLES").await, "");
    assert_eq!(waits.await.unwrap(), "");
    assert_eq!(holds.await.unwrap(), "1\n");
}

/// A table whose trigger takes much to be compiled and next to nothing to run, on a database where nobody has compiled it.
async fn fresh(share: usize) -> Node {
    let n = Node::with(share).await;
    let made = format!("CREATE TABLE fires (id INT PRIMARY KEY, s INT); CREATE TRIGGER fires_i BEFORE INSERT ON fires FOR EACH ROW IF NEW.id < 0 THEN SET NEW.s = NEW.id IN ({}); END IF", list(30_000));
    assert_eq!(run(&mut n.session(Some("test")).await, &made).await, "");
    n
}

/// There is room for one who compiles it, and not for two: one does, and the others wait for that.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_compiles_a_trigger_for_all_who_come() {
    // (If each compiles it that shows in one of three.)
    for _ in 0..5 {
        let n = fresh(16 << 20).await;
        let (said, took) = n.at_once(40, |i| format!("INSERT INTO fires VALUES ({i}, 0)")).await;
        println!("40 that fire a trigger nobody has compiled: {took:.1?}");
        assert!(said.iter().all(String::is_empty), "{said:?} after {took:?}");
    }
}

/// Whoever compiles it is killed: another one does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn when_the_one_who_compiles_is_killed_the_others_go_on() {
    let n = fresh(16 << 20).await;
    let (mut first, mut kills) = (n.session(Some("test")).await, n.session(None).await);
    let id = run(&mut first, "SELECT CONNECTION_ID()").await;
    // (Its connection stays until it was killed, which may be too late.)
    let first = tokio::spawn(async move { (run(&mut first, "INSERT INTO fires VALUES (100, 0)").await, first) });
    tokio::time::sleep(Duration::from_millis(20)).await;
    let killed = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        run(&mut kills, &format!("KILL QUERY {}", id.trim())).await
    });
    let (said, took) = n.at_once(8, |i| format!("INSERT INTO fires VALUES ({i}, 0)")).await;
    assert_eq!(killed.await.unwrap(), "");
    let (first, _) = first.await.unwrap();
    println!("the first: {first:?}, the others after {took:.1?}");
    assert!(first.is_empty() || first.starts_with("1317 "), "{first}");
    assert!(said.iter().all(String::is_empty), "{said:?} after {took:?}");
}

/// Functions that call each other, each with a list of 20,000 numbers that is only compiled.
async fn nested(share: usize, functions: usize) -> Node {
    let n = Node::with(share).await;
    let mut s = n.session(Some("test")).await;
    for i in 0..functions {
        let inner = if i == 0 { "n".to_string() } else { format!("f{}(n)", i - 1) };
        let sql = format!("CREATE FUNCTION f{i}(n INT) RETURNS INT DETERMINISTIC RETURN IF(n < 0, n IN ({}), {inner})", list(20_000));
        assert_eq!(run(&mut s, &sql).await, "");
    }
    n
}

/// Some begin with another function than others do, and there isn't room for all to compile at a time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_compile_functions_in_one_another_dont_wait_for_each_other() {
    // The largest fits alone.
    let share = 48 << 20;
    assert_eq!(run(&mut nested(share, 4).await.session(Some("test")).await, "SELECT f3(1)").await, "1\n");
    let n = nested(share, 4).await;
    let (said, took) = n.at_once(8, |i| format!("SELECT f{}({i})", i % 4)).await;
    println!("8 that call functions in one another: {took:.1?}");
    assert_eq!(said, (0..8).map(|i| format!("{i}\n")).collect::<Vec<_>>(), "after {took:?}");
}

/// What a statement runs itself isn't there for it a second time, however often it begins again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_whose_functions_never_fit_is_told_so() {
    let n = nested(20 << 20, 10).await;
    let said = run(&mut n.session(Some("test")).await, "SELECT f9(1)").await;
    assert!(said.starts_with("1041") && said.contains("too large"), "{said}");
    assert_eq!(run(&mut n.session(Some("test")).await, "SELECT f1(1)").await, "1\n");
}

/// Who has locks waits for a place until it's their turn: six of whom one fits at a time, for most of a second each.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_has_locks_waits_for_their_turn() {
    let n = Node::with(16 << 20).await;
    let mut s = n.session(Some("test")).await;
    assert_eq!(run(&mut s, "INSERT INTO u SELECT id, n FROM t; INSERT INTO u SELECT id + 2, n FROM u; INSERT INTO u SELECT id + 4, n FROM u").await, "");
    let list = list(18_000);
    let one = |i| format!("BEGIN; UPDATE u SET n = 7 WHERE id = {}; SELECT COUNT(*) FROM t WHERE id = 1 AND SLEEP(0.8) = 0 AND n IN ({list}); COMMIT", i + 1);
    let (said, took) = n.at_once(6, one).await;
    println!("six with locks, one after the other: {took:.1?}");
    assert_eq!(said, vec!["1\n"; 6], "after {took:?}");
    assert!(took > Duration::from_secs(4), "they didn't wait for each other: {took:?}");
    assert_eq!(run(&mut s, "SELECT COUNT(*) FROM u WHERE n = 7").await, "6\n");
}

/// But not when somebody waits for these locks, who may have the memory: then it goes after a second.
/// Killed, or when its client has gone, it goes at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_has_locks_that_are_wanted_goes_soon() {
    let n = Node::with(16 << 20).await;
    let mut s = n.session(Some("test")).await;
    assert_eq!(run(&mut s, "INSERT INTO u SELECT id, n FROM t").await, "");
    let (list, before) = (list(18_000), n.room.0.held());
    for ends in ["by itself", "killed", "its client goes"] {
        let (mut a, mut b) = (n.session(Some("test")).await, n.session(Some("test")).await);
        let id = run(&mut a, "BEGIN; UPDATE u SET n = 2 WHERE id = 1; SELECT CONNECTION_ID()").await;
        // It finds no room at first, so that a place is kept for it, and then it waits for the row.
        let mut others = n.room.0.nothing(&n.room.who());
        others.must_grow(12 << 20);
        let has = format!("UPDATE u SET n = n + 0 WHERE id = 1 AND n IN ({list})");
        let has = tokio::spawn(async move { run(&mut b, &has).await });
        let until = Instant::now() + Duration::from_secs(10);
        while !run(&mut s, "SHOW PROCESSLIST").await.contains("Waiting for memory") {
            assert!(!has.is_finished() && Instant::now() < until, "it doesn't wait");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        drop(others);
        while n.room.0.held() < before + (8 << 20) {
            assert!(!has.is_finished() && Instant::now() < until, "it holds {} KB", n.room.0.held() >> 10);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let began = Instant::now();
        let wants = format!("SELECT COUNT(*) FROM t WHERE n IN ({list})");
        let waits = tokio::spawn(async move {
            let said = run(&mut a, &wants).await;
            let took = began.elapsed();
            run(&mut a, "ROLLBACK").await;
            (said, took)
        });
        while !run(&mut s, "SHOW PROCESSLIST").await.contains("Waiting for memory") {
            assert!(!waits.is_finished() && began.elapsed() < Duration::from_secs(3), "it doesn't wait");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let ended = Instant::now();
        match ends {
            "killed" => assert_eq!(run(&mut s, &format!("KILL QUERY {}", id.trim())).await, ""),
            "its client goes" => waits.abort(),
            _ => {}
        }
        // Whoever had the memory has the row then, and is through.
        assert_eq!(has.await.unwrap(), "");
        let stood = ended.elapsed();
        println!("{ends}: everything stood still for {stood:.1?}");
        match (ends, waits.await) {
            ("by itself", Ok((said, took))) => assert!(said.starts_with("1041 ") && took > Duration::from_secs(1) && stood < Duration::from_secs(5), "{said} after {took:?}, {stood:?}"),
            ("killed", Ok((said, _))) => assert!(said.starts_with("1317 ") && stood < Duration::from_secs(2), "{said}, {stood:?}"),
            (_, gone) => assert!(gone.is_err_and(|e| e.is_cancelled()) && stood < Duration::from_secs(2), "{stood:?}"),
        }
    }
    assert!(n.room.0.held() < before + (1 << 20), "{}", n.room.0.held());
}

/// Nor when DDL waits for a table it uses, as everybody who comes to that table then waits behind the DDL. One that has only read
/// has five seconds then.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_has_locks_goes_soon_when_ddl_wants_its_table() {
    let n = Node::with(16 << 20).await;
    let mut s = n.session(Some("test")).await;
    assert_eq!(run(&mut s, "INSERT INTO u SELECT id, n FROM t").await, "");
    let list = list(18_000);
    for (column, uses) in ["UPDATE u SET n = 2 WHERE id = 1", "SELECT 1 FROM u WHERE id = 1"].into_iter().enumerate() {
        let (mut a, mut ddl) = (n.session(Some("test")).await, n.session(Some("test")).await);
        run(&mut a, &format!("BEGIN; {uses}")).await;
        let ddl = tokio::spawn(async move { run(&mut ddl, &format!("ALTER TABLE u ADD c{column} INT")).await });
        let until = Instant::now() + Duration::from_secs(10);
        while !run(&mut s, "SHOW PROCESSLIST").await.contains("metadata lock") {
            assert!(!ddl.is_finished() && Instant::now() < until, "it doesn't wait");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // 6 MB of the node are left, and it needs more.
        let mut others = n.room.0.nothing(&Who::new("others", "others"));
        others.must_grow(250 << 20);
        let gone = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(7)).await;
            drop(others);
        });
        let began = Instant::now();
        let said = run(&mut a, &format!("SELECT COUNT(*) FROM t WHERE n IN ({list})")).await;
        let took = began.elapsed();
        println!("{uses}: {said} after {took:.1?}");
        match column {
            0 => assert!(said.starts_with("1041 ") && took > Duration::from_secs(1) && took < Duration::from_secs(5), "{said} after {took:?}"),
            _ => assert!(said.starts_with("1041 ") && took > Duration::from_secs(5) && took < Duration::from_millis(6900), "{said} after {took:?}"),
        }
        gone.await.unwrap();
        run(&mut a, "ROLLBACK").await;
        assert_eq!(ddl.await.unwrap(), "");
    }
}

/// What a session locks beyond its transactions somebody may want all the time, and nobody gets it when a statement is refused: a
/// dump that is loaded between LOCK TABLES and UNLOCK TABLES, say, and somebody who reads the table.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_has_locked_tables_or_a_job_waits_for_their_turn() {
    let n = Node::with(16 << 20).await;
    let mut s = n.session(Some("test")).await;
    assert_eq!(run(&mut s, "CREATE TABLE v LIKE u; CREATE TABLE w LIKE u").await, "");
    let ask = format!("SELECT COUNT(*) FROM t WHERE n IN ({})", list(18_000));
    let ways = [
        ("LOCK TABLES u WRITE, t READ", "SELECT n FROM u"),
        ("SET autocommit = 0; LOCK TABLES v WRITE, t READ; INSERT INTO v VALUES (1, 1)", "SELECT n FROM v"),
        ("SELECT GET_LOCK('job', 0)", "SELECT GET_LOCK('job', 60)"),
        ("BEGIN; INSERT INTO w VALUES (1, 1); SELECT GET_LOCK('other', 0)", "SELECT GET_LOCK('other', 60)"),
    ];
    let (mut have, mut want) = (vec![], vec![]);
    for (has, wants) in ways {
        let (mut a, mut b) = (n.session(Some("test")).await, n.session(Some("test")).await);
        assert!(["", "1\n"].contains(&run(&mut a, has).await.as_str()), "{has}");
        have.push(a);
        want.push(tokio::spawn(async move { run(&mut b, wants).await }));
    }
    let until = Instant::now() + Duration::from_secs(10);
    while run(&mut s, "SHOW PROCESSLIST").await.lines().filter(|l| l.contains("metadata lock") || l.contains("User lock")).count() < ways.len() {
        assert!(Instant::now() < until, "they don't wait: {}", run(&mut s, "SHOW PROCESSLIST").await);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // 6 MB of the node are left for seven seconds, and each needs more.
    let mut others = n.room.0.nothing(&Who::new("others", "others"));
    others.must_grow(250 << 20);
    let began = Instant::now();
    let have: Vec<_> = have.into_iter().map(|mut a| {
        let ask = ask.clone();
        tokio::spawn(async move { (run(&mut a, &ask).await, began.elapsed()) })
    }).collect();
    tokio::time::sleep(Duration::from_secs(7)).await;
    drop(others);
    for ((has, _), got) in ways.iter().zip(have) {
        let (said, took) = got.await.unwrap();
        println!("{has}: {said} after {took:.1?}");
        assert!(said == "2\n" && took > Duration::from_secs(7), "{has}: {said} after {took:?}");
    }
    want.iter().for_each(|w| w.abort());
}

/// With no byte left, neither of the node nor for its owner: whoever sees what runs can end it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn show_processlist_and_kill_get_in_when_nothing_else_does() {
    let n = Node::with(16 << 20).await;
    let mut looks = n.session(Some("test")).await;
    let mut idle = Vec::new();
    for _ in 0..300 {
        idle.push(n.session(Some("test")).await);
    }
    let mut sleeps = n.session(Some("test")).await;
    let id = run(&mut sleeps, "SELECT CONNECTION_ID()").await.trim().to_string();
    let long = format!("SELECT SLEEP(100), '{}'", "x".repeat(60_000));
    let sleeps = tokio::spawn(async move { run(&mut sleeps, &long).await });
    let until = Instant::now() + Duration::from_secs(10);
    while !run(&mut looks, "SHOW PROCESSLIST").await.contains("User sleep") {
        assert!(Instant::now() < until && !sleeps.is_finished());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(run(&mut looks, "SHOW FULL PROCESSLIST").await.len() > 60_000);

    let mut others = n.room.0.nothing(&n.room.who());
    others.must_grow(1 << 30);
    let (began, full) = (Instant::now(), n.room.0.held());
    let list = run(&mut looks, "SHOW PROCESSLIST").await;
    assert_eq!((list.lines().count(), list.contains("SLEEP(100)")), (302, true), "{list}");
    // (Each text is cut then: there is no room for long answers.)
    let list = run(&mut looks, "/* a tool */ show full processlist;").await;
    assert!(list.contains("SLEEP(100)") && list.lines().count() == 302 && list.len() < 60_000, "{}", list.len());
    assert_eq!(n.room.0.held(), full, "nothing of it stays");
    assert_eq!(run(&mut looks, &format!("KILL QUERY {id}")).await, "");
    tokio::time::timeout(Duration::from_secs(5), sleeps).await.expect("it was killed").unwrap();
    assert_eq!(run(&mut looks, &format!("KILL {id}")).await.split(' ').next(), Some("1094"), "that one has gone");
    assert!(began.elapsed() < Duration::from_secs(10), "none of them waited: {:?}", began.elapsed());
}

/// Connections 10,000 to 10,299, all of them asleep, each with a hundred attributes.
struct Asleep;

impl Sleepers for Asleep {
    fn list(&self) -> Vec<Process> {
        (0..300).map(|n| {
            let attributes = (0..100).map(|i| (format!("a{i}"), "v".into())).collect();
            Process::asleep(&Login { connection_id: 10_000 + n, user: "app".into(), host: "10.0.0.1".into(), attributes, ..Login::default() }, Some("test".into()), 5)
        }).collect()
    }
    fn count(&self) -> usize {
        300
    }
    fn user(&self, id: u32) -> Option<String> {
        (10_000..10_300).contains(&id).then(|| "app".into())
    }
    fn elsewhere(&self) -> bool {
        false
    }
    fn kill(&self, _: u32) {}
}

/// A client that takes nothing: who began to send it a list.
struct Deaf(Arc<AtomicU32>);

#[async_trait]
impl Sink for Deaf {
    async fn columns(&mut self, _: &[Column]) -> Result<()> {
        self.0.fetch_add(1, Relaxed);
        Ok(())
    }
    async fn rows(&mut self, _: &[Vec<Value>]) -> Result<()> {
        std::future::pending().await
    }
    async fn done(&mut self, _: &Done) -> Result<()> {
        Ok(())
    }
}

/// Until `so`, but no longer than somebody in the queue would stay there.
async fn until(what: &str, so: impl Fn() -> bool) {
    let began = Instant::now();
    while !so() {
        assert!(began.elapsed() < Duration::from_secs(20), "not in time: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Of lists that nobody reads sixteen get in on a full node, and KILL still does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_crowd_of_lists_gets_in_sixteen_at_a_time() {
    let all = Budget::new(Share { node: 512 << 20, owner: 128 << 20, database: 16 << 20 });
    let n = Node::beside(&all, "a", Some(Arc::new(Asleep))).await;
    let mut kills = n.session(Some("test")).await;
    // (What a database's first statement reads is kept.)
    run(&mut kills, "DO 1").await;
    let mut crowd = Vec::new();
    for _ in 0..40 {
        crowd.push(n.session(Some("test")).await);
    }
    let mut others = n.room.0.nothing(&n.room.who());
    others.must_grow(1 << 30);
    let full = n.room.0.held();
    let began = Arc::new(AtomicU32::new(0));
    let crowd: Vec<_> = crowd.into_iter().map(|mut s| {
        let mut sink = Deaf(began.clone());
        tokio::spawn(async move { s.execute(b"SHOW PROCESSLIST", &mut sink).await.map_err(|e| e.code) })
    }).collect();
    until("sixteen got in", || began.load(Relaxed) >= 16).await;
    let asked = Instant::now();
    assert!(run(&mut kills, "KILL QUERY 1000000").await.starts_with("1094"));
    assert!(asked.elapsed() < Duration::from_secs(5));
    // The next were asked, as any statement is. Who goes makes room for others.
    until("the others were refused", || crowd.iter().filter(|c| c.is_finished()).count() >= 24).await;
    assert_eq!(began.load(Relaxed), 16);
    // (Each entry is short, whatever the client said of itself: a hundred attributes are some five KB.)
    let of_each = (n.room.0.held() - full) / 16 / 340;
    assert!((100..400).contains(&of_each), "{of_each} bytes for each connection");
    crowd.iter().for_each(|c| c.abort());
    for c in futures::future::join_all(crowd).await {
        assert!(matches!(c, Err(_) | Ok(Err(1041))), "{c:?}");
    }
    assert!(run(&mut kills, "SHOW PROCESSLIST").await.lines().count() > 300);
    // (It has a warning that this one is old, until its next statement.)
    run(&mut kills, "DO 1").await;
    assert_eq!(n.room.0.held(), full, "nothing of them stays");
}
