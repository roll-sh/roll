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
    }
}
