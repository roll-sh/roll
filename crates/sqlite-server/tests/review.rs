//! rv-worker on turns (1240a52ac5): says what should hold, and fails where it doesn't.
#![cfg(target_os = "linux")]

mod common;

use serde_json::json;
use sqlite_server::{Config, Query, query};
use sqlite_worker::{Cores, Db, Pool, Program, Who};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

sqlite_worker::test_worker!();

const SOME: &str = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 100000) SELECT count(*) FROM s";

/// A request has an end, also if each of its statements waits for its turn: twice its time, as the documents say of a statement.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_of_many_statements_ends_in_time() {
    let pool = Pool::new(sqlite_worker::Config { warm: Duration::ZERO, cores: Cores::new(1), ..sqlite_worker::Config::new(Program::test()) });
    let store = common::storage::node(&common::storage::new_bucket(Duration::ZERO)).await;
    let go = Arc::new(AtomicBool::new(true));
    let mut all = vec![];
    // The databases of eight owners work all the time, on a node with one place.
    for i in 0..8 {
        let id: &'static str = Box::leak(format!("sqlite/busy{i}").into_boxed_str());
        let db = Db::open_of(&pool, Who::new(id, id), common::storage::create(&store, id).await, |_| {}).unwrap();
        let go = go.clone();
        all.push(tokio::spawn(async move {
            while go.load(Relaxed) {
                let q = Query::parse(json!({ "sql": SOME }).to_string().as_bytes()).unwrap();
                let _ = query(&db, q, &Config::default()).await;
            }
        }));
    }
    let db = Db::open_of(&pool, Who::new("a", "it"), common::storage::create(&store, "sqlite/it").await, |_| {}).unwrap();
    let many = |n: usize| Query::parse(json!({ "statements": vec![json!({ "sql": SOME }); n], "transaction": true }).to_string().as_bytes()).unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    let cfg = Config { statement_time: Duration::from_secs(2), ..Config::default() };
    let began = Instant::now();
    let r = tokio::time::timeout(Duration::from_secs(45), query(&db, many(60), &cfg)).await;
    let took = began.elapsed();
    go.store(false, Relaxed);
    println!("request: 2 s for 60 statements in one transaction: after {took:?}: {:?}", r.map(|r| r.map(|a| a.results.len()).map_err(|e| e.to_string())));
    for a in all {
        let _ = a.await;
    }
    assert!(took <= Duration::from_secs(6), "{took:?}");
}
