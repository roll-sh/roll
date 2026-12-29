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

/// Statements that had a long call and wait for something else now, sixteen in each of an owner's four databases: with a turn each they
/// would have all that the node has. Others with long calls go on beside them all the same, in one of these databases and in another
/// owner's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_waits_for_something_else_keeps_no_turn_for_long_calls() {
    let _alone = ALONE.lock().await;
    let cores = budget::cores::Cores::new(4);
    let addr = databases_of(Config { cores: cores.clone(), sleep_after: Duration::from_secs(600), ..quick() }, 5, |db| if db == "my-5" { "b" } else { "a" }.to_string()).await;
    let connect = async |n: usize| Client::connect(addr, &format!("app.my-{n}")).await;
    // Long enough in a debug build to be asked in the middle of it. (In a release build it's no long call, and nobody has a turn.)
    let long = format!("LENGTH({}CONCAT(a.n + b.n, '\\''){}) > 0", "QUOTE(".repeat(19), ")".repeat(19));
    let (mut holds, mut waits) = (vec![], vec![]);
    for n in 1..=5 {
        let mut c = connect(n).await;
        for sql in [
            "CREATE DATABASE d", "CREATE TABLE d.s (n INT PRIMARY KEY)", "INSERT INTO d.s VALUES (1), (2), (3)", "CREATE TABLE d.t (n INT PRIMARY KEY, v INT)",
            "CREATE TABLE d.u (n INT PRIMARY KEY)", "CREATE FUNCTION d.f(n INT) RETURNS INT READS SQL DATA RETURN (SELECT COUNT(*) FROM d.u) + n",
        ] {
            c.query(sql).await.unwrap();
        }
        if n < 5 {
            holds.push(c);
            for _ in 0..16 {
                waits.push(connect(n).await);
            }
        }
    }
    let mut kills = [connect(1).await, connect(2).await, connect(3).await, connect(4).await];
    let mut late = vec![];
    // (Between the two it may have a turn.)
    let after = |what: &str| format!("SELECT {long} FROM d.s a JOIN d.s b WHERE a.n = 1 AND b.n < 2 UNION ALL SELECT {what} FROM d.s b WHERE b.n < 2");
    for (what, hold, wait, gives) in [
        ("SLEEP", "SELECT 1", after("SLEEP(60 * b.n) = 0"), "SELECT 1"),
        ("GET_LOCK", "SELECT GET_LOCK('l', 0)", after("GET_LOCK('l', 60 * b.n) = 1"), "SELECT RELEASE_LOCK('l')"),
        ("a row", "BEGIN; INSERT INTO d.t VALUES (9, 0)", format!("INSERT INTO d.t SELECT 9, {long} FROM d.s a STRAIGHT_JOIN d.s b ON b.n < 2 WHERE a.n < 2"), "ROLLBACK"),
        ("a table", "LOCK TABLES d.u WRITE", after("d.f(b.n) = 1"), "UNLOCK TABLES"),
    ] {
        for c in &mut holds {
            for sql in hold.split("; ") {
                c.query(sql).await.unwrap();
            }
        }
        for c in &mut waits {
            c.command(&[b"\x03", wait.as_bytes()].concat()).await;
        }
        // All have had their call when nobody asks for a core for a while.
        let (began, mut quiet) = (Instant::now(), 0);
        while quiet < 25 {
            assert!(began.elapsed() < Duration::from_secs(60), "{what}: they don't wait");
            tokio::time::sleep(Duration::from_millis(20)).await;
            quiet = if cores.wanted() { 0 } else { quiet + 1 };
        }
        for (n, whose) in [(1, "one of them"), (5, "another owner's")] {
            let sql = format!("SELECT COUNT(*) FROM d.s a STRAIGHT_JOIN d.s b ON b.n < 2 AND {long}");
            let (answer, without) = without_a_turn(connect(n).await, connect(n).await, sql).await;
            println!("{what}, a statement in {whose}: {answer:?}, without a turn for {without:.1?} at most");
            if answer != Ok(vec!["3".into()]) || without > Duration::from_secs(5) {
                late.push(format!("{what}, in {whose}: {answer:?}, {without:?}"));
            }
        }
        for (n, c) in waits.iter().enumerate() {
            kills[n / 16].query(&format!("KILL QUERY {}", c.id)).await.unwrap();
        }
        for c in &mut holds {
            c.query(gives).await.unwrap();
        }
        for c in &mut waits {
            c.result().await;
        }
    }
    assert!(late.is_empty(), "{late:#?}");
}

/// Sixteen statements in each of an owner's four databases who only compute, without an end: with a turn each until they are through
/// they would have all that the node has. Another owner's gets one between their pieces.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_computes_for_long_keeps_no_turn_either() {
    let _alone = ALONE.lock().await;
    // (With enough memory, or they would end for want of it.)
    let memory = budget::Budget::new(bytes(8 << 30));
    let cfg = Config { cores: budget::cores::Cores::new(4), memory, sleep_after: Duration::from_secs(600), ..quick() };
    let addr = databases_of(cfg, 5, |db| if db == "my-5" { "b" } else { "a" }.to_string()).await;
    let connect = async |n: usize| Client::connect(addr, &format!("app.my-{n}")).await;
    let long = format!("LENGTH({}CONCAT(a.n + b.n, '\\''){}) > 0", "QUOTE(".repeat(18), ")".repeat(18));
    let mut all = vec![];
    for n in 1..=5 {
        let mut c = connect(n).await;
        for sql in ["CREATE DATABASE d", "CREATE TABLE d.s (n INT PRIMARY KEY)", "INSERT INTO d.s VALUES (1), (2), (3), (4), (5), (6), (7), (8)"] {
            c.query(sql).await.unwrap();
        }
        for _ in 0..if n < 5 { 16 } else { 0 } {
            all.push(connect(n).await);
        }
    }
    let (c, looks) = (connect(5).await, connect(5).await);
    // (Between two arms each asks for a turn, and has it from then on if it keeps it.)
    let computes = format!("SELECT COUNT(*) FROM ({}) x", vec![format!("SELECT {long} FROM d.s a JOIN d.s b WHERE a.n = 1 AND b.n < 2"); 200].join(" UNION ALL "));
    for c in &mut all {
        c.command(&[b"\x03", computes.as_bytes()].concat()).await;
    }
    // (They share the cores, so all are through with their first call at about the same time.)
    tokio::time::sleep(Duration::from_secs(25)).await;
    let (answer, without) = without_a_turn(c, looks, format!("SELECT COUNT(*) FROM d.s a STRAIGHT_JOIN d.s b ON b.n < 2 AND {long} WHERE a.n < 6")).await;
    println!("beside 64 who compute: {answer:?}, without a turn for {without:.1?} at most");
    for c in &all {
        let answered = tokio::time::timeout(Duration::from_millis(1), c.io.peek(&mut [0; 1])).await;
        assert!(answered.is_err(), "one of the others doesn't compute any more");
    }
    assert_eq!(answer, Ok(vec!["5".into()]));
    assert!(without < Duration::from_secs(8), "{without:?}");
}

/// What `c` is answered, and for how long it waited for a turn at most, as `looks` sees it.
async fn without_a_turn(mut c: Client, mut looks: Client, sql: String) -> (Result<Vec<String>, (u16, String)>, Duration) {
    let state = format!("SELECT IFNULL(state, '') FROM information_schema.processlist WHERE id = {}", c.id);
    let asks = tokio::spawn(PATIENCE.scope(Duration::from_secs(120), async move { c.query(&sql).await }));
    let (mut since, mut longest) = (None, Duration::ZERO);
    while !asks.is_finished() {
        let now = PATIENCE.scope(Duration::from_secs(120), looks.query(&state)).await.unwrap();
        if now == ["Waiting for its turn"] {
            longest = longest.max(since.get_or_insert_with(Instant::now).elapsed());
        } else {
            since = None;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    (asks.await.unwrap(), longest)
}
