//! Who computes when several want to: a worker takes turns with others, and makes no room for nobody.
#![cfg(target_os = "linux")]

mod common;

use sqlite_worker::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

test_worker!();

static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const BOUNDS: Bounds = Bounds { read_only: false, time_ms: 30_000, answer_bytes: 32 << 20, truncate: false };
/// It never ends by itself, and is one that SQLite can stop.
const ENDLESS: &str = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s) SELECT count(*) FROM s";

/// Some hundred milliseconds of work.
const SOME: &str = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 1000000) SELECT count(*) FROM s";

fn pool(places: usize) -> Arc<Pool> {
    Pool::new(Config { warm: Duration::ZERO, cores: Cores::new(places), ..Config::new(Program::test()) })
}

/// A database of `owner`'s, and how many microseconds it worked.
async fn open(pool: &Arc<Pool>, owner: &str, name: &str) -> (Arc<Db>, Arc<AtomicU64>) {
    let worked = Arc::new(AtomicU64::new(0));
    let sum = worked.clone();
    let db = Db::open_of(pool, Who::new(owner, name), common::database().await, move |u| _ = sum.fetch_add(u.work_us, Relaxed)).unwrap();
    (db, worked)
}

async fn run(db: &Arc<Db>, sql: &str, time_ms: u64) -> Result<Answer, Error> {
    db.connect().await?.execute(Statement::new(sql, vec![]), Bounds { time_ms, ..BOUNDS }).await
}

/// `n` statements of `sql` at a time, until `go` is false.
fn busy(db: &Arc<Db>, sql: &'static str, n: usize, go: &Arc<AtomicBool>) -> Vec<tokio::task::JoinHandle<usize>> {
    (0..n)
        .map(|_| {
            let (db, go) = (db.clone(), go.clone());
            tokio::spawn(async move {
                let mut done = 0;
                while go.load(Relaxed) {
                    done += run(&db, sql, 30_000).await.is_ok() as usize;
                    if sql.contains("4000") {
                        tokio::time::sleep(Duration::from_millis(4)).await;
                    }
                }
                done
            })
        })
        .collect()
}

/// However many statements an owner has at work, and however many databases: another has as much. And one that has several gives each
/// of them the same.
#[tokio::test(flavor = "multi_thread")]
async fn owners_have_the_same_and_so_have_the_databases_of_one() {
    let _turn = TURN.lock().await;
    let pool = pool(1);
    let (go, mut all, mut worked) = (Arc::new(AtomicBool::new(true)), vec![], vec![]);
    for (owner, name, statements) in [("a", "a1", 6), ("a", "a2", 1), ("b", "b1", 1)] {
        let (db, w) = open(&pool, owner, name).await;
        run(&db, "SELECT 1", 30_000).await.unwrap();
        all.extend(busy(&db, SOME, statements, &go));
        worked.push(w);
    }
    let now = || worked.iter().map(|w| w.load(Relaxed) as f64 / 1e3).collect::<Vec<_>>();
    // (What they had before the first turns were taken is over.)
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let before = now();
    tokio::time::sleep(Duration::from_millis(3000)).await;
    let had: Vec<_> = now().iter().zip(before).map(|(n, b)| n - b).collect();
    go.store(false, Relaxed);
    futures::future::join_all(all).await;
    println!("milliseconds of work: a1 {:.0}, a2 {:.0}, b1 {:.0}", had[0], had[1], had[2]);
    let (a, b) = (had[0] + had[1], had[2]);
    assert!((0.3..0.7).contains(&(b / (a + b))), "{had:?}");
    assert!((0.25..0.75).contains(&(had[1] / a)), "{had:?}");
    // There is one place, so all of them together work for no more than one core, and leave little of it. (gVisor binds no process to a
    // core and stops one late. A busy machine gives less.)
    if !std::fs::read_to_string("/proc/version").unwrap_or_default().contains("gvisor") {
        assert!((1500.0..3600.0).contains(&(a + b)), "{had:?}");
    }
}

/// A database's short statements don't wait for its long ones to end, also while it takes turns with others: for a turn at most.
#[tokio::test(flavor = "multi_thread")]
async fn a_short_statement_waits_for_a_turn_and_not_for_the_long_ones() {
    let _turn = TURN.lock().await;
    let pool = pool(1);
    let (mut dbs, mut long) = (vec![], vec![]);
    for owner in ["a", "b", "c"] {
        let (db, _) = open(&pool, owner, owner).await;
        run(&db, "SELECT 1", 30_000).await.unwrap();
        long.extend((0..6).map(|_| {
            let db = db.clone();
            tokio::spawn(async move { run(&db, ENDLESS, 20_000).await.is_ok() })
        }));
        dbs.push(db);
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut took = vec![];
    for _ in 0..100 {
        let began = Instant::now();
        run(&dbs[0], "SELECT 1", 30_000).await.unwrap();
        took.push(began.elapsed());
        tokio::time::sleep(Duration::from_millis(3)).await;
    }
    long.iter().for_each(|l| l.abort());
    println!("a short one beside six long ones of its own database, and two others: {}", spread(took.clone()));
    took.sort();
    assert!(took[50] < Duration::from_millis(100) && took[99] < Duration::from_secs(1));
}

/// The workers' processes: they are children of this test's child, or were.
fn workers() -> Vec<(u32, char)> {
    let stat = |pid: u32| {
        let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let mut f = s.rsplit(')').next()?.split_whitespace();
        Some((f.next()?.chars().next()?, f.next()?.parse::<u32>().ok()?))
    };
    let me = std::process::id();
    let all = std::fs::read_dir("/proc").unwrap().flatten().filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok());
    all.filter_map(|pid| stat(pid).filter(|(_, parent)| stat(*parent).is_some_and(|(_, p)| p == me)).map(|(state, _)| (pid, state))).collect()
}

async fn until(what: &str, is: impl Fn() -> bool) {
    let began = Instant::now();
    while !is() {
        assert!(began.elapsed() < Duration::from_secs(2), "not {what}: {:?}", workers());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// A worker stands still while it has nothing to do. Whatever happens then, it goes on or it ends.
#[tokio::test(flavor = "multi_thread")]
async fn nobody_stays_stopped() {
    let _turn = TURN.lock().await;
    let pool = pool(1);
    let still = || matches!(workers()[..], [(_, 'T' | 't')]);
    let (db, worked) = open(&pool, "a", "a").await;

    // A statement goes on at once, as on any other worker, and so does the next writer when a transaction was dropped meanwhile.
    run(&db, "CREATE TABLE t(a)", 30_000).await.unwrap();
    until("standing still", still).await;
    let mut left = db.connect().await.unwrap();
    left.execute(Statement::new("BEGIN IMMEDIATE", vec![]), BOUNDS).await.unwrap();
    until("standing still", still).await;
    drop(left);
    let began = Instant::now();
    run(&db, "INSERT INTO t VALUES (1)", 30_000).await.unwrap();
    println!("a write after a transaction that was dropped: {:?}", began.elapsed());
    assert!(began.elapsed() < Duration::from_millis(500), "{:?}", began.elapsed());

    // Whatever looks after it ends in rolld: here, its whole runtime.
    let theirs = db.clone();
    let runtime = std::thread::spawn(move || {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        theirs.close();
        runtime
    })
    .join()
    .unwrap();
    until("ended", || workers().is_empty()).await;
    let (db, _) = open(&pool, "a", "b").await;
    let theirs = db.clone();
    runtime.spawn(async move { run(&theirs, "SELECT 1", 30_000).await.map(|_| ()) }).await.unwrap().unwrap();
    until("standing still", still).await;
    runtime.shutdown_background();
    until("going on", || workers().iter().all(|(_, s)| !matches!(s, 'T' | 't'))).await;
    // (The first may get the connection that went with that runtime.)
    if run(&db, "SELECT 1", 30_000).await.is_err() {
        run(&db, "SELECT 1", 30_000).await.unwrap();
    }
    until("standing still", still).await;

    // rolld ends, however: its nursery hears that, and ends (as if it were killed itself).
    let parent = std::fs::read_to_string(format!("/proc/{}/stat", workers()[0].0)).unwrap();
    let nursery: i32 = parent.rsplit(')').next().unwrap().split_whitespace().nth(1).unwrap().parse().unwrap();
    let worker = workers()[0].0;
    // (This test's own child, which nobody has reaped.)
    unsafe { libc::kill(nursery, libc::SIGKILL) };
    until("ended", || std::fs::read_to_string(format!("/proc/{worker}/stat")).map_or(true, |s| s.contains(") Z "))).await;
    drop(worked);
}

/// Whoever looks after a worker fails, while that has the only place: its place is free again, its statement ends in time, and its next
/// ones take turns as before. (From rv-worker.)
#[tokio::test(flavor = "multi_thread")]
async fn a_failure_in_what_looks_after_a_worker_stops_nobody() {
    let _turn = TURN.lock().await;
    let pool = pool(1);
    let (fails, a_worked) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
    let (now, sum) = (fails.clone(), a_worked.clone());
    let meter = move |u: Used| {
        sum.fetch_add(u.work_us, Relaxed);
        // (While a statement runs, only that task calls it.)
        assert!(u.work_us == 0 || !now.swap(false, Relaxed), "on purpose");
    };
    let a = Db::open_of(&pool, Who::new("a", "a"), common::database().await, meter).unwrap();
    let (b, b_worked) = open(&pool, "b", "b").await;
    let both = async |ms: u64| {
        let (x, y) = (a.clone(), b.clone());
        [tokio::spawn(async move { run(&x, ENDLESS, ms).await.is_err() }), tokio::spawn(async move { run(&y, ENDLESS, ms).await.is_err() })]
    };
    for _ in 0..2 {
        let running = both(1500).await;
        tokio::time::sleep(Duration::from_millis(700)).await;
        fails.store(true, Relaxed);
        for r in running {
            assert!(tokio::time::timeout(Duration::from_secs(10), r).await.expect("it ends").unwrap());
        }
        assert!(!fails.load(Relaxed), "it didn't fail");
        let began = Instant::now();
        run(&a, "SELECT 1", 30_000).await.unwrap();
        run(&b, "SELECT 1", 30_000).await.unwrap();
        assert!(began.elapsed() < Duration::from_secs(1), "{:?}", began.elapsed());
        let running = both(3000).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let before = [&a_worked, &b_worked].map(|w| w.load(Relaxed) as f64);
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let [x, y] = [&a_worked, &b_worked].map(|w| w.load(Relaxed) as f64);
        let (x, y) = (x - before[0], y - before[1]);
        println!("after a failure: a {:.0} ms, b {:.0} ms of work", x / 1e3, y / 1e3);
        assert!((0.25..0.75).contains(&(x / (x + y))), "{x} {y}");
        for r in running {
            assert!(r.await.unwrap());
        }
    }
}

/// What a statement waits for its turn is no work, and isn't taken off its time either. It ends when that is over all the same, and
/// so does one whose client or whose database is gone while it stands still.
#[tokio::test(flavor = "multi_thread")]
async fn waiting_for_a_turn_is_no_work_and_no_time_and_ends() {
    let _turn = TURN.lock().await;
    let pool = pool(1);
    let ((a, _), (b, worked), (c, _)) = (open(&pool, "a", "a1").await, open(&pool, "b", "b1").await, open(&pool, "c", "c1").await);
    for db in [&a, &b, &c] {
        run(db, "SELECT 1", 30_000).await.unwrap();
    }
    let go = Arc::new(AtomicBool::new(true));
    let others = [busy(&a, SOME, 1, &go), busy(&c, SOME, 1, &go)].into_iter().flatten().collect::<Vec<_>>();
    tokio::time::sleep(Duration::from_millis(300)).await;
    worked.store(0, Relaxed);
    let began = Instant::now();
    let ended = run(&b, ENDLESS, 1000).await;
    let (took, work) = (began.elapsed(), worked.load(Relaxed) / 1000);
    println!("of 1 s: {work} ms of work in {} ms", took.as_millis());
    assert!(matches!(&ended, Err(Error::Sql(e)) if e.message.contains("ran longer")), "{ended:?}");
    // (A third of the time would be 333 ms.)
    assert!(took >= Duration::from_millis(1300) && took < Duration::from_millis(3500), "{took:?}");
    assert!((450..1500).contains(&work), "{work} ms");

    // One whose rows nobody asks for (a cursor) keeps to its time as well.
    let mut cursor = b.connect().await.unwrap();
    worked.store(0, Relaxed);
    cursor.start(Statement::new(ENDLESS, vec![]), Bounds { time_ms: 500, ..BOUNDS }).await.unwrap();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let work = worked.load(Relaxed) / 1000;
    assert!((100..800).contains(&work), "unheard: {work} ms");
    drop(cursor);

    // (Whoever gives several statements a time together hears of it.)
    let mut conn = b.connect().await.unwrap();
    // (It had nothing for two seconds, so the first may have what the others had meanwhile.)
    for _ in 0..2 {
        conn.execute(Statement::new(SOME, vec![]), BOUNDS).await.unwrap();
    }
    assert!(conn.waited() >= Duration::from_millis(20));
    drop(conn);

    let _ = tokio::time::timeout(Duration::from_millis(500), run(&b, ENDLESS, 30_000)).await;
    tokio::time::timeout(Duration::from_secs(3), b.idle(Duration::ZERO)).await.expect("one whose client left goes on");
    let left = tokio::spawn({
        let b = b.clone();
        async move { run(&b, ENDLESS, 30_000).await.is_err() }
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    b.close();
    assert!(tokio::time::timeout(Duration::from_secs(2), left).await.expect("one whose database was closed goes on").unwrap());
    go.store(false, Relaxed);
    futures::future::join_all(others).await;
}

fn spread(mut took: Vec<Duration>) -> String {
    took.sort();
    let at = |p: f64| took[((took.len() - 1) as f64 * p) as usize].as_secs_f64() * 1e3;
    format!("p50 {:.1} ms, p99 {:.1} ms, longest {:.1} ms, of {}", at(0.5), at(0.99), at(1.0), took.len())
}

/// Measures, on two cores: `FAIR_PLACES=1000` is without turns.
#[ignore = "measures"]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_an_owner_has_beside_another() {
    let places = std::env::var("FAIR_PLACES").ok().and_then(|s| s.parse().ok()).unwrap_or(2);
    let secs = Duration::from_secs(4);
    let pool = pool(places);
    let (b, b_worked) = open(&pool, "b", "b1").await;
    run(&b, "CREATE TABLE t(id INTEGER PRIMARY KEY, v TEXT)", 30_000).await.unwrap();
    run(&b, "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 1000) INSERT INTO t SELECT i, hex(randomblob(50)) FROM s", 30_000).await.unwrap();
    let asks = [("small", "SELECT v FROM t WHERE id = 7"), ("medium", "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 300000) SELECT count(*) FROM s")];
    let one = async |sql: &str| {
        let (mut took, until) = (vec![], Instant::now() + secs);
        while Instant::now() < until {
            let began = Instant::now();
            run(&b, sql, 30_000).await.unwrap();
            took.push(began.elapsed());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        took
    };
    for (what, sql) in asks {
        println!("FAIR {places} places, B {what} alone: {}", spread(one(sql).await));
    }
    // (The second kind is in its own way: the threads of a process share what makes random numbers and memory.)
    let hex = "SELECT sum(hex(randomblob(500000)) LIKE '%0%1%2%3%4%5%6%7%8%9%A%B%C%D%E%F%Z') FROM (WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 100) SELECT i FROM s)";
    // (The third are many databases that each do less than a tenth of a core.)
    let little = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 4000) SELECT count(*) FROM s";
    for (databases, each, sql_of_a, kind) in [(1, 32, SOME, "count"), (8, 4, SOME, "count"), (8, 4, hex, "hex"), (31, 1, little, "little")] {
        let (go, mut long, mut worked) = (Arc::new(AtomicBool::new(true)), vec![], vec![]);
        for n in 0..databases {
            let (a, w) = open(&pool, "a", &format!("a{n}")).await;
            long.extend(busy(&a, sql_of_a, each, &go));
            worked.push(w);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        for (what, sql) in asks {
            let sum = || worked.iter().map(|w| w.load(Relaxed)).sum::<u64>() as f64;
            let (a, b, began) = (sum(), b_worked.load(Relaxed) as f64, Instant::now());
            let took = spread(one(sql).await);
            let of = |us: f64| us / began.elapsed().as_micros() as f64;
            println!("FAIR {places} places, B {what} beside {databases} databases of A with {each} {kind} each: {took}; cores: A {:.2}, B {:.2}", of(sum() - a), of(b_worked.load(Relaxed) as f64 - b));
        }
        go.store(false, Relaxed);
        futures::future::join_all(long).await;
    }
}

/// The memory of its own that this test's largest worker has, in MB.
fn held() -> u64 {
    let status = |pid: &str, what: &str| std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?.lines().find_map(|l| l.strip_prefix(what)?.split_whitespace().next()?.parse::<u64>().ok());
    let me = u64::from(std::process::id());
    let all = std::fs::read_dir("/proc").unwrap().flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| n.parse::<u32>().is_ok());
    all.filter(|pid| status(pid, "PPid:").and_then(|p| status(&p.to_string(), "PPid:")) == Some(me)).filter_map(|pid| status(&pid, "RssAnon:")).max().unwrap_or(0) >> 10
}

/// Measures, on two cores: what an owner who is alone loses by turns, what its short statements wait beside long ones of the same
/// database, and what those hold.
#[ignore = "measures"]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_an_owner_has_alone() {
    let places = std::env::var("FAIR_PLACES").ok().and_then(|s| s.parse().ok()).unwrap_or(2);
    let pool = pool(places);
    let go = Arc::new(AtomicBool::new(true));
    let (mut long, mut worked) = (vec![], vec![]);
    for n in 0..8 {
        let (a, w) = open(&pool, "a", &format!("a{n}")).await;
        long.extend(busy(&a, SOME, 4, &go));
        worked.push(w);
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    let sum = || worked.iter().map(|w| w.load(Relaxed)).sum::<u64>() as f64;
    let (before, began) = (sum(), Instant::now());
    tokio::time::sleep(Duration::from_secs(4)).await;
    println!("OWN {places} places, 8 databases of A with 4 each, alone: {:.3} cores", (sum() - before) / began.elapsed().as_micros() as f64);
    go.store(false, Relaxed);
    futures::future::join_all(long).await;

    let sorts = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 1000000) SELECT i FROM s ORDER BY random() LIMIT 1 OFFSET 999999";
    for (kind, sql) in [("count", SOME), ("sort", sorts)] {
        for others in [0, 1, 3, 8] {
            let (go, mut long) = (Arc::new(AtomicBool::new(true)), vec![]);
            let (a, _) = open(&pool, "own", "own").await;
            run(&a, "SELECT 1", 30_000).await.unwrap();
            let empty = held();
            long.extend(busy(&a, sql, 28, &go));
            for n in 0..others {
                long.extend(busy(&open(&pool, &format!("o{n}"), "o").await.0, SOME, 28, &go));
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
            let (began, mut took, mut most) = (Instant::now(), vec![], 0);
            while began.elapsed() < Duration::from_secs(4) {
                let one = Instant::now();
                run(&a, "SELECT 1", 30_000).await.unwrap();
                took.push(one.elapsed());
                most = most.max(held());
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            println!("OWN {places} places, A small beside its own 28 ({kind}), and {others} others with 28: {}; {most} MB held, {empty} without them", spread(took));
            go.store(false, Relaxed);
            futures::future::join_all(long).await;
        }
    }
}
