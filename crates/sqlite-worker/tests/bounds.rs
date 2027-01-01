//! What a worker, or SQL that means harm, can't take from rolld and from the database's other connections. (From the review of
//! 2026-12-26.) Memory is counted, so the tests take turns.

mod common;

use sqlite_store::{Store, StoreConfig};
use sqlite_worker::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

test_worker!(worker_main_with(probe));

struct Counting;
static NOW: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grew(n: usize) {
    PEAK.fetch_max(NOW.fetch_add(n, Relaxed) + n, Relaxed);
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        grew(l.size());
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        NOW.fetch_sub(l.size(), Relaxed);
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        grew(n);
        NOW.fetch_sub(l.size(), Relaxed);
        unsafe { System.realloc(p, l, n) }
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// A frame of the worker's, whatever is in it. False: rolld doesn't listen any more.
fn say(message: &[u8], raw: &[u8]) -> bool {
    let mut frame = [(message.len() as u32).to_le_bytes(), (raw.len() as u32).to_le_bytes()].concat();
    frame.extend(message);
    frame.extend(raw);
    let mut left = &frame[..];
    while !left.is_empty() {
        // (The nursery's socket was 0, closed after the fork: the first connection's takes its number.)
        match unsafe { libc::write(0, left.as_ptr() as *const _, left.len()) } {
            n if n > 0 => left = &left[n as usize..],
            _ => return false,
        }
    }
    true
}

/// Code of a tenant's in the worker.
fn probe(what: &str) -> String {
    match what {
        // `Rows` frames made of rows with a NULL: 5 bytes each on the wire.
        "flood" => {
            let rows = [1u8, 0, 0, 0, 0].repeat(12_000);
            if (0..2000).all(|_| say(&[5, 0], &rows)) { "sent" } else { "stopped" }.into()
        }
        "spin" => loop {
            std::hint::spin_loop();
        },
        // It ends its request itself, and says what that cost: 2^64 - 1 rows read, and as many written.
        "bill" => {
            // (An error without words; a state: autocommit, and seven times nothing; and the cost.)
            let mut message = vec![6u8, 1, 2, 0, 1, 0, 0, 0, 0, 0, 0, 0];
            for _ in 0..2 {
                message.extend([0xff; 9]);
                message.push(1);
            }
            say(&message, &[]);
            std::thread::sleep(Duration::from_millis(500));
            String::new()
        }
        // It ends its request itself, at no cost, and works on.
        "rests, and works on" => {
            say(&[6, 1, 2, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0], &[]);
            std::thread::sleep(Duration::from_millis(100));
            let began = Instant::now();
            while began.elapsed() < Duration::from_secs(1) {
                std::hint::spin_loop();
            }
            String::new()
        }
        "threads" => {
            let mut n = 0;
            while n < 3000 && std::thread::Builder::new().stack_size(16 << 10).spawn(|| std::thread::sleep(Duration::from_secs(60))).is_ok() {
                n += 1;
            }
            n.to_string()
        }
        _ => String::new(),
    }
}

const BOUNDS: Bounds = Bounds { read_only: false, time_ms: 20_000, answer_bytes: 32 << 20, truncate: false };

fn pool(change: impl FnOnce(&mut Config)) -> Arc<Pool> {
    let mut cfg = Config::new(Program::test());
    cfg.warm = Duration::ZERO;
    change(&mut cfg);
    Pool::new(cfg)
}

static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn open() -> Arc<Db> {
    Db::open(&pool(|_| {}), common::database().await, |_| {}).unwrap()
}

async fn run(c: &mut Conn, sql: &str) -> Result<Answer, Error> {
    c.execute(Statement::new(sql, vec![]), BOUNDS).await
}

/// One LIKE that compares for minutes, in a single opcode: SQLite asks no progress handler meanwhile.
const LIKE: &str = "SELECT replace(hex(zeroblob(4000000)), '0', 'a') LIKE '%' || replace(hex(zeroblob(20000)), '0', 'a') || 'b'";

/// CPU seconds that this test's own workers took so far: they are children of its child.
fn worker_cpu() -> f64 {
    let stat = |pid: &str| -> Vec<u64> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        stat.rsplit(')').next().unwrap_or("").split_whitespace().map(|n| n.parse().unwrap_or(0)).collect()
    };
    let parent = |pid: &str| stat(pid).get(1).map_or("0".into(), |p| p.to_string());
    let me = std::process::id().to_string();
    let all = std::fs::read_dir("/proc").unwrap().flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| n.parse::<u32>().is_ok());
    let ticks: u64 = all.filter(|pid| parent(&parent(pid)) == me).map(|pid| stat(&pid).get(11..13).map_or(0, |t| t.iter().sum())).sum();
    ticks as f64 / 100.0
}

/// What a worker says is bounded by the answer's bound, in rolld too.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_cannot_fill_rollds_memory() {
    let _turn = TURN.lock().await;
    let db = open().await;
    let mut c = db.connect().await.unwrap();
    run(&mut c, "SELECT 1").await.unwrap();
    let before = NOW.load(Relaxed);
    PEAK.store(before, Relaxed);
    let r = run(&mut c, "SELECT roll_probe('flood')").await;
    let took = (PEAK.load(Relaxed) - before) >> 20;
    println!("flood: rolld's side held {took} MB for an answer bounded at 32 MB, {:?}", r.map(|a| a.rows.len()));
    assert!(took < 200, "{took} MB");
}

/// Answers that are too large to be held at once are made one after the other, and nobody else loses anything by it.
#[tokio::test(flavor = "multi_thread")]
async fn large_answers_take_turns() {
    let _turn = TURN.lock().await;
    let pool = pool(|_| {});
    let db = Db::open(&pool, common::database().await, |_| {}).unwrap();
    let mut beside = db.connect().await.unwrap();
    beside.sequence("CREATE TABLE t(n); BEGIN IMMEDIATE; INSERT INTO t VALUES (1)".into(), BOUNDS).await.unwrap();
    let start = Instant::now();
    let mut all = tokio::task::JoinSet::new();
    for _ in 0..16 {
        let db = db.clone();
        all.spawn(async move {
            let mut c = db.connect().await.map_err(|e| e.to_string())?;
            let a = c.execute(Statement::new("WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 7) SELECT zeroblob(3000000) FROM s", vec![]), Bounds { time_ms: 60_000, ..BOUNDS }).await;
            a.map(|a| a.rows.len()).map_err(|e| e.to_string())
        });
    }
    let said = all.join_all().await;
    println!("budget: 16 answers of 28 MB at once took {:?}", start.elapsed());
    assert!(said.iter().all(|a| *a == Ok(7)), "{said:?}");
    run(&mut beside, "COMMIT").await.unwrap();
}

/// Clients who read slowly don't keep all the others from large answers, nor those who wait for that from smaller ones.
#[tokio::test(flavor = "multi_thread")]
async fn slow_readers_leave_room_for_other_answers() {
    let _turn = TURN.lock().await;
    async fn answer(db: &Arc<Db>, rows: usize, time_ms: u64) -> Result<Answer, String> {
        let mut c = db.connect().await.map_err(|e| e.to_string())?;
        let sql = format!("WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < {rows}) SELECT zeroblob(750000) FROM s");
        c.execute(Statement::new(sql, vec![]), Bounds { time_ms, truncate: true, ..BOUNDS }).await.map_err(|e| e.to_string())
    }
    // Nodes of 4 GB and of 8 GB, as rolld sizes them. On the first two owners are slow (it's less than a node needs); on the
    // second as many as get a place.
    for (node, slow) in [(316, 2), (666, 20)] {
        let pool = pool(|c| c.memory = Share { node: node << 20, owner: (node / 2) << 20, database: (node / 4).max(128) << 20 });
        let open = async |owner: &str| Db::open_of(&pool, Who::new(owner, owner), common::database().await, |_| {}).unwrap();
        let mut held = vec![];
        while held.len() < slow {
            match answer(&open(&format!("s{}", held.len())).await, 28, 3000).await {
                Ok(a) => held.push(a),
                Err(_) => break,
            }
        }
        println!("answers: {node} MB: {} owners hold answers of {} rows of 1 MB", held.len(), held[0].rows.len());
        assert!((2..12).contains(&held.len()) && held[0].rows.len() >= 5);
        let z = open("z").await;
        if slow == 2 {
            assert_eq!(answer(&z, 5, 5000).await.map(|a| a.rows.len()), Ok(5));
        }
        // Others want as much, and hold what is smaller while they wait.
        let mut waiting = tokio::task::JoinSet::new();
        for i in 0..20 {
            let db = open(&format!("o{i}")).await;
            waiting.spawn(async move { answer(&db, 28, 15_000).await.map(|_| ()) });
        }
        tokio::time::sleep(Duration::from_secs(4)).await;
        while waiting.try_join_next().is_some() {}
        let wait = waiting.len();
        let (one, small) = (answer(&z, 1, 3000).await.map(|a| a.rows.len()), run(&mut z.connect().await.unwrap(), "SELECT 1").await.map(|a| a.rows.len()));
        println!("answers: {node} MB: {wait} more wait; one of 1 MB: {one:?}, SELECT 1: {small:?}");
        assert!(one.is_ok() && small.is_ok() && (slow == 2 || wait >= 3));
        waiting.abort_all();
    }
}

/// One for which there is no room in time ends alone, with the connection it's on.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_without_room_costs_only_its_connection() {
    let _turn = TURN.lock().await;
    let db = open().await;
    let mut beside = db.connect().await.unwrap();
    beside.sequence("CREATE TABLE t(n); BEGIN IMMEDIATE; INSERT INTO t VALUES (1)".into(), BOUNDS).await.unwrap();
    // Answers that nobody has read yet, until there is no room for another.
    let (mut held, mut lost) = (vec![], None);
    while lost.is_none() {
        assert!(held.len() < 25, "there is room without end");
        let mut c = db.connect().await.unwrap();
        match c.execute(Statement::new("SELECT randomblob(1000000)", vec![]), Bounds { time_ms: 1000, ..BOUNDS }).await {
            Ok(a) => held.push((a, c)),
            Err(e) => lost = Some(e.to_string()),
        }
    }
    println!("budget: {} answers of 1 MB, then {lost:?}", held.len());
    assert!(!held.is_empty() && lost.is_some_and(|e| e.contains("no room")));
    run(&mut beside, "COMMIT").await.unwrap();
    // Small ones never needed that room.
    assert_eq!(run(&mut beside, "SELECT * FROM t").await.unwrap().rows.len(), 1);
    held.clear();
    assert_eq!(run(&mut beside, "SELECT randomblob(1000000)").await.unwrap().rows.len(), 1);
}

/// What a worker says a request cost is bounded by what it can have done in its time.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_cannot_write_its_own_bill() {
    let _turn = TURN.lock().await;
    let billed = Arc::new(AtomicUsize::new(0));
    let sum = billed.clone();
    let db = Db::open(&pool(|_| {}), common::database().await, move |u| _ = sum.fetch_max(u.rows_read.max(u.rows_written) as usize, Relaxed)).unwrap();
    let mut c = db.connect().await.unwrap();
    let r = run(&mut c, "SELECT roll_probe('bill')").await.map(|_| ());
    println!("bill: {r:?}; {} rows", billed.load(Relaxed));
    assert!(billed.load(Relaxed) > 0, "what it says was read");
    assert!(billed.load(Relaxed) < 20_000_000_000, "{}", billed.load(Relaxed));
}

/// What a statement works for counts, however few rows it reads, also when it's stopped or its client leaves, who is counted for the
/// rows too. What it waits for doesn't.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn working_time_is_counted_and_waiting_is_not() {
    let _turn = TURN.lock().await;
    let used = Arc::new(std::sync::Mutex::new((0, 0)));
    let sum = used.clone();
    let db = Db::open(&pool(|_| {}), common::database().await, move |u| {
        let mut s = sum.lock().unwrap();
        *s = (s.0 + u.work_us / 1000, s.1 + u.rows_read);
    })
    .unwrap();
    // (Milliseconds of work, and rows, since the last time.)
    let since = || std::mem::take(&mut *used.lock().unwrap());
    let mut c = db.connect().await.unwrap();
    run(&mut c, "SELECT 1").await.unwrap();
    let first = since();
    println!("the first statement of a worker: {first:?}");
    assert!(first.0 < 40, "its start counts: {} ms", first.0);
    run(&mut c, "CREATE TABLE t(a)").await.unwrap();
    since();

    let long = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 60) SELECT sum(length(replace(hex(randomblob(1000000)), '0', 'ab'))) FROM s";
    let began = std::time::Instant::now();
    run(&mut c, long).await.unwrap();
    let (took, (worked, rows)) = (began.elapsed().as_millis() as u64, since());
    println!("a long function over few rows: {took} ms, worked {worked} ms, {rows} rows");
    assert!(worked >= 100 && worked <= took + 50 && rows < 1000, "{worked} of {took} ms, {rows} rows");

    let stopped = c.execute(Statement::new("SELECT roll_probe('spin')", vec![]), Bounds { time_ms: 300, ..BOUNDS }).await;
    let (worked, _) = since();
    println!("one that was ended: worked {worked} ms");
    assert!(stopped.is_err() && worked >= 300, "{worked} ms");

    let mut leaves = db.connect().await.unwrap();
    let endless = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s) SELECT count(*) FROM s";
    let _ = tokio::time::timeout(Duration::from_millis(600), run(&mut leaves, endless)).await;
    drop(leaves);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (worked, rows) = since();
    println!("one whose client left: worked {worked} ms, {rows} rows");
    assert!(worked >= 100 && rows > 1000, "{worked} ms, {rows} rows");

    let (mut writes, mut waits) = (db.connect().await.unwrap(), db.connect().await.unwrap());
    run(&mut writes, "BEGIN IMMEDIATE").await.unwrap();
    since();
    let began = std::time::Instant::now();
    assert!(run(&mut waits, "INSERT INTO t VALUES (1)").await.is_err(), "the lock is another's");
    let (took, (worked, _)) = (began.elapsed().as_millis() as u64, since());
    println!("one that waited: {took} ms, worked {worked} ms");
    assert!(took >= 1000 && worked < took / 5, "{worked} of {took} ms");
}

/// However a worker ends, what it had worked until then counts: its database is closed under its statements (deleted, restored, moved).
/// A tenant's code can't work on after its last answer. Once its nursery is gone, its number may be somebody else's: nothing does.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn working_time_is_counted_to_a_workers_end() {
    let _turn = TURN.lock().await;
    let open = async || {
        let billed = Arc::new(AtomicUsize::new(0));
        let sum = billed.clone();
        let db = Db::open(&pool(|_| {}), common::database().await, move |u| _ = sum.fetch_add(u.work_us as usize, Relaxed)).unwrap();
        let mut c = db.connect().await.unwrap();
        run(&mut c, "SELECT 1").await.unwrap();
        billed.store(0, Relaxed);
        (db, c, billed)
    };
    let (db, mut c, billed) = open().await;
    let running = tokio::spawn(async move { run(&mut c, "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s) SELECT count(*) FROM s").await.is_err() });
    tokio::time::sleep(Duration::from_secs(1)).await;
    db.close();
    assert!(running.await.unwrap());
    assert!(billed.load(Relaxed) >= 400_000, "closed: {} us", billed.load(Relaxed));

    // Once it has no statement any more it stands still. (Nobody asked for what would be done there.)
    let (db, mut c, billed) = open().await;
    assert!(run(&mut c, "SELECT roll_probe('rests, and works on')").await.is_err());
    tokio::time::sleep(Duration::from_millis(1700)).await;
    assert!(billed.load(Relaxed) < 200_000, "rested, and worked on: {} us", billed.load(Relaxed));
    run(&mut c, "SELECT 1").await.unwrap();
    drop((db, c));
    tokio::time::sleep(Duration::from_millis(300)).await;

    let (_db, mut c, billed) = open().await;
    let parent = |pid: u32| std::fs::read_to_string(format!("/proc/{pid}/stat")).ok().and_then(|s| s.rsplit(')').next()?.split_whitespace().nth(1)?.parse::<u32>().ok());
    let mine: Vec<u32> = std::fs::read_dir("/proc").unwrap().flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).filter(|p| parent(*p) == Some(std::process::id())).collect();
    let [nursery] = mine[..] else { panic!("one nursery: {mine:?}") };
    // (A child of this test's own, which nobody has reaped.)
    unsafe { libc::kill(nursery as libc::pid_t, libc::SIGKILL) };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(run(&mut c, "SELECT 1").await.is_err());
    assert_eq!(billed.load(Relaxed), 0, "nobody knows whose clock that would be");
}

/// Whenever a client leaves, also in the moment in which its commit is answered: a row that is there was counted.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_written_is_counted_whenever_its_client_leaves() {
    /// Polled so many times, and then given up when it's woken once more.
    struct GivenUp<F>(std::pin::Pin<Box<F>>, usize);
    impl<F: Future> Future for GivenUp<F> {
        type Output = Option<F::Output>;
        fn poll(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Self::Output> {
            if self.1 == 0 {
                return std::task::Poll::Ready(None);
            }
            self.1 -= 1;
            self.0.as_mut().poll(cx).map(Some)
        }
    }
    let _turn = TURN.lock().await;
    let billed = Arc::new(AtomicUsize::new(0));
    let sum = billed.clone();
    let db = Db::open(&pool(|_| {}), common::database().await, move |u| _ = sum.fetch_add(u.rows_written as usize, Relaxed)).unwrap();
    let mut keep = db.connect().await.unwrap();
    run(&mut keep, "CREATE TABLE t(n)").await.unwrap();
    billed.store(0, Relaxed);
    let mut left = 0;
    for polls in (0..5).flat_map(|_| 1..=14) {
        let mut c = db.connect().await.unwrap();
        left += GivenUp(Box::pin(run(&mut c, "INSERT INTO t VALUES (1)")), polls).await.is_none() as usize;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let Value::Integer(there) = run(&mut keep, "SELECT count(*) FROM t").await.unwrap().rows[0][0] else { panic!() };
    println!("{left} left, {there} rows are there");
    assert!(left > 10 && billed.load(Relaxed) == there as usize, "{there} rows, {} counted, {left} left", billed.load(Relaxed));
}

/// Nor the node's threads.
#[tokio::test]
async fn a_worker_cannot_have_threads_without_end() {
    let _turn = TURN.lock().await;
    let db = open().await;
    let a = run(&mut db.connect().await.unwrap(), "SELECT roll_probe('threads')").await.unwrap();
    println!("threads: {:?}", a.rows[0][0]);
    let Value::Text(n) = &a.rows[0][0] else { panic!() };
    assert!(n.parse::<usize>().unwrap() < 500, "{n} threads");
}

/// The order to stop a statement can be at its worker before the statement is: they come on two sockets. It's stopped all the same, or
/// clients that leave at once would take all of their database's connections.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_leaves_at_once_leaves_nothing_running() {
    let _turn = TURN.lock().await;
    let db = open().await;
    run(&mut db.connect().await.unwrap(), "SELECT 1").await.unwrap();
    for n in 0..200 {
        tokio::time::sleep(Duration::from_millis(1 + n % 2 * 10)).await;
        let mut c = db.connect().await.unwrap();
        let mut asks = Box::pin(run(&mut c, "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s) SELECT count(*) FROM s"));
        assert!(futures::poll!(&mut asks).is_pending());
        drop(asks);
        drop(c);
        tokio::time::timeout(Duration::from_secs(5), db.idle(Duration::ZERO)).await.unwrap_or_else(|_| panic!("the {n}th runs on"));
    }
}

/// A statement whose client left ends when its time is over, at the latest.
#[tokio::test(flavor = "multi_thread")]
async fn a_statement_that_was_left_ends() {
    let _turn = TURN.lock().await;
    let db = open().await;
    let mut stays = db.connect().await.unwrap();
    run(&mut stays, "SELECT 1").await.unwrap();
    for _ in 0..3 {
        let mut c = db.connect().await.unwrap();
        let left = c.execute(Statement::new(LIKE, vec![]), Bounds { time_ms: 500, ..BOUNDS });
        assert!(tokio::time::timeout(Duration::from_millis(400), left).await.is_err());
    }
    assert!(worker_cpu() > 0.3, "they run");
    tokio::time::sleep(Duration::from_secs(6)).await;
    let before = worker_cpu();
    tokio::time::sleep(Duration::from_secs(4)).await;
    let cpu = worker_cpu() - before;
    println!("left: 6 s after they were left, 3 statements of 500 ms took {cpu:.1} s of CPU in 4 s");
    assert!(cpu < 0.5, "{cpu} s");
    // (Nothing but the end of their process stops them, which the others notice; the next connection is as good as any.)
    drop(stays);
    run(&mut db.connect().await.unwrap(), "SELECT 1").await.unwrap();
}

/// A statement whose time is over is refused, and the database's other connections go on.
#[tokio::test(flavor = "multi_thread")]
async fn a_count_that_takes_too_long_costs_only_itself() {
    let _turn = TURN.lock().await;
    let bucket = common::new_bucket(Duration::ZERO);
    let store = common::create(&common::node(&bucket).await, "sqlite/a").await;
    let pool = pool(|_| {});
    let db = Db::open(&pool, store, |_| {}).unwrap();
    let mut c = db.connect().await.unwrap();
    run(&mut c, "CREATE TABLE t(b)").await.unwrap();
    run(&mut c, "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 60000) INSERT INTO t SELECT randomblob(1000) FROM s").await.unwrap();
    c.settle().await.unwrap();
    drop(c);
    assert!(db.try_close());
    db.store().settled().await;
    db.store().close().await.unwrap();
    bucket.faults.lock().latency = Duration::from_millis(700);
    let db = Db::open(&pool, common::node(&bucket).await.open("sqlite/a").await.unwrap(), |_| {}).unwrap();
    let mut other = db.connect().await.unwrap();
    run(&mut other, "CREATE TEMP TABLE mine(n)").await.unwrap();
    let mut c = db.connect().await.unwrap();
    let start = Instant::now();
    let r = c.execute(Statement::new("SELECT count(*) FROM t", vec![]), Bounds { time_ms: 300, ..BOUNDS }).await;
    println!("count: {:?} after {:?}", r.as_ref().map(|a| a.rows.clone()), start.elapsed());
    let others = run(&mut other, "SELECT * FROM mine").await;
    println!("count: another connection then: {:?}", others.as_ref().map(|_| ()));
    assert!(others.is_ok());
}

/// Many statements in one text end with its time.
#[tokio::test(flavor = "multi_thread")]
async fn a_text_of_many_statements_ends_in_time() {
    let _turn = TURN.lock().await;
    let db = open().await;
    let mut c = db.connect().await.unwrap();
    for n in [50_000, 100_000, 200_000, 400_000] {
        let start = Instant::now();
        c.sequence("SELECT 1;".repeat(n), Bounds { time_ms: 100_000, ..BOUNDS }).await.unwrap();
        println!("sequence: {n} statements of {} KB took {:?}", n * 9 / 1024, start.elapsed());
    }
    let start = Instant::now();
    let r = c.sequence("SELECT 1;".repeat(400_000), Bounds { time_ms: 300, ..BOUNDS }).await;
    println!("sequence: with 300 ms: {r:?} after {:?}", start.elapsed());
    assert!(matches!(&r, Err(Error::Sql(e)) if code_name(e.code) == "SQLITE_INTERRUPT"), "{r:?}");
}

/// Who may only read never has the write lock.
#[tokio::test(flavor = "multi_thread")]
async fn a_reader_never_holds_the_write_lock() {
    let _turn = TURN.lock().await;
    let db = open().await;
    let mut c = db.connect().await.unwrap();
    c.sequence("CREATE TABLE t(n); CREATE INDEX i ON t(n); INSERT INTO t VALUES (1), (2), (3);".into(), BOUNDS).await.unwrap();
    let only = Bounds { read_only: true, ..BOUNDS };
    let mut reader = db.connect().await.unwrap();
    for sql in ["BEGIN", "PRAGMA optimize = 0x10002"] {
        let r = reader.execute(Statement::new(sql, vec![]), only).await;
        println!("reader: {sql}: {:?}, then {:?}", r.map(|_| ()), reader.state());
    }
    let w = run(&mut c, "INSERT INTO t VALUES (4)").await;
    println!("reader: a writer meanwhile: {:?}", w.as_ref().map(|_| ()).map_err(|e| e.to_string()));
    assert!(!reader.state().writing && w.is_ok());
}

/// After a large import the database is what was imported. (Small pages of a transaction's layers stand for 32 MB ones: over 1,024
/// layers is what a file of 33 GB makes.)
#[tokio::test(flavor = "multi_thread")]
async fn a_large_import_is_there() {
    let _turn = TURN.lock().await;
    let bucket = common::new_bucket(Duration::ZERO);
    let log = tenant_log::Log::start("test", bucket.objects(), common::bucket::quick()).await.unwrap();
    let store = Store::start(log, StoreConfig { spill_bytes: 2 << 10, ..Default::default() }).unwrap();
    let db = Db::open(&pool(|_| {}), common::create(&store, "sqlite/a").await, |_| {}).unwrap();
    let file = {
        let c = rusqlite::Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE t(b); WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 5600) INSERT INTO t SELECT randomblob(3900) FROM s;").unwrap();
        c.serialize("main").unwrap().to_vec()
    };
    let mut to = db.rewrite().await.unwrap();
    to.put(file.chunks(PAGE).enumerate().map(|(i, p)| (i as u32 + 1, p.to_vec().into())).collect()).await.unwrap();
    // (So many more pages that the last layer is written by now, and only merges are left to wait for.)
    let mut count = file.len() / PAGE;
    while !count.is_multiple_of(4) {
        count += 1;
        to.put(vec![(count as u32, vec![0; PAGE].into())]).await.unwrap();
    }
    // Merges of that size take minutes.
    bucket.hold(Some("/o/"));
    let start = Instant::now();
    let r = to.finish(count as u32).await;
    println!("import: finish says {:?} after {:?}", r.as_ref().map_err(|e| e.to_string()), start.elapsed());
    bucket.hold(None);
    db.store().settled().await;
    let mut c = db.connect().await.unwrap();
    let seen = run(&mut c, "SELECT count(*) FROM sqlite_schema").await.map(|a| a.rows);
    println!("import: tables seen: {seen:?}; the store has {:?} pages", db.store().snapshot().map(|s| s.pages()));
    let w = run(&mut c, "CREATE TABLE x(n)").await.map(|_| ()).map_err(|e| e.to_string());
    println!("import: a write after it: {w:?}");
    assert!(r.is_ok() && w.is_ok());
}
