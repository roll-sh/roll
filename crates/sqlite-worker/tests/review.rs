//! rv-worker's third look: each test says what should hold, and fails where it doesn't. (The earlier ones are in `bounds.rs`.)

mod common;

use sqlite_worker::*;
use std::sync::Arc;
use std::time::Duration;

test_worker!();

const BOUNDS: Bounds = Bounds { read_only: false, time_ms: 20_000, answer_bytes: 32 << 20, truncate: true };

/// The fleet's 4 GB node, as rolld sizes it.
fn small_node() -> Arc<Pool> {
    let mut cfg = Config::new(Program::test());
    cfg.warm = Duration::ZERO;
    cfg.memory = Share { node: 316 << 20, owner: 158 << 20, database: 128 << 20 };
    Pool::new(cfg)
}

async fn open(pool: &Arc<Pool>, owner: &str) -> Arc<Db> {
    Db::open_of(pool, Who::new(owner, owner), common::database().await, |_| {}).unwrap()
}

/// An answer of `rows` times 1 MB, as its client still reads it: its connection is given back.
async fn answer(db: &Arc<Db>, rows: usize, time_ms: u64) -> Result<Answer, String> {
    let mut c = db.connect().await.map_err(|e| e.to_string())?;
    let sql = format!("WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < {rows}) SELECT zeroblob(750000) FROM s");
    c.execute(Statement::new(sql, vec![]), Bounds { time_ms, ..BOUNDS }).await.map_err(|e| e.to_string())
}

/// A. Two owners whose clients read slowly don't keep all the others from answers of 5 MB, nor of 1 MB.
#[tokio::test(flavor = "multi_thread")]
async fn two_slow_readers_leave_room_for_other_answers() {
    let pool = small_node();
    let (x, y) = (open(&pool, "x").await, open(&pool, "y").await);
    let held = (answer(&x, 28, 20_000).await.unwrap(), answer(&y, 28, 20_000).await.unwrap());
    let z = open(&pool, "z").await;
    let five = answer(&z, 5, 3000).await.map(|a| a.rows.len());
    println!("answers: two owners hold 28 MB each; a third's of 5 MB: {five:?}");
    // Others who want as much wait for it, and hold what is smaller meanwhile.
    let mut others = tokio::task::JoinSet::new();
    for i in 0..10 {
        let db = open(&pool, &format!("o{i}")).await;
        others.spawn(async move { answer(&db, 5, 12_000).await.map(|_| ()) });
    }
    tokio::time::sleep(Duration::from_secs(5)).await;
    let one = answer(&z, 1, 3000).await.map(|a| a.rows.len());
    println!("answers: with ten more owners waiting for 5 MB, one of 1 MB: {one:?}");
    let small = z.connect().await.unwrap().execute(Statement::new("SELECT 1", vec![]), BOUNDS).await.map(|a| a.rows.len());
    println!("answers: and SELECT 1: {small:?}");
    others.abort_all();
    drop(held);
    assert!(five.is_ok() && one.is_ok() && small.is_ok());
}

/// B. What one owner leaves of a 4 GB node for what others send. (Known: 16 MB isn't.)
#[tokio::test]
async fn what_one_owner_leaves_for_requests() {
    let pool = small_node();
    let mut held = vec![];
    let mut size = 64 << 20;
    while size >= 4 << 10 {
        match pool.memory().take(&Who::new("x", "x"), size) {
            Ok(h) => held.push(h),
            Err(_) => size /= 2,
        }
    }
    println!("requests: one owner holds {} MB", pool.memory().held() >> 20);
    for mb in [32, 16, 8, 4, 2, 1] {
        println!("requests: another's of {mb} MB: {:?}", pool.memory().take(&Who::new("y", "y"), mb << 20).map(|_| ()));
    }
    assert!(pool.memory().take(&Who::new("y", "y"), 1 << 20).is_ok());
}
