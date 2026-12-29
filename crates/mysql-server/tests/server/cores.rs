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

/// Statements of every kind, of three customers with eight connections each: sorts beside, long calls, joins, waits for a row's
/// lock, KILL, and clients that go. Whatever the places, all of them end, and each place is there afterwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn whatever_runs_at_once_all_of_it_ends() {
    let _alone = ALONE.lock().await;
    for places in [1, 3] {
        let cores = budget::cores::Cores::new(places);
        let addr = several(Config { cores: cores.clone(), ..quick() }, 3).await;
        let rows = (1..=2100).map(|n| format!("({n}, {})", n * 7919 % 2111)).collect::<Vec<_>>().join(", ");
        for n in 1..=3 {
            let mut c = Client::connect(addr, &format!("app.my-{n}")).await;
            for sql in ["CREATE DATABASE d", "CREATE TABLE d.t (id INT PRIMARY KEY, v INT)", &format!("INSERT INTO d.t VALUES {rows}")] {
                c.query(sql).await.unwrap();
            }
        }
        let ids = std::sync::Arc::new(std::sync::Mutex::new(vec![0; 24]));
        let mut all = tokio::task::JoinSet::new();
        for k in 0..24usize {
            let ids = ids.clone();
            all.spawn(async move {
                let db = k % 3;
                let user = format!("app.my-{}", db + 1);
                let mut seed = (k as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                let mut dice = move |of: u64| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    seed % of
                };
                let mut c = Client::connect(addr, &user).await;
                let calls = format!("SELECT SUM(LENGTH({}CONCAT(id, '\\''){})) FROM d.t WHERE id <= 2", "QUOTE(".repeat(15), ")".repeat(15));
                for _ in 0..5 {
                    ids.lock().unwrap()[k] = c.id;
                    let other = ids.lock().unwrap()[(dice(8) * 3) as usize + db];
                    let sort = "SELECT v FROM d.t ORDER BY v DESC, id";
                    let commands: &[&str] = match dice(8) {
                        0 | 1 => &[sort],
                        2 => &[&calls],
                        3 => &["SELECT COUNT(*) FROM d.t a JOIN d.t b ON b.id <= 20 WHERE a.v + b.v = -1"],
                        4 => &["BEGIN", "UPDATE d.t SET v = v + 1 WHERE id = 1", sort, "COMMIT"],
                        5 => &["SELECT v FROM d.t WHERE id = 7"],
                        6 => &[&format!("KILL QUERY {other}")],
                        _ => {
                            // It goes in the middle of a statement.
                            c.command(&[b"\x03", sort.as_bytes()].concat()).await;
                            tokio::time::sleep(Duration::from_millis(dice(20))).await;
                            c = Client::connect(addr, &user).await;
                            &[]
                        }
                    };
                    for sql in commands {
                        c.command(&[b"\x03", sql.as_bytes()].concat()).await;
                        let last = c.result().await.pop().unwrap();
                        // (Killed, or whom it should kill has gone.)
                        assert!(last[0] != 0xff || [1317, 1094].contains(&error(&last).0), "{}: {:?}", &sql[..sql.len().min(40)], error(&last));
                    }
                }
            });
        }
        let ended = async { while let Some(r) = all.join_next().await { r.unwrap() } };
        tokio::time::timeout(Duration::from_secs(60), ended).await.unwrap_or_else(|_| panic!("{places} places: nobody goes on"));
        let runs = cores.runs(&budget::Who::new("looks", "looks"));
        let mut there = vec![];
        for _ in 0..places {
            there.push(tokio::time::timeout(Duration::from_secs(10), runs.beside()).await.expect("each place comes back"));
        }
    }
}

/// Statements that had a long call and wait for something else now, sixteen in each of four databases: with a turn each they would have
/// all that the node has. Others with long calls go on beside them all the same, in one of these databases and in another owner's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_waits_for_something_else_keeps_no_turn_for_long_calls() {
    let _alone = ALONE.lock().await;
    let addr = several(Config { cores: budget::cores::Cores::new(4), sleep_after: Duration::from_secs(600), ..quick() }, 5).await;
    let connect = async |n: usize| Client::connect(addr, &format!("app.my-{n}")).await;
    // Some 50 ms in a debug build, of the second table's row.
    let long = format!("LENGTH({}CONCAT(a.n + b.n, '\\''){}) > 0", "QUOTE(".repeat(17), ")".repeat(17));
    for n in 1..=5 {
        let mut c = connect(n).await;
        for sql in [
            "CREATE DATABASE d", "CREATE TABLE d.s (n INT PRIMARY KEY)", "INSERT INTO d.s VALUES (1), (2), (3)", "CREATE TABLE d.t (n INT PRIMARY KEY, v INT)",
            "INSERT INTO d.t VALUES (1, 0), (2, 0)", "CREATE TABLE d.u (n INT PRIMARY KEY)", "CREATE FUNCTION d.f(n INT) RETURNS INT READS SQL DATA RETURN (SELECT COUNT(*) FROM d.u) + n",
        ] {
            c.query(sql).await.unwrap();
        }
    }
    let mut late = vec![];
    for (what, holds, waits) in [
        ("SLEEP", vec![], "SLEEP(60 * b.n) = 0"),
        ("GET_LOCK", vec!["SELECT GET_LOCK('l', 0)"], "GET_LOCK('l', 60 * b.n) = 1"),
        ("a row", vec!["BEGIN", "INSERT INTO d.t VALUES (9, 0)"], ""),
        ("a table", vec!["LOCK TABLES d.u WRITE"], "d.f(b.n) = 1"),
    ] {
        let (mut held, mut waiting) = (vec![], vec![]);
        for n in 1..=4 {
            let mut c = connect(n).await;
            for sql in &holds {
                c.query(sql).await.unwrap();
            }
            held.push(c);
            for _ in 0..16 {
                // First a long call, and then what it waits for.
                let sql = if waits.is_empty() {
                    format!("INSERT INTO d.t SELECT 9, {long} FROM d.s a STRAIGHT_JOIN d.s b ON b.n < 2 WHERE a.n < 2")
                } else {
                    format!("SELECT COUNT(*) FROM d.s a STRAIGHT_JOIN d.s b ON b.n < 2 AND IF(a.n = 1, {long}, {waits}) WHERE a.n < 3")
                };
                let mut c = connect(n).await;
                c.command(&[b"\x03", sql.as_bytes()].concat()).await;
                waiting.push(c);
            }
        }
        tokio::time::sleep(Duration::from_secs(4)).await;
        for (whose, n) in [("one of them", 1), ("another owner's", 5)] {
            let (mut c, began) = (connect(n).await, Instant::now());
            c.command(&[b"\x03", format!("SELECT COUNT(*) FROM d.s a STRAIGHT_JOIN d.s b ON {long}").as_bytes()].concat()).await;
            let answer = tokio::time::timeout(Duration::from_secs(12), c.result()).await.map(|r| String::from_utf8_lossy(&r[2][1..]).into_owned());
            println!("{what}, a statement in {whose}: {answer:?} after {:.1?}", began.elapsed());
            if answer != Ok("9".into()) {
                late.push(format!("{what}, in {whose}: {answer:?} after {:?}", began.elapsed()));
            }
        }
        // (Nobody waits by the next round.)
        for (n, c) in waiting.iter().enumerate() {
            connect(n / 16 + 1).await.query(&format!("KILL {}", c.id)).await.unwrap();
        }
    }
    assert!(late.is_empty(), "{late:#?}");
}
