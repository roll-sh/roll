//! A database made through `/v1/mysql`, used by a MySQL client and by the console, on the real
//! engine.

mod common;

use axum::http::StatusCode;
use common::Shared;
use mysql_async::prelude::Queryable;
use serde_json::{Value, json};

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

fn code(e: mysql_async::Error) -> u16 {
    match e {
        mysql_async::Error::Server(e) => e.code,
        e => panic!("{e}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_and_the_console_use_the_same_database_through_its_life() {
    let shared = Shared::new("mysql_sql");
    let n = shared.node("test", None).await;
    let (id, url) = n.create("shop").await;
    let one = format!("/v1/mysql/databases/{id}");
    assert!(!n.engine.node.is_loaded(&id), "making it left it open");

    // A wrong password opens nothing.
    let wrong = url.replace(":rlmy_", ":rlmy_x");
    assert_eq!(code(n.connect(&wrong).await.unwrap_err()), 1045);
    // An id in another form is no database: it would be opened twice.
    assert_eq!(code(n.connect(&url.replace(&id, &id.to_uppercase())).await.unwrap_err()), 1045);
    assert!(!n.engine.node.is_loaded(&id));

    let mut c = n.connect(&url).await.unwrap();
    c.query_drop("CREATE TABLE t (id BIGINT PRIMARY KEY AUTO_INCREMENT, s VARCHAR(20))").await.unwrap();
    c.exec_drop("INSERT INTO t (s) VALUES (?), (?)", ("a", "é")).await.unwrap();
    assert_eq!(n.console(&id, "SELECT * FROM t ORDER BY id").await, json!([[1, "a"], [2, "é"]]));

    let a = n.ok("POST", &format!("{one}/query"), json!({ "sql": "SELECT s FROM t" })).await;
    assert_eq!((&a["results"][0]["rows_read"], &a["results"][0]["rows_written"]), (&json!(2), &json!(0)), "{a}");

    // The client keeps its connection; the database is let go under it, and its next query opens it.
    n.closed().await;
    assert_eq!(c.query_first::<i64, _>("SELECT COUNT(*) FROM t").await.unwrap(), Some(2));

    // Statements together are one transaction.
    let many = json!({ "statements": [{ "sql": "INSERT INTO t (s) VALUES (?)", "params": ["c"] }, { "sql": "INSERT INTO nope VALUES (1)" }] });
    let (status, e) = n.call("POST", &format!("{one}/query"), many).await;
    assert_eq!((status, &e["errno"], &e["sqlstate"], &e["statement"]), (StatusCode::BAD_REQUEST, &json!(1146), &json!("42S02"), &json!(1)), "{e}");
    assert_eq!(n.console(&id, "SELECT COUNT(*) FROM t").await, json!([[2]]));
    // Reading only is the engine's to hold to.
    let (status, e) = n.call("POST", &format!("{one}/query"), json!({ "sql": "DELETE FROM t", "read_only": true })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{e}");
    let reader = n.ok("POST", &format!("{one}/users"), json!({ "name": "report", "access": "read_only" })).await;
    let mut r = n.connect(reader["url"].as_str().unwrap()).await.unwrap();
    assert_eq!(r.query_first::<i64, _>("SELECT COUNT(*) FROM t").await.unwrap(), Some(2));
    assert!(r.query_drop("DELETE FROM t").await.is_err());

    // A branch is its own; what it was is there to go back to.
    let before = code_sql::now_ms();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let b = n.ok("POST", &format!("{one}/branches"), json!({})).await;
    n.console(&id, "DELETE FROM t").await;
    let mut branch = n.connect(b["user"]["url"].as_str().unwrap()).await.unwrap();
    assert_eq!(branch.query_first::<i64, _>("SELECT COUNT(*) FROM t").await.unwrap(), Some(2));
    let restored = n.ok("POST", &format!("{one}/restore"), json!({ "at_ms": before })).await;
    assert!(c.query_drop("SELECT COUNT(*) FROM t").await.is_err(), "its connections close");
    let mut c = n.connect(&url).await.unwrap();
    assert_eq!(c.query_first::<i64, _>("SELECT COUNT(*) FROM t").await.unwrap(), Some(2));

    // A user that is deleted is gone at once, and a deleted database lets nobody in.
    n.ok("DELETE", &format!("{one}/users/report"), Value::Null).await;
    assert!(r.query_drop("SELECT COUNT(*) FROM t").await.is_err());
    n.ok("DELETE", &one, Value::Null).await;
    assert!(c.query_drop("SELECT COUNT(*) FROM t").await.is_err());
    assert_eq!(code(n.connect(&url).await.unwrap_err()), 1045);
    // What it was before the restore is a database too.
    let previous = restored["previous"].as_str().unwrap();
    n.ok("POST", &format!("/v1/mysql/databases/{previous}/undelete"), Value::Null).await;
    assert_eq!(n.console(previous, "SELECT COUNT(*) FROM t").await, json!([[0]]));

    n.mysql.control.usage.flush().await;
    let u = n.ok("GET", &format!("{one}/usage"), Value::Null).await;
    // Ten rows or so went in and out by hand; reading its own definitions is some more.
    assert!((3..100).contains(&u["rows_written"].as_i64().unwrap()) && (10..500).contains(&u["rows_read"].as_i64().unwrap()) && u["commits"].as_i64().unwrap() >= 3, "{u}");
    let u = n.ok("GET", &format!("/v1/mysql/databases/{previous}/usage"), Value::Null).await;
    assert!(u["wakes"].as_i64() == Some(1) && u["queries"].as_i64() == Some(1), "{u}");
}

/// Working time is what statements compute, whether they end well or not, by a client or in the console, and no waiting.
#[tokio::test(flavor = "multi_thread")]
async fn working_time_is_counted_and_waiting_isnt() {
    let shared = Shared::new("mysql_work");
    let n = shared.node("test", None).await;
    let (id, url) = n.create("works").await;
    let mut c = n.connect(&url).await.unwrap();
    let work = async || {
        n.mysql.control.usage.flush().await;
        let u = n.ok("GET", &format!("/v1/mysql/databases/{id}/usage"), Value::Null).await;
        assert_eq!(u["by_day"][0]["work_ms"], u["work_ms"], "{u}");
        u["work_ms"].as_i64().unwrap()
    };
    // (A command's time is told once its answer is on its way.) The machine may give it little of the half second.
    let more = async |than: i64| {
        let began = std::time::Instant::now();
        loop {
            let now = work().await;
            if now - than >= 50 {
                return now;
            }
            assert!(began.elapsed().as_secs() < 5, "{than} ms, then {now}");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    };
    let long = "WITH RECURSIVE n AS (SELECT 1 AS i UNION ALL SELECT i + 1 FROM n WHERE i < 900) SELECT /*+ MAX_EXECUTION_TIME(500) */ COUNT(*) FROM n a, n b, n c, n d WHERE a.i + b.i + c.i + d.i = -1";
    let e = c.query_drop(long).await.unwrap_err();
    assert!(matches!(&e, mysql_async::Error::Server(e) if e.code == 3024), "{e}");
    let ended = more(0).await;
    let (status, e) = n.call("POST", &format!("/v1/mysql/databases/{id}/query"), json!({ "sql": long })).await;
    assert_eq!((status, &e["errno"]), (StatusCode::BAD_REQUEST, &json!(3024)), "{e}");
    more(ended).await;
    c.query_drop("SELECT SLEEP(2)").await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let all = work().await;
    assert!(all < 2000, "{all} ms for two statements of half a second and one that sleeps for two");
}

/// Whoever may only write to a database doesn't make people who may: not in plain SQL, and not through a
/// program that runs with roll's own rights.
#[tokio::test(flavor = "multi_thread")]
async fn only_who_administers_a_database_changes_its_users_in_sql() {
    use mysql_control::Engine as _;
    use mysql_control::sql::{Query, Statement};
    let shared = Shared::new("mysql_accounts");
    let n = shared.node("test", None).await;
    let (id, _) = n.create("shop").await;
    let d = n.mysql.control.catalog.live(&id).unwrap();
    let run = async |accounts: bool, sql: &str| {
        let q = Query { statements: vec![Statement::new(sql)], read_only: false, accounts, schema: Some("app".into()), own: false };
        n.engine.run(&d, q).await.map(drop).map_err(|e| e.to_string())
    };
    run(false, "CREATE TABLE t (a INT)").await.unwrap();
    run(false, "CREATE PROCEDURE p() CREATE ROLE sneaky").await.unwrap();
    for sql in ["CREATE ROLE r", "CALL p()", "GRANT SELECT ON app.* TO app", "SET GLOBAL partial_revokes = ON", "DROP USER app"] {
        let e = run(false, sql).await.unwrap_err();
        assert!(e.contains("Access denied"), "{sql}: {e}");
    }
    run(true, "CREATE ROLE r").await.unwrap();
    run(true, "GRANT SELECT ON app.* TO r").await.unwrap();
}

/// A user made in SQL is let in with its password, and out when that changes.
#[tokio::test(flavor = "multi_thread")]
async fn a_user_made_in_sql_logs_in_until_its_password_changes() {
    let shared = Shared::new("mysql_made");
    let n = shared.node("test", None).await;
    let (id, url) = n.create("shop").await;
    let mut admin = n.connect(&url).await.unwrap();
    admin.query_drop("CREATE TABLE t (a INT)").await.unwrap();
    admin.query_drop("CREATE USER clerk IDENTIFIED BY 'Tr1cky-enough-words'").await.unwrap();
    admin.query_drop("GRANT SELECT ON app.t TO clerk").await.unwrap();
    let clerk = |password: &str| format!("mysql://clerk.{id}:{password}@127.0.0.1:{}/app", n.port);
    let mut awake = n.connect(&clerk("Tr1cky-enough-words")).await.unwrap();
    assert_eq!(awake.query_first::<i64, _>("SELECT COUNT(*) FROM t").await.unwrap(), Some(0));
    assert_eq!(code(awake.query_drop("DELETE FROM t").await.unwrap_err()), 1142);
    let users = n.ok("GET", &format!("/v1/mysql/databases/{id}/users"), Value::Null).await;
    assert!(users.to_string().contains("clerk@%") && !users.to_string().contains("Tr1cky"), "{users}");

    awake.query_drop("BEGIN").await.unwrap();
    awake.query_first::<i64, _>("SELECT COUNT(*) FROM t").await.unwrap();
    admin.query_drop("ALTER USER clerk IDENTIFIED BY 'An0ther-long-password'").await.unwrap();
    assert!(awake.query_drop("SELECT 1 FROM t").await.is_err(), "the old password's connection ends");
    assert_eq!(code(n.connect(&clerk("Tr1cky-enough-words")).await.unwrap_err()), 1045);
    let mut again = n.connect(&clerk("An0ther-long-password")).await.unwrap();
    admin.query_drop("DROP USER clerk").await.unwrap();
    assert!(again.query_drop("SELECT 1 FROM t").await.is_err());
    // A branch reads what a user of its parent made as that user, who can't log in there.
    let report = n.ok("POST", &format!("/v1/mysql/databases/{id}/users"), json!({ "name": "report" })).await;
    let report = report["url"].as_str().unwrap();
    n.connect(report).await.unwrap().query_drop("CREATE VIEW v AS SELECT COUNT(*) AS n FROM t").await.unwrap();
    let b = n.ok("POST", &format!("/v1/mysql/databases/{id}/branches"), json!({})).await;
    let mut branch = n.connect(b["user"]["url"].as_str().unwrap()).await.unwrap();
    assert_eq!(branch.query_first::<i64, _>("SELECT n FROM v").await.unwrap(), Some(0));
    assert_eq!(code(n.connect(&report.replace(&id, b["id"].as_str().unwrap())).await.unwrap_err()), 1045);
    // The API's own user isn't SQL's to change.
    assert_eq!(code(admin.query_drop("ALTER USER app IDENTIFIED BY 'An0ther-long-password'").await.unwrap_err()), 1396);
}

/// What the API says and does to users that are the database's own: its roles have their names, a new password
/// opens one whose old one expired, and a login whose account a restore undid stands in nobody's way.
#[tokio::test(flavor = "multi_thread")]
async fn the_api_changes_users_made_in_sql_where_they_are() {
    let shared = Shared::new("mysql_made_api");
    let n = shared.node("test", None).await;
    let (id, url) = n.create("shop").await;
    let one = format!("/v1/mysql/databases/{id}");
    let mut admin = n.connect(&url).await.unwrap();
    admin.query_drop("CREATE ROLE reader").await.unwrap();
    let (status, e) = n.call("POST", &format!("{one}/users"), json!({ "name": "reader" })).await;
    assert_eq!((status.as_u16(), &e["code"]), (409, &json!("exists")), "{e}");

    let as_clerk = |password: &str| format!("mysql://clerk.{id}:{password}@127.0.0.1:{}/app", n.port);
    admin.query_drop("CREATE USER clerk IDENTIFIED BY 'Tr1cky-enough-words' PASSWORD EXPIRE").await.unwrap();
    admin.query_drop("GRANT SELECT ON app.* TO clerk").await.unwrap();
    let new = n.ok("POST", &format!("{one}/users/clerk@%25/password"), Value::Null).await;
    let mut clerk = n.connect(&as_clerk(new["password"].as_str().unwrap())).await.unwrap();
    assert_eq!(clerk.query_first::<i64, _>("SELECT 1").await.unwrap(), Some(1), "its password isn't expired");

    let before = code_sql::now_ms();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    admin.query_drop("CREATE USER clerk@'127.%' IDENTIFIED BY 'An0ther-long-password'").await.unwrap();
    drop((admin, clerk));
    n.ok("POST", &format!("{one}/restore"), json!({ "at_ms": before })).await;
    assert!(n.connect(&as_clerk(new["password"].as_str().unwrap())).await.is_err(), "what is left of the narrower one");
    n.ok("DELETE", &format!("{one}/users/clerk@127.%25"), Value::Null).await;
    assert_eq!(n.call("DELETE", &format!("{one}/users/clerk@127.%25"), Value::Null).await.0.as_u16(), 404);
    n.connect(&as_clerk(new["password"].as_str().unwrap())).await.unwrap().query_drop("SELECT 1").await.unwrap();
}

/// What an account may have (docs/databases/README.md): past its number of databases no other is made, and past what it may
/// store none grows, while what is there is read and deleted.
#[tokio::test(flavor = "multi_thread")]
async fn an_account_has_what_its_plan_gives() {
    use tenant_control::{Allowance, Limits, Payer};
    let shared = Shared::new("mysql_limits");
    let n = shared.node("a", None).await;
    let limits = Some(Limits::new(2, 2_000_000, 10));
    n.mysql.control.allowances(Box::new(move |_| Ok(Some(Allowance { account: "usr_a".into(), plan: "free".into(), limits, capped: false }))));
    n.mysql.control.paid_by(Box::new(|_| Ok(Some(Payer { account: "usr_a".into(), percent: 100 }))));
    n.engine.paid_by(|_| Payer { account: "usr_a".into(), percent: 100 });
    let ((a, url), (b, _)) = (n.create("a").await, n.create("b").await);
    let all = "/v1/mysql/databases";
    let (status, no) = n.call("POST", all, json!({ "name": "c" })).await;
    assert_eq!((status.as_u16(), &no["code"]), (409, &json!("limit_reached")), "{no}");

    let mut c = n.connect(&url).await.unwrap();
    c.query_drop("CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, a LONGBLOB)").await.unwrap();
    // (Bytes that don't pack.)
    let rows = |many: u32| format!("INSERT INTO t (a) WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {many}) SELECT RANDOM_BYTES(1000) FROM n");
    for _ in 0..2 {
        c.query_drop(rows(750)).await.unwrap();
    }
    // It knows how much is left, and what doesn't fit isn't there at all.
    let full = |e: mysql_async::Error| assert!(matches!(&e, mysql_async::Error::Server(e) if e.code == 1114), "{e}");
    full(c.query_drop(rows(750)).await.unwrap_err());
    assert_eq!(n.console(&a, "SELECT COUNT(*) FROM t").await, json!([[1500]]));
    c.query_drop(rows(400)).await.unwrap();
    // The other one, which is opened only now, grows as little, once that is counted. (It goes to sleep in between here, and while it's
    // closed nobody can say how large it is. The next time it has said so itself.)
    let counted = async {
        while n.mysql.control.catalog.held("usr_a").unwrap().stored_bytes < 1_900_000 {
            n.mysql.control.usage.flush().await;
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(20), counted).await.expect("what it stores is counted");
    let large = json!({ "sql": "CREATE TABLE u AS WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1000) SELECT RANDOM_BYTES(1000) AS a FROM n" });
    let (status, no) = n.call("POST", &format!("{all}/{b}/query"), large.clone()).await;
    assert!(status == 400 && no.to_string().contains("1114"), "{status} {no}");
    // What makes room goes on, and then all does.
    // (When its rows are out of memory too: at the latest when the database closes.)
    c.query_drop("DROP TABLE t").await.unwrap();
    let again = async {
        while n.call("POST", &format!("{all}/{b}/query"), large.clone()).await.0 != StatusCode::OK {
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            n.mysql.control.usage.flush().await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(20), again).await.expect("there is room again");
}

/// An account that is full and deletes rows can write again in all of its databases that are open, and nobody has to do anything else
/// for that. Until then it can't on any node. What was deleted is there still for who goes back to before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_makes_room_by_itself() {
    use tenant_control::{Allowance, Limits, Payer};
    let shared = Shared::new("mysql_makes_room");
    let limits = Some(Limits::new(5, 2_000_000, 100));
    let node = async |name: &str| {
        let n = shared.node(name, None).await;
        n.mysql.control.allowances(Box::new(move |_| Ok(Some(Allowance { account: "usr_a".into(), plan: "free".into(), limits, capped: false }))));
        n.mysql.control.paid_by(Box::new(|_| Ok(Some(Payer { account: "usr_a".into(), percent: 100 }))));
        n.engine.paid_by(|_| Payer { account: "usr_a".into(), percent: 100 });
        n
    };
    let first = node("a").await;
    let n = &first;
    let rows = |many: u32| format!("INSERT INTO t (a) WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {many}) SELECT RANDOM_BYTES(1000) FROM n");
    let (mut ids, mut urls, mut clients) = (Vec::new(), Vec::new(), Vec::new());
    for name in ["a", "b"] {
        let (id, url) = n.create(name).await;
        let mut c = n.connect(&url).await.unwrap();
        c.query_drop("CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, a VARBINARY(1000))").await.unwrap();
        c.query_drop(rows(950)).await.unwrap();
        ids.push(id);
        urls.push(url);
        clients.push(c);
    }
    clients[1].query_drop(rows(300)).await.unwrap();
    // (One that goes to sleep just now can't say how large it is. The next time it has said so itself.)
    let counted = async {
        while n.mysql.control.catalog.held("usr_a").unwrap().stored_bytes <= 2_000_000 {
            n.mysql.control.usage.flush().await;
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(20), counted).await.expect("what they store is counted");
    let refused = |e: mysql_async::Error| match e {
        mysql_async::Error::Server(e) if e.code == 1114 => e.message,
        e => panic!("{e}"),
    };
    for c in &mut clients {
        let said = refused(c.query_drop(rows(1)).await.unwrap_err());
        assert!(said.starts_with("The table 't' is full: the account's databases store 1 MB more"), "{said}");
    }
    // On another node it's as full as it was.
    drop(clients);
    n.closed().await;
    let n = &node("b").await;
    let mut clients = Vec::new();
    for url in &urls {
        let mut c = n.connect(url).await.unwrap();
        refused(c.query_drop(rows(1)).await.unwrap_err());
        clients.push(c);
    }
    let before = code_sql::now_ms();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    clients[0].query_drop("DELETE FROM t WHERE id > 1").await.unwrap();
    let began = std::time::Instant::now();
    for c in &mut clients {
        while let Err(e) = c.query_drop(rows(1)).await {
            let said = refused(e);
            assert!(began.elapsed() < std::time::Duration::from_secs(90), "no room yet: {said}");
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        }
    }
    println!("rows got in again after {:?}", began.elapsed());
    drop(clients);
    n.ok("POST", &format!("/v1/mysql/databases/{}/restore", ids[0]), json!({ "at_ms": before })).await;
    assert_eq!(n.console(&ids[0], "SELECT COUNT(*) FROM t").await, json!([[950]]));
}

/// What is left is said of what was there when it was counted, about once a minute. A database that closes and opens again before the next
/// time has what it wrote since still taken off.
#[tokio::test(flavor = "multi_thread")]
async fn what_is_left_is_left_once_however_often_it_opens() {
    use tenant_control::{Allowance, Limits, Payer};
    let shared = Shared::new("mysql_left_once");
    let n = shared.node("a", None).await;
    let limits = Some(Limits::new(2, 2_000_000, 10));
    n.mysql.control.allowances(Box::new(move |_| Ok(Some(Allowance { account: "usr_a".into(), plan: "free".into(), limits, capped: false }))));
    n.mysql.control.paid_by(Box::new(|_| Ok(Some(Payer { account: "usr_a".into(), percent: 100 }))));
    n.engine.paid_by(|_| Payer { account: "usr_a".into(), percent: 100 });
    let (id, _) = n.create("a").await;
    n.console(&id, "CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, a BLOB)").await;
    let rows = |many: u32| json!({ "sql": format!("INSERT INTO t (a) WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {many} / 2) SELECT CONCAT(RANDOM_BYTES(1000), RANDOM_BYTES(1000)) FROM n") });
    let path = format!("/v1/mysql/databases/{id}/query");
    for (many, fits) in [(1_200, true), (1_200, false), (500, true), (500, false)] {
        n.closed().await;
        let (status, said) = n.call("POST", &path, rows(many)).await;
        assert!(if fits { status == StatusCode::OK } else { status == 400 && said.to_string().contains("1114") }, "{many}: {status} {said}");
    }
    // Nothing was counted in between: the catalog says nothing of all this yet.
    assert_eq!(n.mysql.control.catalog.held("usr_a").unwrap().stored_bytes, 0);
}

/// Whoever deletes another database has no more than before of what they have written since the last count.
#[tokio::test(flavor = "multi_thread")]
async fn what_was_written_isnt_given_back_by_making_room() {
    use tenant_control::{Allowance, Limits, Payer};
    let shared = Shared::new("mysql_made_room");
    let n = shared.node("a", None).await;
    let limits = Some(Limits::new(5, 2_000_000, 10));
    n.mysql.control.allowances(Box::new(move |_| Ok(Some(Allowance { account: "usr_a".into(), plan: "free".into(), limits, capped: false }))));
    n.mysql.control.paid_by(Box::new(|_| Ok(Some(Payer { account: "usr_a".into(), percent: 100 }))));
    n.engine.paid_by(|_| Payer { account: "usr_a".into(), percent: 100 });
    let ((_, url), all) = (n.create("a").await, "/v1/mysql/databases");
    let mut c = n.connect(&url).await.unwrap();
    c.query_drop("CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, a BLOB)").await.unwrap();
    // (It keeps the database open.)
    let mut open = n.connect(&url).await.unwrap();
    open.query_drop("BEGIN").await.unwrap();
    open.query_drop("SELECT * FROM t").await.unwrap();
    let rows = |many: u32| format!("INSERT INTO t (a) WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {many} / 2) SELECT CONCAT(RANDOM_BYTES(1000), RANDOM_BYTES(1000)) FROM n");
    c.query_drop(rows(1_200)).await.unwrap();
    for _ in 0..2 {
        let (other, _) = n.create("other").await;
        n.ok("DELETE", &format!("{all}/{other}"), Value::Null).await;
        n.ok("DELETE", &format!("{all}/{other}/trash"), Value::Null).await;
        let e = c.query_drop(rows(1_200)).await.unwrap_err();
        assert!(matches!(&e, mysql_async::Error::Server(e) if e.code == 1114), "{e}");
    }
    c.query_drop(rows(500)).await.unwrap();
}

/// A client that never lets a database close: what it stores counts all the same, also where nobody set limits or pays for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_database_that_never_closes_shows_what_it_stores() {
    let shared = Shared::new("mysql_never_closes");
    let n = shared.node("a", None).await;
    let (id, url) = n.create("a").await;
    let mut w = n.connect(&url).await.unwrap();
    w.query_drop("CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, a VARBINARY(1000))").await.unwrap();
    // (It keeps the database open.)
    let mut middle = n.connect(&url).await.unwrap();
    middle.query_drop("BEGIN").await.unwrap();
    middle.query_drop("SELECT * FROM t").await.unwrap();
    for written in [300_000, 600_000] {
        w.query_drop("INSERT INTO t (a) WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 300) SELECT RANDOM_BYTES(1000) FROM n").await.unwrap();
        // (As every minute.)
        n.mysql.control.usage.flush().await;
        let stored = n.ok("GET", &format!("/v1/mysql/databases/{id}/usage"), Value::Null).await["storage_bytes"].as_i64().unwrap();
        assert!(stored > written && stored < 3 * written, "{stored} of {written}");
    }
    assert!(n.engine.node.is_loaded(&id));
}

/// An account whose database is written over and over, and never closes, fills no more than so many times what it may store:
/// then nothing is written until there is room.
#[tokio::test(flavor = "multi_thread")]
async fn an_account_that_rewrites_without_end_is_stopped() {
    use tenant_control::{Allowance, Engine as _, Limits, Payer};
    let shared = Shared::new("mysql_stopped");
    let n = shared.node_that_flushes("a", 1 << 20).await;
    let c = &n.mysql.control;
    // (16 MB with its history until nothing new is made, and 32 until nothing is written. Old versions of rows count as data
    // until a merge.)
    let limits = Some(Limits::new(10, 8_000_000, 2));
    c.allowances(Box::new(move |_| Ok(Some(Allowance { account: "usr_a".into(), plan: "free".into(), limits, capped: false }))));
    c.paid_by(Box::new(|_| Ok(Some(Payer { account: "usr_a".into(), percent: 100 }))));
    n.engine.paid_by(|_| Payer { account: "usr_a".into(), percent: 100 });
    let (id, url) = n.create("a").await;
    let mut w = n.connect(&url).await.unwrap();
    w.query_drop("CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, a VARBINARY(1000))").await.unwrap();
    w.query_drop("INSERT INTO t (a) WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 300) SELECT RANDOM_BYTES(1000) FROM n").await.unwrap();
    // One that has written already, and is in the middle of its transaction. It keeps the database open, too.
    let mut middle = n.connect(&url).await.unwrap();
    middle.query_drop("CREATE TABLE u (a INT)").await.unwrap();
    middle.query_drop("BEGIN").await.unwrap();
    middle.query_drop("INSERT INTO u VALUES (1)").await.unwrap();
    let mut refused = None;
    for _ in 0..400 {
        // (What it has is looked at as it was when this was refused: a merge may end just then, and it has less.)
        if let Err(e) = w.query_drop("UPDATE t SET a = RANDOM_BYTES(1000)").await {
            refused = Some(e);
            break;
        }
        c.usage.flush().await;
    }
    let no = refused.unwrap_or_else(|| panic!("nothing stops it: {:?}", c.catalog.held("usr_a")));
    assert!(matches!(&no, mysql_async::Error::Server(e) if e.code == 1290 && e.message.contains("eep a shorter history")), "{no}");
    let held = c.catalog.held("usr_a").unwrap();
    assert!(n.engine.node.is_loaded(&id) && held.all_bytes >= 32_000_000 && held.stored_bytes < 8_000_000, "{held:?}");
    let rows: Option<i64> = w.query_first("SELECT COUNT(*) FROM t").await.unwrap();
    assert_eq!(rows, Some(300));
    for write in ["DELETE FROM t", "DROP TABLE t", "INSERT INTO u VALUES (2)"] {
        assert_eq!(code(w.query_drop(write).await.unwrap_err()), 1290, "{write}");
    }
    middle.query_drop("INSERT INTO u VALUES (3)").await.unwrap();
    middle.query_drop("COMMIT").await.unwrap();
    // A shorter history helps at once, and also after it was only read and closed.
    drop((w, middle));
    n.engine.close(&id).await.unwrap();
    n.ok("PATCH", &format!("/v1/mysql/databases/{id}"), json!({ "history_days": 0 })).await;
    assert_eq!(n.console(&id, "SELECT COUNT(*) FROM t").await, json!([[300]]));
    n.engine.close(&id).await.unwrap();
    c.usage.flush().await;
    let held = c.catalog.held("usr_a").unwrap();
    assert!(held.all_bytes < 16_000_000, "{held:?}");
    let mut w = n.connect(&url).await.unwrap();
    w.query_drop("DELETE FROM t").await.unwrap();
    assert_eq!(n.console(&id, "SELECT a FROM u ORDER BY a").await, json!([[1], [3]]));
}

/// mysql2 for Node sends every number of `execute()` as a double: the row it names is found by the primary key and by
/// an index, and no other is locked. (8.4.13 locks as many.)
#[tokio::test(flavor = "multi_thread")]
async fn a_prepared_double_locks_the_rows_it_names() {
    let shared = Shared::new("mysql_doubles");
    let n = shared.node("test", None).await;
    let (_, url) = n.create("shop").await;
    let (mut a, mut b) = (n.connect(&url).await.unwrap(), n.connect(&url).await.unwrap());
    a.query_drop("CREATE TABLE i (id INT PRIMARY KEY, o INT, big BIGINT, price DECIMAL(20,2), n INT, KEY (o), KEY (big, o), KEY (price))").await.unwrap();
    a.query_drop("INSERT INTO i WITH RECURSIVE x AS (SELECT 1 AS n UNION ALL SELECT n + 1 FROM x WHERE n < 500) SELECT n, n % 100, n % 100, n % 100 + 0.5, n FROM x").await.unwrap();
    for (cond, params, rows) in [
        ("id = ?", vec![3.0], 1), ("id <=> ?", vec![3.0], 1), ("id IN (?, ?)", vec![3.0, 7.0], 2), ("id > ?", vec![495.0], 5), ("id >= ?", vec![495.5], 5), ("id < ?", vec![4.0], 3), ("id BETWEEN ? AND ?", vec![3.0, 5.0], 3), ("o = ?", vec![3.0], 5),
        ("big = ?", vec![3.0], 5), ("big = ? AND o = ?", vec![3.0, 3.0], 5), ("price = ?", vec![3.5], 5), ("id = ?", vec![3.5], 0), ("big = ?", vec![9007199254740994.0], 0),
    ] {
        for q in ["SELECT id FROM i WHERE # FOR UPDATE", "UPDATE i SET n = 0 WHERE #", "DELETE FROM i WHERE #"] {
            let q = q.replace('#', cond);
            a.query_drop("BEGIN").await.unwrap();
            let given: Vec<mysql_async::Value> = params.iter().map(|p| mysql_async::Value::Double(*p)).collect();
            let found = a.exec::<mysql_async::Row, _, _>(&q, given).await.unwrap().len().max(a.affected_rows() as usize);
            let free: Vec<i64> = b.query("SELECT id FROM i FOR UPDATE SKIP LOCKED").await.unwrap();
            a.query_drop("ROLLBACK").await.unwrap();
            assert_eq!(found, rows, "{q} {params:?}");
            // A range may lock the row behind it.
            assert!((rows..=rows + 1).contains(&(500 - free.len())), "{q} {params:?}: {} locked", 500 - free.len());
        }
    }
}

/// What mysql2 for Node sends: numbers as doubles, in LIMIT too, and texts in the connection's collation, which isn't the
/// default of its character set. (As 8.4.13; its own EXECUTE takes neither in a LIMIT.)
#[tokio::test(flavor = "multi_thread")]
async fn parameters_as_drivers_send_them() {
    use mysql_async::Value::{Bytes, Double, NULL};
    let shared = Shared::new("mysql_parameters");
    let n = shared.node("test", None).await;
    let (_, url) = n.create("shop").await;
    let mut c = n.connect(&url).await.unwrap();
    c.query_drop("CREATE TABLE t (id INT PRIMARY KEY, s VARCHAR(20)); INSERT INTO t VALUES (1, 'abc'), (2, 'ABD'), (3, 'x'), (4, 'y'), (5, NULL)").await.unwrap();
    let text = |s: &str| Bytes(s.into());
    let q = "SELECT id FROM t ORDER BY id LIMIT ? OFFSET ?";
    for (limit, offset, found) in [(Double(2.0), Double(1.0), vec![2, 3]), (text("2"), text("1"), vec![2, 3]), (text("2.5"), text("x"), vec![1, 2]), (NULL, Double(0.0), vec![])] {
        assert_eq!(c.exec::<i64, _, _>(q, (&limit, &offset)).await.unwrap(), found, "{limit:?} {offset:?}");
    }
    for bad in [Double(2.5), Double(-1.0), Double(1e20), Double(f64::NAN)] {
        let e = c.exec_drop(q, (&bad, 0)).await.unwrap_err();
        assert!(e.to_string().contains("Incorrect arguments to mysqld_stmt_execute"), "{bad:?}: {e}");
    }
    c.exec_drop("UPDATE t SET s = 'z' ORDER BY id DESC LIMIT ?", (Double(1.0),)).await.unwrap();
    assert_eq!(c.affected_rows(), 1);
    assert_eq!(c.exec_first::<i64, _, _>("SELECT MAX(n) FROM (SELECT NTILE(?) OVER (ORDER BY id) n FROM t) x", (Double(2.0),)).await.unwrap(), Some(2));
    assert_eq!(c.exec_first::<i64, _, _>("SELECT MAX(n) FROM (SELECT COUNT(*) OVER (ORDER BY id ROWS ? PRECEDING) n FROM t) x", (Double(1.0),)).await.unwrap(), Some(2));
    c.query_drop("PREPARE p FROM 'SELECT id FROM t LIMIT ?'; SET @a = '2'").await.unwrap();
    assert_eq!(code(c.query_drop("EXECUTE p USING @a").await.unwrap_err()), 1210);

    for names in ["utf8mb4_unicode_ci", "utf8mb4_general_ci", "utf8mb4_0900_ai_ci"] {
        c.query_drop(format!("SET NAMES utf8mb4 COLLATE {names}")).await.unwrap();
        assert_eq!(c.exec::<i64, _, _>("SELECT id FROM t WHERE s LIKE CONCAT('%', ?, '%') ORDER BY id", ("ab",)).await.unwrap(), [1, 2], "{names}");
        assert_eq!(c.exec_first::<(String, i64, i64), _, _>("SELECT COLLATION(?), COERCIBILITY(?), ? = 'É'", ("a", "a", "é")).await.unwrap(), Some((names.into(), 4, 1)));
    }
    c.query_drop("SET NAMES utf8mb4 COLLATE utf8mb4_bin").await.unwrap();
    assert_eq!(c.exec_first::<i64, _, _>("SELECT ? = ?", ("É", "é")).await.unwrap(), Some(0));
    c.query_drop("SET collation_connection = latin1_swedish_ci").await.unwrap();
    assert_eq!(c.exec_first::<(String, i64), _, _>("SELECT HEX(?), CHAR_LENGTH(?)", ("é", "é")).await.unwrap(), Some(("E9".into(), 1)));
    c.query_drop("SET NAMES utf8mb4").await.unwrap();
    c.exec_drop("CREATE TABLE made SELECT id, ? w FROM t WHERE id = ? OR s = ?", ("abc", 2.0, "x")).await.unwrap();
    assert_eq!(c.query::<(i64, String), _>("SELECT * FROM made ORDER BY id").await.unwrap(), [(2, "abc".into()), (3, "abc".into())]);
    // A client that counts the rows it found is told of one that was as it is to be.
    let same = "INSERT INTO t VALUES (?, 'x') ON DUPLICATE KEY UPDATE s = 'x'";
    c.exec_drop(same, (3,)).await.unwrap();
    assert_eq!(c.affected_rows(), 0);
    let mut found = mysql_async::Conn::new(mysql_async::OptsBuilder::from_opts(mysql_async::Opts::from_url(&url).unwrap()).tcp_port(n.port).prefer_socket(false).client_found_rows(true)).await.unwrap();
    for (id, told) in [(3, 1), (4, 2), (40, 1)] {
        found.exec_drop(same, (id,)).await.unwrap();
        assert_eq!(found.affected_rows(), told, "{id}");
    }
    c.query_drop("DELETE FROM t WHERE id = 40").await.unwrap();
    // Not a number equals no row, by an index or without one.
    assert_eq!(c.exec::<i64, _, _>("SELECT id FROM t WHERE id = ? OR id IN (?, 3) OR id + 0 = ?", (f64::NAN, f64::NAN, f64::NAN)).await.unwrap(), [3]);
}

/// A database has so many queries over HTTP at a time and no more. Those whose clients go are stopped, and others have their places.
#[tokio::test(flavor = "multi_thread")]
async fn queries_nobody_waits_for_leave_their_places_to_others() {
    let shared = Shared::new("mysql_places");
    let n = std::sync::Arc::new(shared.node("test", None).await);
    // (Few of them: all have to be at work before the first is over, on a busy machine too.)
    n.engine.queries_at_a_time(20);
    let (id, _) = n.create("shop").await;
    let path = format!("/v1/mysql/databases/{id}/query");
    n.console(&id, "CREATE USER ann IDENTIFIED BY 'a long password of hers'").await;
    let mut all = tokio::task::JoinSet::<()>::new();
    for _ in 0..24 {
        let (n, path) = (n.clone(), path.clone());
        // (Again, when it's refused: the query that looks may have had the last place just then, and nobody took it afterwards.)
        all.spawn(async move {
            loop {
                n.call("POST", &path, json!({ "sql": "SELECT SLEEP(29)" })).await;
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        });
    }
    let is_answered = async |with: StatusCode| {
        let looks = async {
            loop {
                let (status, said) = n.call("POST", &path, json!({ "sql": "SELECT 1" })).await;
                assert!(status == StatusCode::OK || said["code"] == "busy", "{status} {said}");
                if status == with {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(20), looks).await.unwrap_or_else(|_| panic!("it was never answered with {with}"));
    };
    is_answered(StatusCode::SERVICE_UNAVAILABLE).await;
    // Whoever holds them all can still be thrown out.
    n.ok("DELETE", &format!("/v1/mysql/databases/{id}/users/ann"), Value::Null).await;
    // Their clients go.
    drop(all);
    is_answered(StatusCode::OK).await;
}

/// A node that stops lets all its databases go at once, while their clients wait: none of them asks the catalog anything. What each
/// stores is weighed by the history it is to keep by then all the same, whoever changed that while it was open.
#[tokio::test(flavor = "multi_thread")]
async fn databases_close_without_asking_the_catalog() {
    let mut shared = Shared::new("mysql_asks_nobody");
    shared.unload_after = std::time::Duration::from_secs(600);
    let n = shared.node("test", None).await;
    let c = &n.mysql.control;
    let mut ids = Vec::new();
    for i in 0..12 {
        ids.push(n.create(&format!("d{i}")).await.0);
    }
    // What it stores of its own without any history, and with a week of it.
    let weighs = async |id: &str| {
        let week = std::time::Duration::from_secs(7 * 86_400);
        let w = c.log.weigh(&c.catalog.live(id).unwrap().tenant, &[std::time::Duration::ZERO, week]).await.unwrap().1;
        (w[0] as i64, w[1] as i64)
    };
    for id in &ids[..2] {
        n.console(id, "CREATE TABLE t (a VARBINARY(1000))").await;
        n.console(id, "INSERT INTO t WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 300) SELECT RANDOM_BYTES(1000) FROM n").await;
        // (What was written over is history once it's merged, which happens while the database is open.)
        let rewrites = async {
            loop {
                n.console(id, "UPDATE t SET a = RANDOM_BYTES(1000)").await;
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                tenant_control::Engine::close(&*n.engine, id).await.unwrap();
                let (now, all) = weighs(id).await;
                if now * 2 < all {
                    break;
                }
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(60), rewrites).await.expect("it has history");
    }
    for id in &ids {
        n.console(id, "SELECT 1").await;
    }
    let stored = |id: &str| c.usage.totals(id, 1).unwrap().storage_bytes;
    c.usage.flush().await;
    let had = [stored(&ids[0]), stored(&ids[1])];
    // One by its own node, and one as another node does it: that is heard of within a minute.
    n.ok("PATCH", &format!("/v1/mysql/databases/{}", ids[0]), json!({ "history_days": 0 })).await;
    c.catalog.sql().execute("UPDATE databases SET history_ms = 0 WHERE id = ?1", [&ids[1]]).unwrap();
    n.console(&ids[1], "SELECT 1").await;
    c.usage.flush().await;
    assert_eq!(n.engine.node.loaded(), 12);

    let before = c.catalog.sql().reads();
    n.front.shutdown().await;
    // (Something of the node's own may look just then.)
    let asked = c.catalog.sql().reads() - before;
    assert!(n.engine.node.loaded() == 0 && asked < 4, "12 databases closed with {asked} questions");
    c.usage.flush().await;
    for (id, had) in ids.iter().zip(had) {
        let now = weighs(id).await.0;
        // (The manifest counts too, and what it says of itself may be a digit longer.)
        assert!((stored(id) - now).abs() < 1000 && now * 3 / 2 < had, "{} of {now}, and it had {had}", stored(id));
    }
}

/// A node that takes over many databases opens them at once: each asks for its row at most, together for what their accounts may do, and
/// who pays isn't asked again, as each client's waking has just heard it. If that isn't who the catalog knows, it is.
#[tokio::test(flavor = "multi_thread")]
async fn loads_that_begin_together_ask_together() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use tenant_control::{Allowance, For, Limits, Payer};
    let mut shared = Shared::new("mysql_loads");
    shared.unload_after = std::time::Duration::from_secs(3);
    let n = shared.node("test", None).await;
    let c = &n.mysql.control;
    let accounts = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let asked = accounts.clone();
    c.allowances(Box::new(move |of| {
        let account = match of {
            For::Account(a) => a.to_string(),
            _ => "usr_a".into(),
        };
        if let For::Account(a) = of {
            asked.lock().push(a.into());
        }
        Ok(Some(Allowance { account, plan: "free".into(), limits: Some(Limits::new(100, 8_000_000, 2)), capped: false }))
    }));
    let (pays, moved) = (Arc::new(AtomicUsize::new(0)), Arc::new(parking_lot::Mutex::new(String::new())));
    let (counts, elsewhere) = (pays.clone(), moved.clone());
    n.engine.paid_by(move |id| {
        counts.fetch_add(1, SeqCst);
        Payer { account: if *elsewhere.lock() == id { "usr_b" } else { "usr_a" }.into(), percent: 100 }
    });
    let mut clients = Vec::new();
    for i in 0..12 {
        let (id, url) = n.create(&format!("d{i}")).await;
        let mut client = n.connect(&url).await.unwrap();
        client.query_drop("CREATE TABLE t (id INT)").await.unwrap();
        clients.push((id, client));
    }
    let ((gone, _), one) = (n.create("gone").await, clients[0].0.clone());
    let mut all = async || {
        // (The clients sleep, and their databases are let go under them.)
        n.closed().await;
        accounts.lock().clear();
        let before = (c.catalog.entries_asked(), pays.load(SeqCst));
        let mut wake = tokio::task::JoinSet::new();
        for (id, mut client) in clients.drain(..) {
            wake.spawn(async move {
                client.query_drop("SELECT * FROM t").await.unwrap();
                (id, client)
            });
        }
        clients = wake.join_all().await;
        assert_eq!(n.engine.node.loaded(), 12);
        (c.catalog.entries_asked() - before.0, pays.load(SeqCst) - before.1, std::mem::take(&mut *accounts.lock()))
    };
    // (Another one that is deleted: what accounts may do is asked anew.)
    n.ok("DELETE", &format!("/v1/mysql/databases/{gone}"), Value::Null).await;
    let (rows, payers, rooms) = all().await;
    // (Those that wait for the catalog are in one question: `tenant_control::together`. This one answers at once.)
    assert!((1..=12).contains(&rows) && payers == 12 && (1..=2).contains(&rooms.len()), "12 loads asked {rows} times for rows, {payers} for who pays, and for {rooms:?}");

    // The project of one went to another account while it slept.
    moved.lock().push_str(&one);
    let (_, payers, rooms) = all().await;
    assert!(payers == 13 && rooms.contains(&"usr_b".to_string()), "{payers} {rooms:?}");
}

/// What an account may do takes long to find out: its database opens after two seconds with what was said last, and the answer holds as
/// soon as it's there. Once it's known to be full it stays so, also when nobody can tell.
#[tokio::test(flavor = "multi_thread")]
async fn a_load_waits_two_seconds_for_what_its_account_may_do() {
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use tenant_control::{Allowance, For, Limits, Payer};
    #[derive(Clone, Copy)]
    enum Says {
        Anything,
        FullAfter(Duration),
        Nothing,
    }
    let mut shared = Shared::new("mysql_slow_answer");
    shared.unload_after = Duration::from_secs(1);
    let n = shared.node("test", None).await;
    let c = &n.mysql.control;
    let says = Arc::new(parking_lot::Mutex::new(Says::Anything));
    let now = says.clone();
    c.allowances(Box::new(move |of| {
        let says = *now.lock();
        let limits = match (says, of) {
            (Says::Anything, _) => None,
            (Says::FullAfter(long), For::Account(_)) => {
                std::thread::sleep(long);
                Some(Limits::new(100, 1000, 100_000))
            }
            (Says::FullAfter(_), _) => None,
            (Says::Nothing, _) => return Err("nobody can tell".into()),
        };
        Ok(Some(Allowance { account: "usr_a".into(), plan: "free".into(), limits, capped: false }))
    }));
    n.engine.paid_by(|_| Payer { account: "usr_a".into(), percent: 100 });
    let (_, url) = n.create("a").await;
    let (other, another) = (n.create("b").await.0, n.create("c").await.0);
    let mut client = n.connect(&url).await.unwrap();
    client.query_drop("CREATE TABLE t (id INT AUTO_INCREMENT PRIMARY KEY, a VARBINARY(1000))").await.unwrap();
    const WRITES: &str = "INSERT INTO t (a) WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 300) SELECT RANDOM_BYTES(1000) FROM n";
    client.query_drop(WRITES).await.unwrap();
    n.closed().await;
    c.usage.flush().await;
    *says.lock() = Says::FullAfter(Duration::from_secs(5));
    // (Deleting asks for nothing, and what accounts may do is asked anew after it.)
    n.ok("DELETE", &format!("/v1/mysql/databases/{other}"), Value::Null).await;

    let began = Instant::now();
    client.query_drop("SELECT 1 FROM t LIMIT 1").await.unwrap();
    let opened = began.elapsed();
    assert!(opened >= Duration::from_millis(1900) && opened < Duration::from_millis(4500), "it opened after {opened:?}");
    client.query_drop(WRITES).await.unwrap();
    let refused = async {
        loop {
            if let Err(e) = client.query_drop(WRITES).await {
                return code(e);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let refused = tokio::time::timeout(Duration::from_secs(20), refused).await.expect("the answer holds once it's there");
    assert!(refused == 1114 && began.elapsed() >= Duration::from_millis(4900), "{refused} after {:?}", began.elapsed());

    *says.lock() = Says::Nothing;
    n.closed().await;
    n.ok("DELETE", &format!("/v1/mysql/databases/{another}"), Value::Null).await;
    assert_eq!(code(client.query_drop(WRITES).await.unwrap_err()), 1114);
}
