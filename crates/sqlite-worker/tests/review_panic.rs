//! rv-worker's: whoever looks after a worker's turns fails (a panic), while the worker has the only place.
#![cfg(target_os = "linux")]

mod common;

use sqlite_worker::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

test_worker!();

const BOUNDS: Bounds = Bounds { read_only: false, time_ms: 30_000, answer_bytes: 32 << 20, truncate: false };
const ENDLESS: &str = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s) SELECT count(*) FROM s";

async fn run(db: &Arc<Db>, sql: &str, time_ms: u64) -> Result<Answer, Error> {
    db.connect().await?.execute(Statement::new(sql, vec![]), Bounds { time_ms, ..BOUNDS }).await
}

/// How many workers aren't stopped now: they are children of this test's child.
fn going() -> usize {
    let stat = |pid: u32| {
        let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let mut f = s.rsplit(')').next()?.split_whitespace();
        Some((f.next()?.chars().next()?, f.next()?.parse::<u32>().ok()?))
    };
    let me = std::process::id();
    let all = std::fs::read_dir("/proc").unwrap().flatten().filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok());
    all.filter_map(|pid| stat(pid).filter(|(_, parent)| stat(*parent).is_some_and(|(_, p)| p == me))).filter(|(s, _)| !matches!(s, 'T' | 't')).count()
}

/// The meter is called by that task alone while a statement runs: it panics there once. The place is free again, the worker goes on,
/// and from its next statement on the two owners share as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_panic_in_what_looks_after_a_worker_stops_nobody() {
    let pool = Pool::new(Config { warm: Duration::ZERO, cores: Cores::new(1), ..Config::new(Program::test()) });
    let (fails, failed) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU64::new(0)));
    let (a_had, b_had) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
    let a = {
        let (fails, failed, had) = (fails.clone(), failed.clone(), a_had.clone());
        Db::open_of(&pool, Who::new("a", "a"), common::database().await, move |u| {
            had.fetch_add(u.work_us, Relaxed);
            if u.work_us > 0 && fails.swap(false, Relaxed) {
                failed.fetch_add(1, Relaxed);
                panic!("on purpose");
            }
        })
        .unwrap()
    };
    let b = {
        let had = b_had.clone();
        Db::open_of(&pool, Who::new("b", "b"), common::database().await, move |u| _ = had.fetch_add(u.work_us, Relaxed)).unwrap()
    };
    run(&a, "SELECT 1", 30_000).await.unwrap();
    run(&b, "SELECT 1", 30_000).await.unwrap();
    let both = async |ms: u64| {
        let (x, y) = (a.clone(), b.clone());
        let (x, y) = (tokio::spawn(async move { run(&x, ENDLESS, ms).await }), tokio::spawn(async move { run(&y, ENDLESS, ms).await }));
        (x, y)
    };
    // What each works in 2 s beside the other, and how often a worker was seen going while the other did too.
    let share = async |what: &str| {
        let (x, y) = both(3500).await;
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let before = (a_had.load(Relaxed), b_had.load(Relaxed));
        let (mut looks, mut two) = (0, 0);
        let began = Instant::now();
        while began.elapsed() < Duration::from_millis(2000) {
            looks += 1;
            two += (going() > 1) as usize;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let (had_a, had_b) = ((a_had.load(Relaxed) - before.0) as f64 / 1e3, (b_had.load(Relaxed) - before.1) as f64 / 1e3);
        println!("{what}: a {had_a:.0} ms, b {had_b:.0} ms, both going at {two} of {looks} looks");
        _ = tokio::time::timeout(Duration::from_secs(15), async { (x.await, y.await) }).await.expect("both end");
        (had_a, had_b, two as f64 / looks as f64)
    };
    let mut without = vec![];
    for _ in 0..3 {
        without.push(share("without a panic").await);
    }
    for round in 0..3 {
        // Both take turns, and then a's fails.
        let (x, y) = both(2000).await;
        tokio::time::sleep(Duration::from_millis(1000)).await;
        fails.store(true, Relaxed);
        let ended = tokio::time::timeout(Duration::from_secs(15), async { (x.await.unwrap(), y.await.unwrap()) }).await.expect("both end");
        assert!(ended.0.is_err() && ended.1.is_err(), "{ended:?}");
        assert_eq!(failed.load(Relaxed), round + 1, "it failed");

        // The next ones are answered, and share as before.
        let began = Instant::now();
        run(&a, "SELECT 1", 30_000).await.unwrap();
        run(&b, "SELECT 1", 30_000).await.unwrap();
        println!("the next after a panic: {:?}", began.elapsed());
        assert!(began.elapsed() < Duration::from_secs(1));
        let (had_a, had_b, two) = share("after a panic").await;
        assert!((0.25..0.75).contains(&(had_a / (had_a + had_b))), "{had_a} {had_b}");
        let most = without.iter().map(|w| w.2).fold(0.0, f64::max);
        assert!(two <= most + 0.15, "both go at once more often: {two:.2}, and {most:.2} without a panic");
    }
}
