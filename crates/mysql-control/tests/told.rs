//! What whoever runs a node hears of (`Engine::signals`): what is roll's fault, and not what a client raised itself.

mod common;

use common::Shared;
use common::outage::Outage;
use kv_store::StoreOptions;
use mysql_async::prelude::Queryable;
use mysql_async::{Conn, Error};
use std::time::Duration;

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

async fn code(c: &mut Conn, sql: &str) -> u16 {
    match c.query_drop(sql).await {
        Ok(()) => 0,
        Err(Error::Server(e)) => e.code,
        Err(e) => panic!("{sql}: {e}"),
    }
}

/// (The counts are the process's: one test.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_storage_does_is_counted_and_what_a_client_raises_is_not() {
    let (shared, dir) = (Shared::new("mysql_told"), tempfile::tempdir().unwrap());
    let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(dir.path().into())).unwrap();
    // Nothing that was read is kept, and what is written is in a table soon.
    let options = StoreOptions { cache_bytes: 0, memtable_bytes: 64 << 10, ..Default::default() };
    let node = shared.node_on("told", None, Outage::over(&objects, &shared.storage), options, Duration::from_secs(1)).await;
    let (_, url) = node.create("d").await;
    let mut c = node.connect(&url).await.unwrap();
    c.query_drop("CREATE TABLE t (id INT PRIMARY KEY, s LONGTEXT)").await.unwrap();
    c.query_drop("CREATE PROCEDURE again() BEGIN DECLARE EXIT HANDLER FOR SQLEXCEPTION RESIGNAL; SIGNAL SQLSTATE '45000' SET MYSQL_ERRNO = 1105; END").await.unwrap();
    c.query_drop("CREATE PROCEDURE looks() BEGIN DECLARE EXIT HANDLER FOR SQLEXCEPTION RESIGNAL SET MESSAGE_TEXT = 'mine'; SELECT SUM(LENGTH(s)) FROM t; END").await.unwrap();
    // What is kept to spare, and nobody uses, goes before anybody is refused.
    let all = &node.engine.node.cfg.memory;
    let (mut half, full) = (all.nothing(&budget::Who::new("x", "x")), node.engine.signals().memory);
    half.must_grow(all.share().node / 2);
    assert!(node.engine.signals().memory >= full + 50);
    let half = half.spare();
    assert!(node.engine.signals().memory <= full + 1);
    drop(half);
    let before = node.engine.signals().told;
    for n in [1105, 1030, 1040, 1041] {
        assert_eq!(code(&mut c, &format!("SIGNAL SQLSTATE '45000' SET MYSQL_ERRNO = {n}, MESSAGE_TEXT = 'x'")).await, n);
    }
    assert_eq!(code(&mut c, "CALL again()").await, 1105);
    assert_eq!(node.engine.signals().told, before, "a client's own");
    // (A session with a transaction doesn't sleep, nor does its database.)
    c.query_drop("BEGIN").await.unwrap();
    for i in 0..20 {
        c.exec_drop("INSERT INTO t VALUES (?, ?)", (i, format!("{i} ").repeat(20_000))).await.unwrap();
        c.query_drop("COMMIT AND CHAIN").await.unwrap();
    }
    let sum = "SELECT SUM(LENGTH(s)) FROM t";
    let mut reads = 0;
    // Until it is in tables: from then on each look reads storage.
    for _ in 0..200 {
        let asked = shared.storage.so_far()[0];
        assert_eq!(code(&mut c, sum).await, 0);
        reads = shared.storage.so_far()[0] - asked;
        if reads > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(reads > 0, "it never reads storage");
    shared.storage.away(true);
    assert_eq!(code(&mut c, sum).await, 1030);
    let told = node.engine.signals().told;
    assert_eq!((told.failed, told.no_memory, told.no_place), (before.failed + 1, before.no_memory, before.no_place));
    // It stays roll's when a handler passes it on in other words.
    assert_eq!((code(&mut c, "CALL looks()").await, node.engine.signals().told.failed), (1030, before.failed + 2));
    shared.storage.away(false);
    assert_eq!(code(&mut c, sum).await, 0);
}
