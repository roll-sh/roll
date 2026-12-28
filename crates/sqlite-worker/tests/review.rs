//! rv-worker on working time (7eeca157d6): says what should hold, and fails where it doesn't.
#![cfg(target_os = "linux")]

mod common;

use sqlite_worker::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

test_worker!(worker_main_with(probe));

/// Code of a tenant's in the worker: it ends its request by itself, at no cost, and works on for two seconds.
fn probe(what: &str) -> String {
    if what == "works on" || what == "rests, and works on" {
        // (`End`: an error without words, autocommit, and zeros.)
        let message = [6u8, 1, 2, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0];
        let mut frame = [(message.len() as u32).to_le_bytes(), [0; 4]].concat();
        frame.extend(message);
        unsafe { libc::write(0, frame.as_ptr() as *const _, frame.len()) };
        if what != "works on" {
            std::thread::sleep(Duration::from_millis(100));
        }
        let began = Instant::now();
        while began.elapsed() < Duration::from_secs(2) {
            std::hint::spin_loop();
        }
    }
    String::new()
}

const BOUNDS: Bounds = Bounds { read_only: false, time_ms: 20_000, answer_bytes: 32 << 20, truncate: false };
const ENDLESS: &str = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s) SELECT count(*) FROM s";
static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A database, and the working time it's billed, in microseconds.
async fn open() -> (Arc<Db>, Arc<AtomicU64>) {
    let mut cfg = Config::new(Program::test());
    cfg.warm = Duration::ZERO;
    let billed = Arc::new(AtomicU64::new(0));
    let sum = billed.clone();
    (Db::open(&Pool::new(cfg), common::database().await, move |u| _ = sum.fetch_add(u.work_us, Relaxed)).unwrap(), billed)
}

async fn run(c: &mut Conn, sql: &str) -> Result<Answer, Error> {
    c.execute(Statement::new(sql, vec![]), BOUNDS).await
}

/// A. A database that is closed under its statements (deleted, restored, moved) pays for what they had worked.
#[tokio::test(flavor = "multi_thread")]
async fn a_close_does_not_forgive_what_was_worked() {
    let _turn = TURN.lock().await;
    let (db, billed) = open().await;
    let mut conns = vec![];
    for _ in 0..2 {
        let mut c = db.connect().await.unwrap();
        run(&mut c, "SELECT 1").await.unwrap();
        conns.push(c);
    }
    let before = billed.load(Relaxed);
    let running: Vec<_> = conns.into_iter().map(|mut c| tokio::spawn(async move { run(&mut c, ENDLESS).await.map(|_| ()) })).collect();
    tokio::time::sleep(Duration::from_secs(2)).await;
    db.close();
    for r in running {
        println!("close: a statement hears {:?}", r.await.unwrap());
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let ms = (billed.load(Relaxed) - before) / 1000;
    println!("close: two statements worked for 2 s, billed {ms} ms");
    assert!(ms >= 1000, "{ms} ms");
}

/// B. A tenant's code that ends its request and works on pays for that too, also if nobody asks for anything after it.
#[tokio::test(flavor = "multi_thread")]
async fn work_after_the_last_answer_is_billed() {
    let _turn = TURN.lock().await;
    let (db, billed) = open().await;
    let mut c = db.connect().await.unwrap();
    run(&mut c, "SELECT 1").await.unwrap();
    let before = billed.load(Relaxed);
    let r = run(&mut c, "SELECT roll_probe('works on')").await.map(|_| ());
    println!("after: its request ends as {r:?}");
    drop(c);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(db.try_close(), "nobody uses it");
    let ms = (billed.load(Relaxed) - before) / 1000;
    println!("after: it worked on for 2 s, billed {ms} ms");
    assert!(ms >= 1000, "{ms} ms");
}

/// C. A client that leaves while its worker starts doesn't pay for the start.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_is_never_billed() {
    let _turn = TURN.lock().await;
    let (mut whole, mut left) = (vec![], vec![]);
    for wait in 0..16 {
        let (db, billed) = open().await;
        let mut c = db.connect().await.unwrap();
        run(&mut c, "SELECT 1").await.unwrap();
        whole.push(billed.load(Relaxed));
        drop(c);
        let (db, billed) = open().await;
        let mut c = db.connect().await.unwrap();
        let _ = tokio::time::timeout(Duration::from_micros(wait * 500), run(&mut c, "SELECT 1")).await;
        drop(c);
        tokio::time::sleep(Duration::from_millis(150)).await;
        left.push(billed.load(Relaxed));
    }
    println!("start: us of a first SELECT 1: {whole:?}\nstart: us of one whose client left early: {left:?}");
    let (whole, left) = (whole.into_iter().max().unwrap(), left.into_iter().max().unwrap());
    assert!(left <= whole * 2, "{left} us, against {whole}");
}

/// D. How long rolld doesn't notice that a nursery is gone, while its workers' numbers are free for others. (It only tells.)
#[tokio::test(flavor = "multi_thread")]
async fn a_dead_nursery_is_noticed_late() {
    let _turn = TURN.lock().await;
    let (db, billed) = open().await;
    let mut c = db.connect().await.unwrap();
    run(&mut c, "SELECT 1").await.unwrap();
    let parent = |pid: u32| std::fs::read_to_string(format!("/proc/{pid}/stat")).ok().and_then(|s| s.rsplit(')').next()?.split_whitespace().nth(1)?.parse::<u32>().ok());
    let children = |of: u32| std::fs::read_dir("/proc").unwrap().flatten().filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok()).filter(|p| parent(*p) == Some(of)).collect::<Vec<_>>();
    let [nursery] = children(std::process::id())[..] else { panic!("one nursery") };
    let workers = children(nursery);
    let before = billed.load(Relaxed);
    // (This test's own child, by its number.)
    unsafe { libc::kill(nursery as i32, libc::SIGKILL) };
    tokio::time::sleep(Duration::from_secs(3)).await;
    let there: Vec<bool> = workers.iter().map(|p| std::path::Path::new(&format!("/proc/{p}")).exists()).collect();
    println!("nursery: 3 s after its end its workers' numbers are still taken: {there:?}, and the connection is kept");
    let r = run(&mut c, "SELECT 1").await.map(|_| ());
    println!("nursery: then a request hears {r:?}, billed {} us", billed.load(Relaxed) - before);
}

/// Polls a future so many times. When it's woken once more it's given up, unpolled: as by a client that leaves in that moment.
struct GivenUp<F> {
    inner: std::pin::Pin<Box<F>>,
    polls: usize,
}

impl<F: Future> Future for GivenUp<F> {
    type Output = Option<F::Output>;
    fn poll(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Self::Output> {
        if self.polls == 0 {
            return std::task::Poll::Ready(None);
        }
        self.polls -= 1;
        self.inner.as_mut().poll(cx).map(Some)
    }
}

/// A database, and the rows it's billed: read, written.
async fn open_rows() -> (Arc<Db>, Arc<(AtomicU64, AtomicU64)>) {
    let mut cfg = Config::new(Program::test());
    cfg.warm = Duration::ZERO;
    let billed = Arc::new((AtomicU64::new(0), AtomicU64::new(0)));
    let sum = billed.clone();
    let meter = move |u: Used| {
        sum.0.fetch_add(u.rows_read, Relaxed);
        sum.1.fetch_add(u.rows_written, Relaxed);
    };
    (Db::open(&Pool::new(cfg), common::database().await, meter).unwrap(), billed)
}

/// E. Whenever a client leaves, a row that is there was billed.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_written_is_billed_whenever_its_client_leaves() {
    let _turn = TURN.lock().await;
    let (db, billed) = open_rows().await;
    let mut keep = db.connect().await.unwrap();
    run(&mut keep, "CREATE TABLE t(n)").await.unwrap();
    let mut lost = vec![];
    let (mut there, mut given_up) = (0, 0);
    for round in 0..12 {
        for polls in 1..=14 {
            let before = billed.1.load(Relaxed);
            let mut c = db.connect().await.unwrap();
            let r = GivenUp { inner: Box::pin(run(&mut c, "INSERT INTO t VALUES (1)")), polls }.await;
            given_up += r.is_none() as usize;
            drop(c);
            tokio::time::sleep(Duration::from_millis(30)).await;
            let Value::Integer(now) = run(&mut keep, "SELECT count(*) FROM t").await.unwrap().rows[0][0] else { panic!() };
            if now > there && billed.1.load(Relaxed) == before {
                lost.push((round, polls));
            }
            there = now;
        }
    }
    println!("written: {there} rows are there, {} were billed, {given_up} given up; not billed (round, polls): {lost:?}", billed.1.load(Relaxed));
    assert!(lost.is_empty(), "{lost:?}");
}

/// F. Wherever in the worker's frames a client leaves, what it had read is billed, and the connection's end isn't waited for in vain.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_read_is_billed_wherever_its_client_leaves() {
    let _turn = TURN.lock().await;
    let (db, billed) = open_rows().await;
    let mut keep = db.connect().await.unwrap();
    run(&mut keep, "CREATE TABLE t(n)").await.unwrap();
    run(&mut keep, "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 30000) INSERT INTO t SELECT i FROM s").await.unwrap();
    let (mut lost, mut late, mut given_up) = (vec![], vec![], 0);
    for polls in (1..40).chain((40..400).step_by(9)) {
        let before = billed.0.load(Relaxed);
        let mut c = db.connect().await.unwrap();
        let r = GivenUp { inner: Box::pin(run(&mut c, "SELECT n, randomblob(200) FROM t")), polls }.await;
        given_up += r.is_none() as usize;
        drop(c);
        let began = Instant::now();
        while billed.0.load(Relaxed) == before && began.elapsed() < Duration::from_secs(1) {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let rows = billed.0.load(Relaxed) - before;
        if rows == 0 {
            lost.push(polls);
        }
        if began.elapsed() > Duration::from_millis(500) {
            late.push(polls);
        }
    }
    println!("read: {given_up} given up; not billed after so many polls: {lost:?}; late: {late:?}");
    // (One that is given up at once may not have read anything.)
    assert!(lost.iter().all(|polls| *polls <= 3), "{lost:?}");
    run(&mut keep, "SELECT 1").await.unwrap();
}

/// G. (1240a52ac5) A tenant's code that rests for a moment when its request is over, and then works on, is looked after too.
#[tokio::test(flavor = "multi_thread")]
async fn work_after_a_rest_is_looked_after() {
    let _turn = TURN.lock().await;
    let (db, billed) = open().await;
    let mut c = db.connect().await.unwrap();
    run(&mut c, "SELECT 1").await.unwrap();
    let before = billed.load(Relaxed);
    let _ = run(&mut c, "SELECT roll_probe('rests, and works on')").await;
    tokio::time::sleep(Duration::from_millis(2600)).await;
    let ms = (billed.load(Relaxed) - before) / 1000;
    println!("rests: it worked on for 2 s with its connection open, seen {ms} ms");
    assert!(ms >= 1000, "{ms} ms");
}

/// H. (1240a52ac5) A statement whose rows nobody asks for (a cursor) works no longer than its time, if it never stood still.
#[tokio::test(flavor = "multi_thread")]
async fn a_statement_nobody_listens_to_keeps_its_time() {
    let _turn = TURN.lock().await;
    let (db, billed) = open().await;
    let mut c = db.connect().await.unwrap();
    run(&mut c, "SELECT 1").await.unwrap();
    let before = billed.load(Relaxed);
    c.start(Statement::new(ENDLESS, vec![]), Bounds { time_ms: 1500, ..BOUNDS }).await.unwrap();
    tokio::time::sleep(Duration::from_secs(5)).await;
    let ms = (billed.load(Relaxed) - before) / 1000;
    println!("unheard: a statement of 1500 ms worked for {ms} ms");
    assert!(ms <= 2000, "{ms} ms");
}

/// Databases of these owners on a node with one place.
async fn owners(names: &[&'static str]) -> Vec<Arc<Db>> {
    let pool = Pool::new(Config { warm: Duration::ZERO, cores: Cores::new(1), ..Config::new(Program::test()) });
    let mut all = vec![];
    for name in names {
        all.push(Db::open_of(&pool, Who::new(name, name), common::database().await, |_| {}).unwrap());
    }
    all
}

/// I. (53935d5dad) A worker without statements stands still. Whenever the next one comes, just before, while or after it's stopped, it
/// goes on: also if its owner needs a place for that, and if clients leave in the middle.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_that_rests_always_wakes() {
    let _turn = TURN.lock().await;
    for busy in [false, true] {
        let all = owners(&["a", "b"]).await;
        let go = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let mut others = vec![];
        if busy {
            // (Then both have had much, and need a place for whatever they do.)
            for db in &all {
                let (db, go) = (db.clone(), go.clone());
                others.push(tokio::spawn(async move {
                    while go.load(Relaxed) {
                        let mut c = db.connect().await.unwrap();
                        let _ = run(&mut c, "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 60000) SELECT count(*) FROM s").await;
                        drop(c);
                        tokio::time::sleep(Duration::from_millis(7)).await;
                    }
                }));
            }
        }
        let until = Instant::now() + Duration::from_secs(14);
        let clients: Vec<_> = (0..3u64)
            .map(|n| {
                let db = all[0].clone();
                tokio::spawn(async move {
                    let (mut done, mut longest, mut x) = (0, Duration::ZERO, 88172645463325252u64 + n * 7919);
                    while Instant::now() < until {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        // (Around the 5 ms after which a worker is looked at.)
                        tokio::time::sleep(Duration::from_micros(3000 + x % 6000)).await;
                        let mut c = db.connect().await.unwrap();
                        if x % 5 == 0 {
                            let _ = tokio::time::timeout(Duration::from_micros(x % 3000), run(&mut c, ENDLESS)).await;
                            continue;
                        }
                        let began = Instant::now();
                        tokio::time::timeout(Duration::from_secs(12), run(&mut c, "SELECT 1")).await.expect("it never woke").unwrap();
                        (done, longest) = (done + 1, longest.max(began.elapsed()));
                    }
                    (done, longest)
                })
            })
            .collect();
        for c in clients {
            let (done, longest) = c.await.unwrap();
            println!("rests, others busy: {busy}: {done} statements, the longest took {longest:?}");
            assert!(longest < Duration::from_secs(3), "{longest:?}");
        }
        go.store(false, Relaxed);
        for o in others {
            let _ = o.await;
        }
    }
}

/// J. Clients that vanish with a transaction open, while the worker rests, keep neither the write lock nor a thread.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_vanished_client_had_is_free_for_the_next() {
    let _turn = TURN.lock().await;
    let db = owners(&["a"]).await.remove(0);
    let mut c = db.connect().await.unwrap();
    run(&mut c, "CREATE TABLE t(n)").await.unwrap();
    drop(c);
    let mut longest = Duration::ZERO;
    for _ in 0..60 {
        let mut all = vec![];
        for n in 0..4 {
            let mut c = db.connect().await.unwrap();
            run(&mut c, if n == 0 { "BEGIN IMMEDIATE" } else { "BEGIN" }).await.unwrap();
            run(&mut c, if n == 0 { "INSERT INTO t VALUES (1)" } else { "SELECT count(*) FROM t" }).await.unwrap();
            all.push(c);
        }
        tokio::time::sleep(Duration::from_millis(12)).await;
        drop(all);
        tokio::time::sleep(Duration::from_millis(12)).await;
        let began = Instant::now();
        let mut c = db.connect().await.unwrap();
        run(&mut c, "INSERT INTO t VALUES (2)").await.unwrap();
        longest = longest.max(began.elapsed());
    }
    let mut c = db.connect().await.unwrap();
    let there = run(&mut c, "SELECT count(*), min(n) FROM t").await.unwrap().rows.remove(0);
    println!("vanished: 240 clients with a transaction open; the longest write after them took {longest:?}; there: {there:?}");
    assert!(longest < Duration::from_secs(2) && there == [Value::Integer(60), Value::Integer(2)], "{longest:?}, {there:?}");
}
