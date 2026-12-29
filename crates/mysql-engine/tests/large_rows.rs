//! Large rows, by every way a statement writes them: what is read is what was written, and what they take of the
//! node's memory on their way, beside themselves.

#[path = "support/mod.rs"]
mod support;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};
use support::{Client, Server};

struct Peak;
static LIVE: AtomicIsize = AtomicIsize::new(0);
static PEAK: AtomicIsize = AtomicIsize::new(0);

unsafe impl GlobalAlloc for Peak {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        PEAK.fetch_max(LIVE.fetch_add(l.size() as isize, Relaxed) + l.size() as isize, Relaxed);
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        LIVE.fetch_sub(l.size() as isize, Relaxed);
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static ALLOCATOR: thread_heap::Counting<Peak> = thread_heap::Counting(Peak);

const MB: isize = 1 << 20;

/// Runs it, and says how many times `size` it took beside what was there.
async fn cost(c: &mut Client, size: isize, most: f64, sql: &str) -> String {
    let before = LIVE.load(Relaxed);
    PEAK.store(before, Relaxed);
    let said = c.run(sql).await;
    let took = PEAK.load(Relaxed) - before;
    let short: String = sql.chars().take(90).collect();
    println!("{:>5} MB, {:.1} times (at most {most})  {short}  =>  {}", took / MB, took as f64 / size as f64, said.chars().take(80).collect::<String>());
    assert!(took as f64 <= size as f64 * most + 12.0 * MB as f64, "{} MB: {short}", took / MB);
    said
}

/// Text that doesn't get much smaller: what it repeats is too far back.
fn noise(mut x: u64, size: usize) -> String {
    let letters = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut one = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        letters[(x >> 40) as usize % 64] as char
    };
    let some: String = (0..size.min(1 << 20)).map(|_| one()).collect();
    some.repeat(size / (1 << 20) + 1)[..size].into()
}

/// One after the other: what one takes would be counted for the other.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn large_rows() {
    every_way_to_write_them().await;
    what_they_take().await;
}

async fn every_way_to_write_them() {
    let mut s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    let sums = "SELECT id, n, LENGTH(b), MD5(b), LENGTH(c), MD5(c), MD5(CAST(j AS CHAR)) FROM t ORDER BY id";
    for sql in [
        "CREATE TABLE t (id INT PRIMARY KEY, n INT, b LONGBLOB, c LONGTEXT, j JSON, KEY n (n), KEY c (c(20)))",
        "CREATE TABLE plain (id INT PRIMARY KEY, n INT, b LONGBLOB, c LONGTEXT, j JSON, KEY n (n), KEY c (c(20)))",
    ] {
        assert_eq!(c.run(sql).await, "ok 0");
    }
    // Around where a value becomes a piece of its own, and where a transaction's row goes to disk.
    let sizes = [0, 1000, (256 << 10) - 1, 256 << 10, (256 << 10) + 1, 3 << 20, 4 << 20, 5 << 20, (8 << 20) + 5];
    let (mut want, mut text) = (Vec::new(), Vec::new());
    for (id, size) in sizes.iter().enumerate() {
        let (b, t) = (noise(id as u64 + 1, *size), noise(id as u64 + 99, size / 3));
        let json = format!("JSON_OBJECT('k', '{}', 'n', {id})", noise(id as u64 + 7, size / 4));
        assert_eq!(c.run(&format!("INSERT INTO t VALUES ({id}, {}, '{b}', '{t}', {json})", id % 3)).await, "ok 1");
        let (b, t) = (c.run(&format!("SELECT MD5('{b}')")).await, c.run(&format!("SELECT MD5('{t}')")).await);
        want.push(format!("{id}|{}|{size}|{b}|{}|{t}|", id % 3, size / 3));
        text.push(t);
    }
    let first = c.run(sums).await;
    for (line, want) in first.lines().zip(&want) {
        assert!(line.starts_with(want), "{line} isn't {want}");
    }
    assert_eq!(first.lines().count(), sizes.len());
    // From another table, by a trigger's side, in one statement.
    assert_eq!(c.run("INSERT INTO plain SELECT * FROM t").await, "ok 9");
    assert_eq!(c.run(&sums.replace("FROM t", "FROM plain")).await, first);

    // Several versions of a row in one transaction, some of them taken back; others see none of it.
    let mut other = s.connect(Some("test")).await;
    assert_eq!(c.run("BEGIN").await, "ok 0");
    assert_eq!(c.run("UPDATE t SET b = CONCAT(b, 'x'), n = n + 1 WHERE id >= 4").await, "ok 5");
    let once = c.run(sums).await;
    assert_ne!(once, first);
    assert_eq!(c.run("SAVEPOINT a").await, "ok 0");
    assert_eq!(c.run("UPDATE t SET b = CONCAT('y', b), c = REVERSE(c)").await, "ok 9");
    assert_eq!(c.run("DELETE FROM t WHERE id IN (1, 5, 8)").await, "ok 3");
    assert_eq!(c.run("SELECT COUNT(*) FROM t").await, "6");
    assert_eq!(c.run("REPLACE INTO t SELECT * FROM plain WHERE id = 7").await, "ok 2");
    assert_eq!(other.run(sums).await, first);
    assert_eq!(c.run("ROLLBACK TO a").await, "ok 0");
    assert_eq!(c.run(sums).await, once);
    assert_eq!(c.run("COMMIT").await, "ok 0");
    assert_eq!(other.run(sums).await, once);

    // A change of a row that another changed since the snapshot: it's found by every index then.
    assert_eq!(other.run("START TRANSACTION WITH CONSISTENT SNAPSHOT").await, "ok 0");
    assert_eq!(c.run("UPDATE t SET b = CONCAT(b, 'z') WHERE id = 8").await, "ok 1");
    assert_eq!(other.run("UPDATE t SET j = NULL WHERE id = 8").await, "ok 1");
    assert_eq!(other.run("SELECT LENGTH(b) FROM t FORCE INDEX (n) WHERE n = 3 AND id = 8").await, format!("{}", (8 << 20) + 7));
    assert_eq!(other.run("ROLLBACK").await, "ok 0");

    // A table that is copied, and an index beside it.
    let last = c.run(sums).await;
    assert_eq!(c.run("ALTER TABLE t MODIFY n BIGINT, ADD COLUMN k INT DEFAULT 5, ADD KEY k (k), ALGORITHM=COPY").await, "ok 9");
    assert_eq!(c.run(sums).await, last);
    assert_eq!(c.run("CREATE INDEX b ON t (b(100))").await, "ok 0");
    for index in ["n", "c", "k", "b"] {
        assert_eq!(c.run(&format!("SELECT COUNT(*), SUM(LENGTH(b)) FROM t FORCE INDEX ({index}) WHERE {index} IS NOT NULL")).await, c.run("SELECT COUNT(*), SUM(LENGTH(b)) FROM t IGNORE INDEX (n, c, k, b)").await, "{index}");
    }
    assert!(c.run("CHECK TABLE t").await.ends_with("|OK"));
    drop((c, other));
    s = s.restart().await;
    let mut c = s.connect(Some("test")).await;
    assert_eq!(c.run(sums).await, last);
    assert_eq!(s.store.stats().spilled_bytes, 0);
}

async fn what_they_take() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    const N: isize = 40 * MB;
    let long = noise(3, N as usize);
    c.run("CREATE TABLE one (id INT PRIMARY KEY, n INT, b LONGTEXT, KEY n (n))").await;
    c.run("CREATE TABLE two LIKE one").await;
    // The value itself, and at most about once more for what is packed of it at the commit.
    assert_eq!(cost(&mut c, N, 3.0, &format!("INSERT INTO one VALUES (1, 1, '{long}')")).await, "ok 1");
    assert_eq!(cost(&mut c, N, 3.0, &format!("INSERT INTO one VALUES (2, 1, REPEAT('some words ', {}))", N / 11)).await, "ok 1");
    assert_eq!(cost(&mut c, N, 3.0, "INSERT INTO two SELECT * FROM one WHERE id = 1").await, "ok 1");
    // The row as it was, and as it is.
    assert_eq!(cost(&mut c, N, 3.0, "UPDATE one SET n = n + 1").await, "ok 2");
    assert_eq!(cost(&mut c, N, 4.0, "UPDATE one SET b = CONCAT(b, 'x') WHERE id = 1").await, "ok 1");
    assert_eq!(cost(&mut c, N, 3.0, "ALTER TABLE one MODIFY n BIGINT, ALGORITHM=COPY").await, "ok 2");
    assert_eq!(cost(&mut c, N, 3.0, "ALTER TABLE one ADD KEY b (b(10))").await, "ok 0");
    assert_eq!(cost(&mut c, N, 3.0, "DELETE FROM one WHERE id = 1").await, "ok 1");
}
