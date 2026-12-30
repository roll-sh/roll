//! rv-wire: what is kept for the users of the API: whether it's enough for what they come for, and whether nobody else has it.

mod common;

use common::{Node, Shared};
use mysql_async::prelude::Queryable;
use mysql_async::{ChangeUserOpts, Conn};
use std::time::Duration;

#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

const ONE: &str = "Tr1cky-enough-words";

/// Everything of the database's memory that is free now is somebody's.
fn fill(n: &Node, id: &str, all: &mut Vec<budget::Hold>) {
    let (memory, who) = (&n.engine.node.cfg.memory, budget::Who::new(id, id));
    while let left @ 1.. = memory.left(&who) {
        let Ok(h) = memory.take(&who, left) else { break };
        all.push(h);
    }
}

async fn ann(n: &Node, id: &str) -> mysql_async::Result<Conn> {
    n.connect(&format!("mysql://ann.{id}:{ONE}@127.0.0.1:{}/app", n.port)).await
}

/// A database with `ann`, whom the owner made in SQL.
async fn with_ann(n: &Node) -> (String, String) {
    let (id, url) = n.create("shop").await;
    let mut owner = n.connect(&url).await.unwrap();
    for sql in [&format!("CREATE USER ann IDENTIFIED BY '{ONE}'")[..], "GRANT ALL ON app.* TO ann", "CREATE TABLE app.t (a INT PRIMARY KEY)", "INSERT INTO app.t VALUES (1), (2), (3)"] {
        owner.query_drop(sql).await.unwrap();
    }
    (id, url)
}

async fn says(c: mysql_async::Result<Conn>, sql: &str) -> Result<usize, String> {
    let mut c = c.map_err(|e| format!("login: {e}"))?;
    match tokio::time::timeout(Duration::from_secs(12), c.query::<mysql_async::Row, _>(sql)).await {
        Ok(Ok(rows)) => Ok(rows.len()),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("no answer in 12 s".into()),
    }
}

/// What the documentation says an owner can do when somebody has all of the memory: see who it is, and throw them out.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_can_do_what_they_came_for() {
    let mut wrong = vec![];
    for long in [false, true] {
        let shared = Shared::new(if long { "rv_owners_long" } else { "rv_owners" });
        let n = shared.node("test", None).await;
        let (id, url) = with_ann(&n).await;
        // Hers, as they are on a real server: many statements at work, with short texts or with long ones.
        let mut hers = vec![];
        for _ in 0..150 {
            let mut c = ann(&n, &id).await.unwrap();
            let sql = format!("SELECT SLEEP(100) /* {} */", "x".repeat(if long { 400_000 } else { 10 }));
            hers.push(tokio::spawn(async move { _ = c.query_drop(sql).await }));
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        let mut all = vec![];
        for sql in [
            "SHOW PROCESSLIST",
            "SHOW FULL PROCESSLIST",
            "SELECT id FROM information_schema.processlist WHERE user = 'ann' ORDER BY id",
            "SELECT * FROM performance_schema.processlist WHERE user = 'ann'",
            "SHOW GRANTS FOR ann",
            "SELECT COUNT(*) FROM app.t",
            "INSERT INTO app.t VALUES (10)",
            "DELETE FROM app.t WHERE a = 10",
            "REVOKE ALL ON app.* FROM ann",
            "ALTER USER ann ACCOUNT LOCK",
            "DROP USER ann",
        ] {
            fill(&n, &id, &mut all);
            let (began, got) = (std::time::Instant::now(), says(n.connect(&url).await, sql).await);
            println!("OWNER texts of {}, {sql}: {got:?} after {:.1?}", if long { "400 KB" } else { "10 bytes" }, began.elapsed());
            // (All of the texts together are more than what is kept: that is no fault.)
            let whole = long && (sql.contains("FULL") || sql.contains("SELECT *"));
            if got.is_err() && !whole {
                wrong.push(format!("long texts {long}: {sql}: {got:?}"));
            }
        }
        drop(all);
        hers.iter().for_each(|h| h.abort());
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The mark goes with who is logged in now, however they got there, and also when they have slept. (Each time with connections of its own:
/// one that had no answer yet would take that for the next one's.)
#[tokio::test(flavor = "multi_thread")]
async fn nobody_else_has_what_is_kept_for_owners() {
    let shared = Shared::new("rv_owners_mark");
    let n = shared.node("test", None).await;
    let (id, url) = with_ann(&n).await;
    let password = url.split(':').nth(2).unwrap().split('@').next().unwrap().to_string();
    let as_ann = || ChangeUserOpts::new().with_user(Some("ann".into())).with_pass(Some(ONE.into())).with_db_name(Some("app".into()));
    let as_owner = || ChangeUserOpts::new().with_user(Some("app".into())).with_pass(Some(password.clone())).with_db_name(Some("app".into()));
    let mut wrong = vec![];
    for asleep in [false, true, false, true] {
        let owner = async || n.connect(&url).await.unwrap();
        let hers = async || ann(&n, &id).await.unwrap();
        let mut conns: Vec<(&str, bool, Conn)> = vec![
            ("ann", false, hers().await), ("the owner", true, owner().await), ("an owner who became ann", false, owner().await),
            ("ann who became the owner", true, hers().await), ("ann after a reset", false, hers().await), ("there and back", false, owner().await),
        ];
        conns[2].2.change_user(as_ann()).await.unwrap();
        conns[3].2.change_user(as_owner()).await.unwrap();
        conns[4].2.reset().await.unwrap();
        for to in [as_ann(), as_owner(), as_ann()] {
            conns[5].2.change_user(to).await.unwrap();
        }
        for (_, _, c) in &mut conns {
            c.query_drop("SET @a = 1").await.unwrap();
        }
        if asleep {
            tokio::time::sleep(Duration::from_millis(1500)).await;
        }
        let mut all = vec![];
        fill(&n, &id, &mut all);
        // (What they give back meanwhile is somebody's at once, too.)
        let ran = futures::future::join_all(conns.iter_mut().map(|(who, may, c)| async move {
            // A variable of 100 KB: it's the session's, and counted for whom that is.
            let ran = tokio::time::timeout(Duration::from_secs(60), c.query_drop("SET @b = REPEAT('x', 100000)")).await;
            (*who, *may, ran.map(|r| r.map_err(|e| e.to_string())))
        }));
        let keeps = async {
            loop {
                fill(&n, &id, &mut all);
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        let ran = tokio::select! {
            ran = ran => ran,
            () = keeps => unreachable!(),
        };
        for (who, may, ran) in ran {
            println!("MARK {who}, asleep before: {asleep}: {ran:?}");
            if ran.is_err() || matches!(ran, Ok(Ok(()))) != may {
                wrong.push(format!("{who}, asleep before: {asleep}: {ran:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Somebody who has all of the memory always has statements, too, that wait for more in the middle of their work, and takes whatever comes
/// free. The owner comes in and throws them out all the same.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_isnt_kept_waiting_by_those_who_wait_in_the_middle() {
    let shared = Shared::new("rv_owners_middle");
    let n = shared.node("test", None).await;
    let (id, url) = with_ann(&n).await;
    let mut owner = n.connect(&url).await.unwrap();
    owner.query_drop("CREATE TABLE app.f (id BIGINT PRIMARY KEY, s INT)").await.unwrap();
    owner.query_drop("CREATE TRIGGER app.f_i BEFORE INSERT ON app.f FOR EACH ROW SET NEW.s = LENGTH(REPEAT(CHAR(64 + NEW.id % 20), 30000000))").await.unwrap();
    drop(owner);
    let mut hers = vec![];
    let said = std::sync::Arc::new(std::sync::Mutex::new(std::collections::BTreeMap::<String, usize>::new()));
    for t in 0..60u64 {
        let mut c = ann(&n, &id).await.unwrap();
        let said = said.clone();
        hers.push(tokio::spawn(async move {
            // (One that fires a trigger can't begin again, and waits where it is, in a transaction with locks for less long.)
            for k in 0.. {
                let began = std::time::Instant::now();
                let r = c.query_drop(format!("INSERT INTO app.f VALUES ({}, 0)", t * 1_000_000 + k)).await;
                let what = r.as_ref().map_or_else(|e| e.to_string(), |()| "done".into());
                *said.lock().unwrap().entry(format!("{what}, after {} s", began.elapsed().as_secs())).or_default() += 1;
                if let Err(mysql_async::Error::Io(_)) = r {
                    break;
                }
            }
        }));
    }
    let mut all = vec![];
    let owners = async {
        let mut wrong = vec![];
        tokio::time::sleep(Duration::from_secs(3)).await;
        let mut waited = 0;
        for round in 0..3 {
            for sql in ["SELECT state FROM information_schema.processlist WHERE user = 'ann' AND state = 'Waiting for memory'", "SELECT state, COUNT(*) FROM information_schema.processlist WHERE user = 'ann' GROUP BY state", "SHOW PROCESSLIST", "SELECT COUNT(*) FROM app.t", "ALTER USER ann ACCOUNT UNLOCK", "DROP USER ann"] {
                if sql.starts_with("DROP") && round < 2 {
                    continue;
                }
                let began = std::time::Instant::now();
                let got = match n.connect(&url).await {
                    Err(e) => Err(format!("login: {e}")),
                    Ok(mut c) => match tokio::time::timeout(Duration::from_secs(45), c.query::<mysql_async::Row, _>(sql)).await {
                        Ok(r) => r.map(|r| {
                            if sql.contains("GROUP BY") {
                                println!("MIDDLE states: {r:?}");
                            }
                            r.len()
                        }).map_err(|e| e.to_string()),
                        Err(_) => Err("no answer in 45 s".into()),
                    },
                };
                println!("MIDDLE round {round}, {sql}: {got:?} after {:.1?}", began.elapsed());
                if sql.starts_with("SELECT state FROM") {
                    waited += *got.as_ref().unwrap_or(&0);
                }
                if got.is_err() || began.elapsed() > Duration::from_secs(5) {
                    wrong.push(format!("round {round}, {sql}: {got:?} after {:.1?}", began.elapsed()));
                }
            }
        }
        println!("MIDDLE hers: {:?}", said.lock().unwrap());
        // (Or this shows nothing.)
        assert!(waited > 0, "nobody waited in the middle");
        wrong
    };
    let wrong = tokio::select! {
        w = owners => w,
        () = async { loop { fill(&n, &id, &mut all); tokio::time::sleep(Duration::from_millis(1)).await; } } => unreachable!(),
    };
    hers.iter().for_each(|h| h.abort());
    assert!(wrong.is_empty(), "{wrong:#?}");
}
