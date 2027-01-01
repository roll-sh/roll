//! Workers of a program with rolld's allocator, which reserves far more than it uses: they start, and have the memory that they're
//! promised. (It fails on Linux only: gVisor doesn't know RLIMIT_DATA.)

mod common;

use sqlite_worker::*;

#[global_allocator]
static MIMALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

test_worker!();

#[tokio::test]
async fn workers_of_a_program_with_another_allocator() {
    let db = Db::open(&Pool::new(Config::new(Program::test())), common::database().await, |_| {}).unwrap();
    let mut c = db.connect().await.unwrap();
    let sort = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 60) SELECT sum(length(b)) FROM (SELECT randomblob(1000000) AS b FROM s ORDER BY b)";
    let a = c.execute(Statement::new(sort, vec![]), Bounds { read_only: true, time_ms: 20_000, answer_bytes: 1 << 20, truncate: false }).await.unwrap();
    assert_eq!(a.rows, [[Value::Integer(60_000_000)]]);
}

/// What its workers hold of their own, in MB, as the kernel says it. (gVisor doesn't.)
fn really() -> Vec<usize> {
    let of = |p: std::path::PathBuf| {
        std::fs::read_to_string(p.join("cmdline")).ok().filter(|c| c.starts_with("roll-sqlite-workers"))?;
        let said = std::fs::read_to_string(p.join("statm")).ok()?;
        let n: Vec<usize> = said.split(' ').filter_map(|n| n.trim().parse().ok()).collect();
        Some(((n[1] - n[2]) * 4096) >> 20)
    };
    std::fs::read_dir("/proc").unwrap().flatten().filter_map(|e| of(e.path())).collect()
}

/// A worker that is given all that a database may have, by many connections with large values, isn't taken for one that holds more than it may,
/// nor is one that gave it back: this allocator keeps some for a while, and sets addresses aside for each thread.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_that_gave_much_back_goes_on() {
    use std::time::{Duration, Instant};
    const BOUNDS: Bounds = Bounds { read_only: false, time_ms: 20_000, answer_bytes: 32 << 20, truncate: false };
    let pool = Pool::new(Config::new(Program::test()));
    let db = Db::open(&pool, common::database().await, |_| {}).unwrap();
    let mut c = db.connect().await.unwrap();
    c.execute(Statement::new("CREATE TABLE t(id INTEGER PRIMARY KEY, b)", vec![]), BOUNDS).await.unwrap();
    for round in 0..2 {
        let mut all = tokio::task::JoinSet::new();
        for id in 0..24i64 {
            let db = db.clone();
            all.spawn(async move {
                let mut c = db.connect().await.unwrap();
                let value = vec![id as u8; (8 + id as usize % 3 * 4) << 20 >> 1];
                for (sql, args) in [("INSERT OR REPLACE INTO t VALUES (?, ?)", vec![Value::Integer(id), Value::Blob(value)]), ("SELECT b FROM t WHERE id = ?", vec![Value::Integer(id)])] {
                    let began = Instant::now();
                    loop {
                        assert!(began.elapsed() < Duration::from_secs(60), "{sql}: busy for a minute");
                        match c.execute(Statement::new(sql, args.clone()), BOUNDS).await {
                            Ok(_) => break,
                            Err(Error::Sql(e)) if code_name(e.code) == "SQLITE_BUSY" => tokio::time::sleep(Duration::from_millis(20)).await,
                            Err(e) => panic!("{sql}: {e}"),
                        }
                    }
                }
            });
        }
        while !all.is_empty() {
            let most = (pool.held() >> 20, really());
            if let Ok(done) = tokio::time::timeout(Duration::from_millis(200), all.join_next()).await {
                done.unwrap().unwrap();
            }
            println!("round {round}: {} MB counted, {:?} MB there", most.0, most.1);
        }
        let began = Instant::now();
        while began.elapsed() < Duration::from_millis(2500) {
            c.execute(Statement::new("SELECT 1", vec![]), BOUNDS).await.unwrap();
            tokio::time::sleep(Duration::from_millis(5)).await;
            if began.elapsed().as_millis() % 500 < 6 {
                println!("quiet: {} MB counted, {:?} MB there", pool.held() >> 20, really());
            }
        }
    }
}
