//! rv-worker's: what a busy owner's small statements wait for when others, who had less than their share for some seconds, begin
//! something long all at once.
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

async fn open(pool: &Arc<Pool>, owner: &str) -> (Arc<Db>, Arc<AtomicU64>) {
    let worked = Arc::new(AtomicU64::new(0));
    let sum = worked.clone();
    let db = Db::open_of(pool, Who::new(owner, owner), common::database().await, move |u| _ = sum.fetch_add(u.work_us, Relaxed)).unwrap();
    run(&db, "SELECT 1", 30_000).await.unwrap();
    (db, worked)
}

/// How long statements took that began in between, sorted.
fn between(took: &[(Instant, Duration)], from: Instant, to: Instant) -> Vec<f64> {
    let mut all: Vec<_> = took.iter().filter(|(at, _)| *at >= from && *at < to).map(|(_, t)| t.as_secs_f64() * 1e3).collect();
    all.sort_by(f64::total_cmp);
    all
}

/// `others` owners who each want some 40 % of a core (more than the quarter from which on they ask for places), in short statements with short pauses, beside one who has long ones.
async fn waits(places: usize, others: usize) -> f64 {
    let pool = Pool::new(Config { warm: Duration::ZERO, cores: Cores::new(places), ..Config::new(Program::test()) });
    let (a, a_worked) = open(&pool, "a").await;
    let mut all = vec![];
    for n in 0..others {
        all.push(open(&pool, &format!("b{n}")).await);
    }
    // How many rows take 20 ms of work here.
    let (db, worked) = &all[0];
    let before = worked.load(Relaxed);
    run(db, "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 1000000) SELECT count(*) FROM s", 30_000).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let rows = 20_000_000_000 / (worked.load(Relaxed) - before).max(1);
    let short = format!("WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < {rows}) SELECT count(*) FROM s");

    let (bursts, over) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
    let long: Vec<_> = (0..4).map(|_| tokio::spawn({ let a = a.clone(); async move { run(&a, ENDLESS, 14_000).await.is_err() } })).collect();
    let small: Vec<_> = all.iter().map(|(b, _)| {
        let (b, bursts, short) = (b.clone(), bursts.clone(), short.clone());
        tokio::spawn(async move {
            while !bursts.load(Relaxed) {
                run(&b, &short, 30_000).await.unwrap();
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            _ = run(&b, ENDLESS, 6000).await;
        })
    }).collect();
    let probe = tokio::spawn({
        let (a, over) = (a.clone(), over.clone());
        async move {
            let mut took = vec![];
            let mut conn = a.connect().await.unwrap();
            while !over.load(Relaxed) {
                let at = Instant::now();
                conn.execute(Statement::new("SELECT 1", vec![]), BOUNDS).await.unwrap();
                took.push((at, at.elapsed()));
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            took
        }
    });
    let (began, had) = (Instant::now(), all.iter().map(|(_, w)| w.load(Relaxed)).sum::<u64>());
    tokio::time::sleep(Duration::from_millis(6000)).await;
    let (burst, a_had) = (Instant::now(), a_worked.load(Relaxed));
    let small_had = (all.iter().map(|(_, w)| w.load(Relaxed)).sum::<u64>() - had) as f64 / 6e6 / others as f64;
    bursts.store(true, Relaxed);
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let a_first = (a_worked.load(Relaxed) - a_had) as f64 / 1e3;
    tokio::time::sleep(Duration::from_millis(4000)).await;
    let end = Instant::now();
    over.store(true, Relaxed);
    let took = probe.await.unwrap();
    for t in long {
        t.await.unwrap();
    }
    for t in small {
        t.await.unwrap();
    }
    let (steady, after) = (between(&took, began + Duration::from_secs(1), burst), between(&took, burst - Duration::from_millis(50), end));
    let at = |v: &[f64], p: f64| v.get(((v.len().max(1) - 1) as f64 * p) as usize).copied().unwrap_or(f64::NAN);
    println!(
        "OWED {places} places, {others} others of {small_had:.2} cores each: a small statement of the busy one's p99 {:.0} ms, longest {:.0} ms; once the others begin something long p50 {:.0} ms, longest {:.0} ms, and the busy one worked {a_first:.0} ms in the first second",
        at(&steady, 0.99), at(&steady, 1.0), at(&after, 0.5), at(&after, 1.0)
    );
    at(&after, 1.0)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_had_little_doesnt_stop_a_busy_one_for_seconds() {
    let mut longest = vec![];
    for (places, others) in [(1, 1), (2, 2)] {
        longest.push(waits(places, others).await);
    }
    // (With what they had lately as the rule it was up to 500 ms on gVisor. Two seconds is what somebody may be owed.)
    assert!(longest.iter().all(|l| *l < 1200.0), "{longest:?} ms");
}
