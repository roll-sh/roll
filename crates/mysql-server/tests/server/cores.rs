//! Who computes when many want to (`budget::cores`), on a node with one core.

use super::common::*;
use super::gone::ALONE;
use mysql_server::Config;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// What a customer computes doesn't wait for each of another's many statements, and one that waits for its turn still ends
/// when it is told to.
#[tokio::test(flavor = "multi_thread")]
async fn many_statements_of_one_customer_take_half_of_the_time_beside_anothers() {
    let _alone = ALONE.lock().await;
    let cores = budget::cores::Cores::new(1);
    let addr = two(Config { cores: cores.clone(), ..quick() }).await;
    let mut other = Client::connect(addr, "app.my-2").await;
    for sql in ["CREATE DATABASE d", "CREATE TABLE d.t (id INT PRIMARY KEY)", "INSERT INTO d.t WITH RECURSIVE n AS (SELECT 1 AS i UNION ALL SELECT i + 1 FROM n WHERE i < 400) SELECT i FROM n"] {
        other.query(sql).await.unwrap();
    }
    let sum = "SELECT COUNT(*) FROM d.t a JOIN d.t b WHERE a.id + b.id = -1";
    let mut alone = Duration::MAX;
    for _ in 0..3 {
        let began = Instant::now();
        other.query(sum).await.unwrap();
        alone = alone.min(began.elapsed());
    }

    let long = "WITH RECURSIVE n AS (SELECT 1 AS i UNION ALL SELECT i + 1 FROM n WHERE i < 900) SELECT COUNT(*) FROM n a, n b, n c, n d WHERE a.i + b.i + c.i + d.i = -1";
    let mut many = Vec::new();
    for _ in 0..40 {
        let mut c = Client::connect(addr, "app.my-1").await;
        c.command(&[b"\x03", long.as_bytes()].concat()).await;
        many.push(c);
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let began = Instant::now();
    other.query(sum).await.unwrap();
    let beside = began.elapsed();
    assert!(beside < alone * 10 + Duration::from_millis(100), "alone {alone:?}, beside 40 statements of another customer {beside:?}");

    let mut kills = Client::connect(addr, "app.my-1").await;
    for c in &mut many {
        let began = Instant::now();
        kills.query(&format!("KILL QUERY {}", c.id)).await.unwrap();
        assert_eq!(error(c.result().await.last().unwrap()).0, 1317);
        assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
    }
    drop((many, kills, other));
    let began = Instant::now();
    while !cores.is_empty() {
        assert!(began.elapsed() < Duration::from_secs(20), "something is kept for who isn't connected");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Commands that aren't statements are no way around that: a customer's sixty connections ask for a wide table's columns, again and
/// again. (Of rv-wire's.) The node has a runtime of its own with one worker, for the clients not to take its time.
#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn every_command_has_its_turn() {
    let _alone = ALONE.lock().await;
    let node = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let addr = node.spawn(two(Config { cores: budget::cores::Cores::new(1), sleep_after: Duration::from_secs(600), ..quick() })).await.unwrap();
    let wide = (0..600).map(|n| format!("column_{n} VARCHAR(20) DEFAULT 'something {n}'")).collect::<Vec<_>>().join(", ");
    let rows = (1..=400).map(|n| format!("({n})")).collect::<Vec<_>>().join(", ");
    let mut other = Client::connect(addr, "app.my-2").await;
    for sql in ["CREATE DATABASE d", "CREATE TABLE d.t (id INT PRIMARY KEY)", &format!("INSERT INTO d.t VALUES {rows}")] {
        other.query(sql).await.unwrap();
    }
    let sum = "SELECT COUNT(*) FROM d.t a JOIN d.t b WHERE a.id + b.id = -1";
    let mut alone = Duration::MAX;
    for _ in 0..3 {
        let began = Instant::now();
        other.query(sum).await.unwrap();
        alone = alone.min(began.elapsed());
    }
    let mut c = Client::connect(addr, "app.my-1").await;
    for sql in ["CREATE DATABASE d", &format!("CREATE TABLE d.wide ({wide})")] {
        c.query(sql).await.unwrap();
    }
    let (mut there, mut many) = (vec![], tokio::task::JoinSet::new());
    for _ in 0..60 {
        let mut c = Client::connect(addr, "app.my-1").await;
        assert_eq!(c.ask(b"\x02d").await[0], 0);
        there.push(c);
    }
    for mut c in there {
        many.spawn(async move {
            let (mut asks, mut read) = (mysql_proto::Writer::default(), vec![0; 256 << 10]);
            asks.packet(|o| o.extend_from_slice(b"\x04wide\0%"));
            // (Two are on their way at a time.)
            c.io.write_all(&asks.out).await.unwrap();
            while c.io.write_all(&asks.out).await.is_ok() && c.io.read(&mut read).await.is_ok_and(|n| n > 0) {}
        });
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    let began = Instant::now();
    other.query(sum).await.unwrap();
    let beside = began.elapsed();
    many.shutdown().await;
    node.shutdown_background();
    assert!(beside < alone * 10 + Duration::from_millis(100), "alone {alone:?}, beside 60 connections of another customer {beside:?}");
}
