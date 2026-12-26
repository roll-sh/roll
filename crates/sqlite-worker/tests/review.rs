//! rv-worker's second review: each test says what should hold, and fails where it doesn't. (The first review's are in `bounds.rs`.)

mod common;

use sqlite_worker::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

test_worker!(worker_main_with(probe));

/// Code of a tenant's in the worker: it ends its request itself, and says what that cost.
fn probe(_: &str) -> String {
    let mut message = vec![6u8, 1, 2, 0, 1, 0, 0, 0];
    for _ in 0..2 {
        message.extend([0xff; 9]);
        message.push(1);
    }
    let mut frame = (message.len() as u32).to_le_bytes().to_vec();
    frame.extend(0u32.to_le_bytes());
    frame.extend(message);
    // (The first connection's socket is number 0.)
    unsafe { libc::write(0, frame.as_ptr() as *const _, frame.len()) };
    std::thread::sleep(Duration::from_millis(500));
    String::new()
}

const BOUNDS: Bounds = Bounds { read_only: false, time_ms: 60_000, answer_bytes: 32 << 20, truncate: true };

fn pool() -> Arc<Pool> {
    let mut cfg = Config::new(Program::test());
    cfg.warm = Duration::ZERO;
    Pool::new(cfg)
}

async fn run(c: &mut Conn, sql: &str) -> Result<Answer, Error> {
    c.execute(Statement::new(sql, vec![]), BOUNDS).await
}

/// A. A worker has the memory that `Limits` promise it. (Fails on Linux only: gVisor doesn't know RLIMIT_DATA, which the 36 stacks
/// of 16 MB fill.)
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_has_the_memory_it_is_promised() {
    let db = Db::open(&pool(), common::database().await, |_| {}).unwrap();
    let mut c = db.connect().await.unwrap();
    let a = run(&mut c, "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 60) SELECT sum(length(b)) FROM (SELECT randomblob(1000000) AS b FROM s ORDER BY b)").await;
    println!("memory: sorting 60 MB of 128: {:?}", a.as_ref().map(|a| a.rows.clone()));
    assert!(a.is_ok());
}

/// B. Answers that are too many at once fail alone: a transaction beside them goes on.
#[tokio::test(flavor = "multi_thread")]
async fn a_full_budget_costs_nobody_else_their_transaction() {
    let db = Db::open(&pool(), common::database().await, |_| {}).unwrap();
    let mut beside = db.connect().await.unwrap();
    run(&mut beside, "CREATE TABLE t(n)").await.unwrap();
    run(&mut beside, "BEGIN IMMEDIATE").await.unwrap();
    run(&mut beside, "INSERT INTO t VALUES (1)").await.unwrap();
    let mut all = tokio::task::JoinSet::new();
    for _ in 0..16 {
        let db = db.clone();
        all.spawn(async move {
            let mut c = db.connect().await.map_err(|e| e.to_string())?;
            let a = run(&mut c, "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 7) SELECT zeroblob(3000000) FROM s").await;
            a.map(|a| a.rows.len()).map_err(|e| e.to_string())
        });
    }
    let mut said = std::collections::BTreeMap::<String, usize>::new();
    while let Some(r) = all.join_next().await {
        *said.entry(format!("{:?}", r.unwrap())).or_default() += 1;
    }
    println!("budget: 16 answers of 28 MB at once: {said:?}");
    let end = run(&mut beside, "COMMIT").await.map(|_| ()).map_err(|e| e.to_string());
    println!("budget: the transaction beside them: {end:?}");
    assert!(end.is_ok());
}

/// C. What a worker says a request cost is bounded by what it can have done.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_cannot_write_its_own_bill() {
    let billed = Arc::new(AtomicU64::new(0));
    let sum = billed.clone();
    let db = Db::open(&pool(), common::database().await, move |u| {
        sum.fetch_max(u.rows_read, Relaxed);
    })
    .unwrap();
    let mut c = db.connect().await.unwrap();
    let r = run(&mut c, "SELECT roll_probe('')").await.map(|_| ()).map_err(|e| e.to_string());
    let billed = billed.load(Relaxed);
    println!("bill: {r:?}; {billed} rows read, which sqlite-control counts as {}", billed as i64);
    assert!(billed < 1 << 40);
}
