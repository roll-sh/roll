//! rv-worker: a statement whose client leaves at once is stopped at once, whatever its worker does just then.

mod common;

use sqlite_worker::*;
use std::time::{Duration, Instant};

test_worker!();

const BOUNDS: Bounds = Bounds { read_only: false, time_ms: 6_000, answer_bytes: 32 << 20, truncate: false };
const ENDLESS: &str = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s) SELECT count(*) FROM s";

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_leaves_at_once_leaves_nothing_running() {
    for (what, pause) in [("the worker is at work or just was", 1), ("nothing ran for a while", 20)] {
        let mut cfg = Config::new(Program::test());
        cfg.warm = Duration::ZERO;
        let db = Db::open(&Pool::new(cfg), common::database().await, |_| {}).unwrap();
        db.connect().await.unwrap().execute(Statement::new("SELECT 1", vec![]), BOUNDS).await.unwrap();
        let (mut late, mut all) = (0, 0);
        let until = Instant::now() + Duration::from_secs(22);
        while all < 150 && Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(pause)).await;
            let mut c = db.connect().await.unwrap();
            // (The request is on its way, and that is all.)
            let mut asks = Box::pin(c.execute(Statement::new(ENDLESS, vec![]), BOUNDS));
            assert!(futures::poll!(&mut asks).is_pending());
            if all % 2 == 1 {
                tokio::time::sleep(Duration::from_micros(200)).await;
            }
            drop(asks);
            drop(c);
            let began = Instant::now();
            db.idle(Duration::ZERO).await;
            late += (began.elapsed() > Duration::from_secs(1)) as usize;
            all += 1;
        }
        println!("leaves: {what}: {late} of {all} ran on for more than a second");
        assert_eq!((late, all), (0, 150));
    }
}

/// Many leave at the same time, each on a connection of its own, some on its first request and some later.
#[tokio::test(flavor = "multi_thread")]
async fn many_that_leave_at_once_leave_nothing_running() {
    let mut cfg = Config::new(Program::test());
    cfg.warm = Duration::ZERO;
    let db = Db::open(&Pool::new(cfg), common::database().await, |_| {}).unwrap();
    for round in 0..40 {
        let all: Vec<_> = (0..16)
            .map(|n| {
                let db = db.clone();
                tokio::spawn(async move {
                    let mut c = db.connect().await.unwrap();
                    if n % 2 == 0 {
                        c.execute(Statement::new("SELECT 1", vec![]), BOUNDS).await.unwrap();
                    }
                    let mut asks = Box::pin(c.execute(Statement::new(ENDLESS, vec![]), BOUNDS));
                    let _ = futures::poll!(&mut asks);
                    if n % 4 > 1 {
                        tokio::time::sleep(Duration::from_micros(n * 40)).await;
                    }
                })
            })
            .collect();
        for a in all {
            a.await.unwrap();
        }
        tokio::time::timeout(Duration::from_secs(3), db.idle(Duration::ZERO)).await.unwrap_or_else(|_| panic!("round {round}: something runs on"));
    }
    println!("leaves: 640, 16 at a time: none ran on");
}

/// An order to stop is for one request: the next of the same connection isn't stopped, however late or early the order was read.
#[tokio::test(flavor = "multi_thread")]
async fn the_next_request_is_never_stopped() {
    let mut cfg = Config::new(Program::test());
    cfg.warm = Duration::ZERO;
    let db = Db::open(&Pool::new(cfg), common::database().await, |_| {}).unwrap();
    let mut c = db.connect().await.unwrap();
    let (mut stopped, mut done) = (0, 0);
    for n in 0..1500u64 {
        // (Some are over just as their time is.)
        let sql = format!("WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < {}) SELECT count(*) FROM s", 200 + n % 50 * 400);
        match c.execute(Statement::new(sql, vec![]), Bounds { time_ms: 1 + n % 3, ..BOUNDS }).await {
            Ok(_) => done += 1,
            Err(Error::Sql(e)) if e.message.contains("ran longer") => stopped += 1,
            Err(e) => panic!("{e}"),
        }
        let next = c.execute(Statement::new("SELECT 1", vec![]), BOUNDS).await;
        assert!(next.is_ok(), "the {n}th: {:?}", next.map(|_| ()));
    }
    println!("next: {stopped} stopped and {done} done, and 1500 after them all answered");
    assert!(stopped > 50 && done > 50);
}
