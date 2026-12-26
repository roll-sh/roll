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
