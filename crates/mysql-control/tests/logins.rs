//! Who logs in as whom, what ends their connections, and what a wrong password costs.

mod common;

use common::{Node, Shared};
use mysql_async::Conn;
use mysql_async::prelude::Queryable;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::time::{Duration, Instant};

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

const ONE: &str = "Tr1cky-enough-words";
const TWO: &str = "An0ther-long-password";

fn code(e: mysql_async::Error) -> u16 {
    match e {
        mysql_async::Error::Server(e) => e.code,
        e => panic!("{e}"),
    }
}

async fn login(n: &Node, id: &str, user: &str, password: &str) -> Result<Conn, u16> {
    n.connect(&format!("mysql://{user}.{id}:{password}@127.0.0.1:{}/app", n.port)).await.map_err(code)
}

/// A password found where anyone reads it is replaced; who came in with it has to go.
#[tokio::test(flavor = "multi_thread")]
async fn a_leaked_password_ends_the_connections_it_opened() {
    let shared = Shared::new("rv5_leak");
    let n = shared.node("test", None).await;
    let (id, url) = n.create("shop").await;
    let password = url.split(':').nth(2).unwrap().split('@').next().unwrap().to_string();
    let mut thief = n.connect(&url).await.unwrap();
    assert_eq!(n.mysql.revoke_leaked(&password).unwrap().as_deref(), Some(id.as_str()));
    assert_eq!(n.connect(&url).await.map(drop).map_err(code).unwrap_err(), 1045);
    let mut went_on = 0;
    for _ in 0..20 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if thief.query_drop("SELECT COUNT(*) FROM information_schema.tables").await.is_err() {
            break;
        }
        went_on += 1;
    }
    assert_eq!(went_on, 0, "queries after the password was revoked");
}

/// What strangers cost: nothing is loaded, and nobody is asked who pays before the password is right.
#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_password_costs_a_look_at_the_users() {
    let shared = Shared::new("rv5_flood");
    let n = Arc::new(shared.node("test", None).await);
    let asked = Arc::new(AtomicUsize::new(0));
    let counts = asked.clone();
    n.engine.paid_by(move |id| { counts.fetch_add(1, SeqCst); tenant_control::Payer { account: id.into(), percent: 100 } });
    let (id, _) = n.create("shop").await;
    n.closed().await;
    asked.store(0, SeqCst);
    let mut took = vec![];
    // (In both orders: the first of them pays for what is made once.)
    let mut each = vec![("a wrong password", "app", id.clone()), ("no such user", "nobody", id.clone()), ("no such database", "app", "my-nothing".to_string())];
    each.extend(each.clone().into_iter().rev());
    for (what, user, db) in each {
        let before = asked.load(SeqCst);
        let began = Instant::now();
        // (Twenty of each in all: after that they are braked, and cost not even the look.)
        let all = (0..10).map(|_| { let (n, db) = (n.clone(), db.clone()); tokio::spawn(async move {
            assert_eq!(login(&n, &db, user, "rlmy_wrong").await.map(drop).unwrap_err(), 1045);
        }) }).collect::<Vec<_>>();
        for t in all {
            t.await.unwrap();
        }
        took.push(format!("{what}: 10 in {:?}, payer asked {} times", began.elapsed(), asked.load(SeqCst) - before));
        assert_eq!(n.engine.node.loaded(), 0, "{what} woke it");
    }
    println!("{took:#?}");
    assert_eq!(asked.load(SeqCst), 0, "{took:?}");
}

/// A password that was replaced is known as such for a week after its last try, and lets nobody in: whichever way it was replaced, and
/// on a node that has only just started.
#[tokio::test(flavor = "multi_thread")]
async fn a_replaced_password_is_known_and_lets_nobody_in() {
    let shared = Shared::new("mysql_old_password");
    let n = shared.node("a", None).await;
    let (id, url) = n.create("shop").await;
    let first = url.split(':').nth(2).unwrap().split('@').next().unwrap().to_string();
    let mut c = n.connect(&url).await.unwrap();
    c.query_drop(format!("CREATE USER ann IDENTIFIED BY '{ONE}'")).await.unwrap();
    c.query_drop("GRANT SELECT ON app.* TO ann").await.unwrap();
    c.query_drop(format!("ALTER USER ann IDENTIFIED BY '{TWO}'")).await.unwrap();
    drop(c);
    let second = n.mysql.users.rotate(&id, "app").unwrap().password;
    let old = |user: &str| n.mysql.users.records(&id, user).unwrap().unwrap()[0].before;
    let is = |user: &str, password: &str| old(user).is_some_and(|b| b.verifier == mysql_proto::auth::verifier(password));
    assert!(is("app", &first) && is("ann", ONE));
    // More than the brake lets through of wrong ones.
    let other = shared.node("b", None).await;
    for (user, before, now) in [("app", &*first, &*second), ("ann", ONE, TWO)] {
        for _ in 0..30 {
            assert_eq!(login(&other, &id, user, before).await.map(drop), Err(1045));
        }
        let began = Instant::now();
        login(&other, &id, user, now).await.unwrap();
        assert!(began.elapsed() < Duration::from_secs(1), "{user} waited {:?}", began.elapsed());
    }
    // A try is written after some hours, and a week after the last one it's over.
    let sql = n.mysql.control.catalog.sql().clone();
    let ago = |hours: i64| _ = sql.execute("UPDATE logins SET old_ms = ?1", [code_sql::now_ms() - hours * 3_600_000]).unwrap();
    ago(5 * 24);
    assert_eq!(login(&other, &id, "app", &first).await.map(drop), Err(1045));
    let written = async {
        while old("app").unwrap().tried_ms < code_sql::now_ms() - 60_000 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), written).await.expect("its try is written");
    assert!(old("ann").unwrap().tried_ms < code_sql::now_ms() - 60_000, "nobody tried that");
    ago(7 * 24 + 1);
    assert!(old("app").is_none() && old("ann").is_none());
    n.mysql.control.housekeeping().await.unwrap();
    let left = || sql.query_row("SELECT COUNT(*) FROM logins WHERE old_verifier IS NOT NULL OR old_ms IS NOT NULL", (), |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(left(), 0);
    // One that leaked isn't kept, neither as this one's nor as the one before.
    let third = n.mysql.users.rotate(&id, "app").unwrap().password;
    assert!(is("app", &second));
    n.mysql.revoke_leaked(&second).unwrap();
    assert!(old("app").is_none());
    n.mysql.revoke_leaked(&third).unwrap();
    assert!(old("app").is_none() && left() == 0);
    // A user made anew under the same name has none, nor has a branch's.
    n.mysql.users.rotate(&id, "app").unwrap();
    n.mysql.users.delete(&id, "app").unwrap();
    n.mysql.users.create(&id, "app", mysql_control::users::Access::Full).unwrap();
    assert!(old("app").is_none());
}

/// Whoever may make users doesn't shut the API's out, whose password only the API changes.
#[tokio::test(flavor = "multi_thread")]
async fn a_user_made_in_sql_isnt_in_the_way_of_the_apis() {
    let shared = Shared::new("rv5_shadow");
    let n = shared.node("test", None).await;
    let (id, url) = n.create("shop").await;
    let mut admin = n.connect(&url).await.unwrap();
    admin.query_drop(format!("CREATE USER maker IDENTIFIED BY '{ONE}'")).await.unwrap();
    admin.query_drop("GRANT CREATE USER ON *.* TO maker").await.unwrap();
    admin.query_drop("GRANT SELECT ON app.* TO maker").await.unwrap();
    let mut maker = login(&n, &id, "maker", ONE).await.unwrap();
    // Neither at an address of their own, nor the other way round.
    let made = maker.query_drop(format!("CREATE USER app@'127.0.0.1' IDENTIFIED BY '{TWO}'")).await.map_err(code);
    assert_eq!(made, Err(1396));
    n.connect(&url).await.unwrap();
    admin.query_drop(format!("CREATE USER clerk@'10.%' IDENTIFIED BY '{TWO}'")).await.unwrap();
    let (status, said) = n.call("POST", &format!("/v1/mysql/databases/{id}/users"), json!({ "name": "clerk" })).await;
    assert_eq!((status.as_u16(), &said["code"]), (409, &json!("exists")), "{said}");
}

/// Nor by a rename, when the API gave the name out since the engine last read them.
#[tokio::test]
async fn a_rename_doesnt_take_a_name_the_api_has() {
    use mysql_engine::{Directory, LoginRecord, Verifier};
    let shared = Shared::new("mysql_rename");
    let n = shared.node("test", None).await;
    let (id, _) = n.create("shop").await;
    let sql = mysql_control::users::Logins { users: n.mysql.users.clone(), db: id.clone() };
    let record = |user: &str| LoginRecord { id: 77, user: user.into(), host: "10.%".into(), verifier: Verifier::Unchanged, locked: false, require_tls: false, max_connections: 0, owners: false, before: None };
    sql.put(record("mine")).await.unwrap();
    n.mysql.users.create(&id, "clerk", mysql_control::users::Access::Full).unwrap();
    assert_eq!(sql.put(record("clerk")).await.map_err(|e| e.code), Err(1396));
    sql.put(record("mine")).await.unwrap();
}

/// Clients hold all of a database's memory. A user of the API gets in all the same, sees who it is and ends their connection;
/// one that was made in SQL finds no room for that.
#[tokio::test(flavor = "multi_thread")]
async fn an_owner_gets_into_a_database_whose_memory_is_full() {
    let shared = Shared::new("mysql_owners_place");
    let n = shared.node("test", None).await;
    let (id, url) = n.create("shop").await;
    let mut owner = n.connect(&url).await.unwrap();
    owner.query_drop(format!("CREATE USER ann IDENTIFIED BY '{ONE}'")).await.unwrap();
    owner.query_drop("GRANT ALL ON app.* TO ann").await.unwrap();
    drop(owner);
    let mut ann = login(&n, &id, "ann", ONE).await.unwrap();
    // Two who weren't always who they are.
    let to = |user: &str, password: &str| mysql_async::ChangeUserOpts::new().with_user(Some(format!("{user}.{id}"))).with_pass(Some(password.to_string())).with_db_name(Some("app".to_string()));
    let (mut was_owner, mut is_owner) = (n.connect(&url).await.unwrap(), login(&n, &id, "ann", ONE).await.unwrap());
    was_owner.change_user(to("ann", ONE)).await.unwrap();
    is_owner.change_user(to("app", url.split(':').nth(2).unwrap().split('@').next().unwrap())).await.unwrap();
    let (memory, who) = (&n.engine.node.cfg.memory, budget::Who::new(&id, &id));
    let mut all = Vec::new();
    let mut fill = || {
        while let left @ 1.. = memory.left(&who) {
            all.push(memory.take(&who, left).unwrap());
        }
    };
    fill();
    let large = async |mut c: Conn| matches!(tokio::time::timeout(Duration::from_secs(3), c.query_drop("SET @a = REPEAT('x', 1000000)")).await, Ok(Ok(())));
    assert!(large(is_owner).await, "who became the owner has no room");
    fill();
    assert!(!large(was_owner).await, "who was the owner has room");
    fill();
    let hers = format!("mysql://ann.{id}:{ONE}@127.0.0.1:{}/app", n.port);
    // (It's waited for a while, until it's refused.)
    let ends_her = async |url: &str| {
        let ends = async {
            let mut c = n.connect(url).await?;
            let theirs: Option<u32> = c.query_first("SELECT id FROM information_schema.processlist WHERE user = 'ann' ORDER BY id").await?;
            c.query_drop(format!("KILL {}", theirs.expect("her connection is listed"))).await
        };
        matches!(tokio::time::timeout(Duration::from_secs(5), ends).await, Ok(Ok(())))
    };
    assert!(!ends_her(&hers).await, "it isn't full");
    fill();
    assert!(ends_her(&url).await, "the owner doesn't get in");
    assert!(tokio::time::timeout(Duration::from_secs(5), ann.query_drop("DO 1")).await.expect("an answer").is_err());
}

/// COM_CHANGE_USER and COM_RESET_CONNECTION: nothing of whoever was there before.
#[tokio::test(flavor = "multi_thread")]
async fn a_changed_user_has_their_own_rights_and_nothing_else() {
    let shared = Shared::new("rv5_change");
    let n = shared.node("test", None).await;
    let (id, url) = n.create("shop").await;
    let mut admin = n.connect(&url).await.unwrap();
    for sql in [
        "CREATE TABLE t (a INT)", &format!("CREATE USER clerk IDENTIFIED BY '{ONE}' WITH MAX_USER_CONNECTIONS 1"), "GRANT SELECT ON app.t TO clerk",
        "CREATE ROLE writer", "GRANT INSERT ON app.t TO writer", "GRANT writer TO clerk",
    ] {
        admin.query_drop(sql).await.unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    let mut c = n.connect(&url).await.unwrap();
    c.query_drop("SET @mine = 'secret'").await.unwrap();
    c.query_drop("CREATE TEMPORARY TABLE hidden (a INT)").await.unwrap();
    c.query_drop("PREPARE p FROM 'SELECT 1'").await.unwrap();
    c.query_drop("SELECT GET_LOCK('l', 0)").await.unwrap();
    c.query_drop("BEGIN").await.unwrap();
    c.query_drop("INSERT INTO t VALUES (1)").await.unwrap();
    let to = |user: &str, password: &str| mysql_async::ChangeUserOpts::new().with_user(Some(format!("{user}.{id}"))).with_pass(Some(password.to_string())).with_db_name(Some("app".to_string()));
    c.change_user(to("clerk", ONE)).await.unwrap();
    assert_eq!(c.query_first::<String, _>("SELECT CURRENT_USER()").await.unwrap().unwrap(), "clerk@%");
    assert_eq!(c.query_first::<Option<String>, _>("SELECT @mine").await.unwrap().unwrap(), None);
    assert_eq!(c.query_first::<i64, _>("SELECT COUNT(*) FROM t").await.unwrap(), Some(0), "the transaction went on");
    assert!(c.query_drop("SELECT * FROM hidden").await.is_err() && c.query_drop("EXECUTE p").await.is_err());
    assert_eq!(code(c.query_drop("INSERT INTO t VALUES (2)").await.unwrap_err()), 1142);
    assert_eq!(admin.query_first::<i64, _>("SELECT GET_LOCK('l', 0)").await.unwrap(), Some(1));
    c.query_drop("SET ROLE writer").await.unwrap();
    c.query_drop("INSERT INTO t VALUES (2)").await.unwrap();
    c.reset().await.unwrap();
    assert_eq!(code(c.query_drop("INSERT INTO t VALUES (3)").await.unwrap_err()), 1142, "a role outlived the reset");
    // Its one place is taken, by whichever way they come.
    assert_eq!(login(&n, &id, "clerk", ONE).await.map(drop).unwrap_err(), 1226);
    let mut d = n.connect(&url).await.unwrap();
    assert!(d.change_user(to("clerk", ONE)).await.is_err());
    drop(d);
    // And given back when they are somebody else.
    let its = url.split(':').nth(2).unwrap().split('@').next().unwrap();
    c.change_user(to("app", its)).await.unwrap();
    let began = Instant::now();
    let mut got = login(&n, &id, "clerk", ONE).await.map(drop);
    while got.is_err() && began.elapsed() < Duration::from_secs(5) {
        tokio::time::sleep(Duration::from_millis(100)).await;
        got = login(&n, &id, "clerk", ONE).await.map(drop);
    }
    println!("a place left by COM_CHANGE_USER: {got:?} after {:?}", began.elapsed());
    assert_eq!(got, Ok(()));
}

/// Locked, dropped, given another password: awake, in a transaction and asleep.
#[tokio::test(flavor = "multi_thread")]
async fn what_ends_an_account_ends_its_connections() {
    let shared = Shared::new("rv5_end");
    let n = shared.node("test", None).await;
    let (id, url) = n.create("shop").await;
    let mut admin = n.connect(&url).await.unwrap();
    admin.query_drop("CREATE TABLE t (a INT)").await.unwrap();
    let path = |user: &str| format!("/v1/mysql/databases/{id}/users/{user}");
    for (at, what) in ["ACCOUNT LOCK", "IDENTIFIED BY 'An0ther-long-password'", "drop", "rename", "drop and make again", "api password", "api delete"].into_iter().enumerate() {
        let user = format!("u{at}");
        admin.query_drop(format!("CREATE USER {user} IDENTIFIED BY '{ONE}'")).await.unwrap();
        admin.query_drop(format!("GRANT ALL ON app.* TO {user}")).await.unwrap();
        let mut asleep = login(&n, &id, &user, ONE).await.unwrap();
        asleep.query_drop("SET @a = 1").await.unwrap();
        tokio::time::sleep(Duration::from_millis(900)).await;
        let (mut awake, mut open) = (login(&n, &id, &user, ONE).await.unwrap(), login(&n, &id, &user, ONE).await.unwrap());
        awake.query_drop("SELECT 1 FROM t").await.unwrap();
        open.query_drop("BEGIN").await.unwrap();
        open.query_drop("INSERT INTO t VALUES (1)").await.unwrap();
        let made = format!("CREATE USER {user} IDENTIFIED BY '{ONE}'");
        match what {
            "drop" => admin.query_drop(format!("DROP USER {user}")).await.unwrap(),
            "rename" => admin.query_drop(format!("RENAME USER {user} TO renamed")).await.unwrap(),
            "drop and make again" => {
                admin.query_drop(format!("DROP USER {user}")).await.unwrap();
                admin.query_drop(&made).await.unwrap();
                admin.query_drop(format!("GRANT ALL ON app.* TO {user}")).await.unwrap();
            }
            "api password" => drop(n.ok("POST", &format!("{}/password", path(&format!("{user}@%25"))), Value::Null).await),
            "api delete" => drop(n.ok("DELETE", &path(&format!("{user}@%25")), Value::Null).await),
            how => admin.query_drop(format!("ALTER USER {user} {how}")).await.unwrap(),
        }
        let ended = [("asleep", asleep.query_drop("SELECT @a").await.is_err()), ("awake", awake.query_drop("SELECT 1 FROM t").await.is_err()), ("in a transaction", open.query_drop("COMMIT").await.is_err())];
        assert!(ended.iter().all(|e| e.1), "{what}: {ended:?}");
        assert_eq!(admin.query_first::<i64, _>("SELECT COUNT(*) FROM t").await.unwrap(), Some(0), "{what}");
        let again = login(&n, &id, &user, ONE).await.map(drop);
        assert_eq!(again.is_ok(), what == "drop and make again", "{what}: {again:?}");
    }
}

/// Who changed their own password goes on, awake or not: they have shown the new one.
#[tokio::test(flavor = "multi_thread")]
async fn who_changes_their_own_password_stays() {
    let shared = Shared::new("rv5_own");
    let n = shared.node("test", None).await;
    let (id, url) = n.create("shop").await;
    let mut admin = n.connect(&url).await.unwrap();
    admin.query_drop(format!("CREATE USER clerk IDENTIFIED BY '{ONE}'")).await.unwrap();
    admin.query_drop("GRANT SELECT ON app.* TO clerk").await.unwrap();
    let mut c = login(&n, &id, "clerk", ONE).await.unwrap();
    c.query_drop(format!("ALTER USER USER() IDENTIFIED BY '{TWO}'")).await.unwrap();
    c.query_drop("SELECT 1 + 1").await.unwrap();
    tokio::time::sleep(Duration::from_millis(900)).await;
    let got = c.query_drop("SELECT 1 + 1").await.map_err(code);
    assert_eq!(got, Ok(()), "0.9 s later (sleep_after is 0.3 s)");
}

/// The API gives a user of SQL's a new password: with that they get in.
#[tokio::test(flavor = "multi_thread")]
async fn a_password_from_the_api_opens_an_expired_account() {
    let shared = Shared::new("rv5_expired");
    let n = shared.node("test", None).await;
    let (id, url) = n.create("shop").await;
    let mut admin = n.connect(&url).await.unwrap();
    admin.query_drop(format!("CREATE USER clerk IDENTIFIED BY '{ONE}' PASSWORD EXPIRE")).await.unwrap();
    admin.query_drop("GRANT SELECT ON app.* TO clerk").await.unwrap();
    assert_eq!(login(&n, &id, "clerk", ONE).await.map(drop).unwrap_err(), 1862);
    let new = n.ok("POST", &format!("/v1/mysql/databases/{id}/users/clerk@%25/password"), Value::Null).await;
    assert_eq!(login(&n, &id, "clerk", new["password"].as_str().unwrap()).await.map(drop), Ok(()));
}

/// Back to a moment before: who was dropped, locked or given another password since doesn't come back.
#[tokio::test(flavor = "multi_thread")]
async fn a_restore_lets_nobody_back_in() {
    let shared = Shared::new("rv5_restore");
    let n = shared.node("test", None).await;
    let (id, url) = n.create("shop").await;
    let mut admin = n.connect(&url).await.unwrap();
    for user in ["dropped", "locked", "changed", "kept"] {
        admin.query_drop(format!("CREATE USER {user} IDENTIFIED BY '{ONE}'")).await.unwrap();
        admin.query_drop(format!("GRANT SELECT ON app.* TO {user}")).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    let before = code_sql::now_ms();
    tokio::time::sleep(Duration::from_millis(50)).await;
    for sql in ["DROP USER dropped", "ALTER USER locked ACCOUNT LOCK", &format!("ALTER USER changed IDENTIFIED BY '{TWO}'"), &format!("CREATE USER later IDENTIFIED BY '{ONE}'")] {
        admin.query_drop(sql).await.unwrap();
    }
    n.ok("POST", &format!("/v1/mysql/databases/{id}/restore"), json!({ "at_ms": before })).await;
    for user in ["dropped", "locked", "changed", "later"] {
        assert_eq!(login(&n, &id, user, ONE).await.map(drop).unwrap_err(), 1045, "{user}");
    }
    login(&n, &id, "kept", ONE).await.unwrap();
    login(&n, &id, "changed", TWO).await.unwrap();
}

/// `SHOW STATUS`: what other databases sent and got isn't in it.
#[tokio::test(flavor = "multi_thread")]
async fn bytes_are_counted_by_database() {
    let shared = Shared::new("rv5_bytes");
    let n = shared.node("test", None).await;
    let ((_, one), (_, two)) = (n.create("one").await, n.create("two").await);
    let (mut a, mut b, mut quiet) = (n.connect(&one).await.unwrap(), n.connect(&two).await.unwrap(), n.connect(&two).await.unwrap());
    let sent = async |c: &mut Conn, scope: &str| c.query_first::<(String, u64), _>(format!("SHOW {scope} STATUS LIKE 'Bytes_sent'")).await.unwrap().unwrap().1;
    let before = sent(&mut b, "GLOBAL").await;
    a.query_drop("SELECT REPEAT('x', 3000000)").await.unwrap();
    let after = sent(&mut b, "GLOBAL").await;
    assert!(after - before < 100_000, "{before} to {after}: another database's bytes");
    b.query_drop("SELECT REPEAT('x', 3000000)").await.unwrap();
    let (own, all) = (sent(&mut quiet, "SESSION").await, sent(&mut quiet, "GLOBAL").await);
    println!("a connection that asked nothing: SESSION {own}, GLOBAL {all}");
    assert!(all >= 3_000_000, "SHOW GLOBAL STATUS doesn't have what the database's connections got: {all}");
    assert!(own < 100_000, "SHOW SESSION STATUS has what others of the database got: {own}");
}
