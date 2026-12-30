//! Review rv-engine: long texts in sets, groups and joins give the same answers whether they fit in memory or go to disk, and nothing of them stays.
//!
//! `cargo test --profile fleet -p mysql-engine --test rv_texts -- --nocapture`
#![cfg(not(debug_assertions))]

mod support;

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;
use std::time::Duration;
use support::Server;

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

const ROWS: usize = 60_000;

const QUERIES: &[&str] = &[
    "SELECT COUNT(*), SUM(CRC32(a)) FROM (SELECT DISTINCT l a FROM t) x",
    "SELECT COUNT(*), SUM(CRC32(a)) FROM (SELECT DISTINCT CONCAT(l, id % 40000) a FROM t) x",
    "SELECT COUNT(*), SUM(c), SUM(CRC32(m)), SUM(CRC32(n)) FROM (SELECT l, COUNT(*) c, MAX(b) m, MIN(b) n FROM t GROUP BY l) x",
    "SELECT COUNT(*), SUM(CRC32(a)) FROM (SELECT l a FROM t UNION SELECT CONCAT(l, '!') FROM t WHERE id > 20000) x",
    "SELECT COUNT(*), SUM(CRC32(a)) FROM (SELECT l a FROM t EXCEPT SELECT l FROM t WHERE id > 30000) x",
    "SELECT COUNT(*), SUM(CRC32(a)) FROM (SELECT l a FROM t INTERSECT SELECT l FROM t WHERE id > 30000) x",
    "SELECT COUNT(*), SUM(CRC32(x.l)), SUM(CRC32(y.b)), SUM(x.id * y.id) FROM t x JOIN t y ON x.l = y.l",
    "SELECT COUNT(*), COUNT(y.id), SUM(CRC32(y.l)) FROM t x LEFT JOIN t y ON x.l = y.l AND y.id > 40000",
    "SELECT COUNT(*), SUM(id) FROM t WHERE l IN (SELECT l FROM t WHERE id % 3 = 1)",
    "SELECT COUNT(DISTINCT l), COUNT(DISTINCT b, id) FROM t",
    "SELECT COUNT(*), SUM(d), SUM(CRC32(m)) FROM (SELECT g, COUNT(DISTINCT l) d, MAX(l) m FROM t GROUP BY g) x",
    "SELECT COUNT(*), SUM(CRC32(c)), SUM(LENGTH(c)) FROM (SELECT g, GROUP_CONCAT(l ORDER BY id DESC) c FROM t GROUP BY g) x",
    "SELECT COUNT(*), SUM(CRC32(c)), SUM(LENGTH(c)) FROM (SELECT g, GROUP_CONCAT(DISTINCT l ORDER BY l SEPARATOR '|') c FROM t GROUP BY g) x",
    "SELECT CRC32(c), LENGTH(c) FROM (SELECT GROUP_CONCAT(l ORDER BY id) c FROM t) x",
    "SELECT CRC32(c), LENGTH(c) FROM (SELECT GROUP_CONCAT(DISTINCT l ORDER BY l) c FROM t) x",
    "SELECT n, CRC32(c), LENGTH(c) FROM (SELECT id % 2 n, GROUP_CONCAT(l ORDER BY id) c FROM t GROUP BY id % 2 WITH ROLLUP) x ORDER BY n",
    "SELECT SUM(JSON_LENGTH(c)) FROM (SELECT JSON_ARRAYAGG(l) c FROM t GROUP BY g) x",
    "SELECT SUM(CRC32(x)), SUM(CRC32(y)) FROM (SELECT LAG(l, 3) OVER (ORDER BY id) x, MAX(l) OVER (PARTITION BY g ORDER BY id) y FROM t) q",
    "SELECT SUM(n * CRC32(l)) FROM (SELECT l, ROW_NUMBER() OVER (ORDER BY l, id) n FROM t) x",
    "WITH q AS (SELECT DISTINCT l a FROM t) SELECT COUNT(*), SUM(CRC32(x.a)), SUM(LENGTH(y.a)) FROM q x JOIN q y ON x.a = y.a",
    "SELECT COUNT(*), SUM(CRC32(l)) FROM t WHERE (g, l) IN (SELECT g, MAX(l) FROM t GROUP BY g)",
    "CREATE TABLE made SELECT l, MAX(b) m, COUNT(*) c FROM t WHERE id % 5 = 0 GROUP BY l", "SELECT COUNT(*), SUM(c), SUM(CRC32(l)), SUM(CRC32(m)) FROM made", "DROP TABLE made",
];

/// The answers with so much memory before a statement goes to disk, and the most on disk while each ran.
async fn answers(memory: usize) -> Vec<(String, u64)> {
    let s = Server::with(|o| o.statement_memory = memory).await;
    let mut c = s.connect(Some("test")).await;
    c.run("SET cte_max_recursion_depth = 1000000, group_concat_max_len = 100000000").await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, g INT, l VARCHAR(600), b TEXT)").await;
    for from in (0..ROWS).step_by(6_000) {
        let said = c.run(&format!("INSERT INTO t WITH RECURSIVE q AS (SELECT {} n UNION ALL SELECT n + 1 FROM q WHERE n < {}) SELECT n, n * 7919 % 2000, REPEAT(CONCAT('é', n % 35000, '-'), 30), IF(n % 500 = 0, REPEAT(CHAR(65 + n % 26), 9000), CONCAT('b', n % 38000)) FROM q", from + 1, from + 6_000)).await;
        assert_eq!(said, "ok 6000", "{said}");
    }
    let (most, most_disk, over) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
    let look = {
        let (work, most, most_disk, over) = (s.work.clone(), most.clone(), most_disk.clone(), over.clone());
        std::thread::spawn(move || while !over.load(Relaxed) {
            let (m, d) = work.used();
            most.fetch_max(m, Relaxed);
            most_disk.fetch_max(d, Relaxed);
            std::thread::sleep(Duration::from_millis(1));
        })
    };
    let (mut out, mut wrong) = (Vec::new(), Vec::new());
    for q in QUERIES {
        (most.store(0, Relaxed), most_disk.store(0, Relaxed));
        let said = c.run(q).await;
        let (m, d) = (most.load(Relaxed), most_disk.load(Relaxed));
        tokio::time::sleep(Duration::from_millis(20)).await;
        let left = s.work.used();
        println!("{:>3} MB may be kept: {:>4} MB held, {:>4} MB on disk: {}: {q}", memory >> 20, m >> 20, d >> 20, said.replace('\n', " / "));
        if left.0 > 1 << 20 || left.1 > 0 { wrong.push(format!("{left:?} stay of: {q}")); }
        out.push((said, d));
    }
    over.store(true, Relaxed);
    look.join().unwrap();
    assert!(wrong.is_empty(), "{wrong:#?}");
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn long_texts_are_the_same_from_disk() {
    let (small, large) = tokio::join!(tokio::spawn(answers(2 << 20)), tokio::spawn(answers(200 << 20)));
    let (small, large) = (small.unwrap(), large.unwrap());
    let differ: Vec<_> = QUERIES.iter().zip(small.iter().zip(&large)).filter(|(_, (a, b))| a.0 != b.0).collect();
    println!("{} statements went to disk with little memory, {} with much", small.iter().filter(|a| a.1 > 0).count(), large.iter().filter(|a| a.1 > 0).count());
    assert!(differ.is_empty(), "{differ:#?}");
}
