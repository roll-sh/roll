//! `/v1/mysql` over HTTP requests to the router in this process, and who the users let in. The
//! engine here answers what the test told it to: SQL has its tests in mysql-engine.

use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use mysql_control::held::Room;
use mysql_control::sql::{Answer, Query, Rows, Value as Sql, refused};
use mysql_control::users::{Access, Login};
use mysql_engine::Verifier;
use mysql_control::{Address, Engine, Mysql, PRODUCT};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tenant_control::{Catalog, Database, Fut, Result, Usage};
use tenant_log::{At, Log, State};
use tower::ServiceExt;

/// As in rolld: what a statement takes while it is bound is counted, and bounded.
#[global_allocator]
static ALLOCATOR: thread_heap::Counting<std::alloc::System> = thread_heap::Counting(std::alloc::System);

/// Answers each statement with the rows of the first entry whose text it contains, and keeps what
/// it was asked.
#[derive(Default)]
struct Told {
    log: Option<Arc<Log>>,
    rows: Vec<(&'static str, Vec<Vec<Sql>>)>,
    asked: Mutex<Vec<(String, Query)>>,
    ended: Mutex<Vec<String>>,
    /// So long every query takes.
    takes: Mutex<Duration>,
    /// Nobody can tell what became of any.
    unsure: AtomicBool,
}

impl tenant_control::Engine for Told {
    fn create<'a>(&'a self, tenant: &'a str, keep: Duration) -> Fut<'a, Result<()>> {
        Box::pin(async move { Ok(self.log.as_ref().unwrap().create(tenant, State::default(), keep).await?) })
    }
    fn branch<'a>(&'a self, from: &'a str, to: &'a str, at: At, keep: Duration) -> Fut<'a, Result<()>> {
        Box::pin(async move { Ok(self.log.as_ref().unwrap().branch(from, to, at, keep).await?) })
    }
    fn close<'a>(&'a self, _: &'a str) -> Fut<'a, anyhow::Result<()>> {
        Box::pin(async { Ok(()) })
    }
    fn is_open(&self, _: &str) -> bool {
        false
    }
    fn wake<'a>(&'a self, _: &'a Database) -> Fut<'a, Result<()>> {
        Box::pin(async { Ok(()) })
    }
    fn forget(&self, c: &code_sql::Conn<'_>, id: &str) -> code_sql::Result<()> {
        mysql_control::users::forget(c, id)
    }
}

impl Engine for Told {
    fn room_for(&self, id: &str) -> Room {
        let bytes = 64 << 20;
        Room::new(budget::Budget::new(budget::Share { node: bytes, owner: bytes, database: bytes }).nothing(&budget::Who::new(id, id)))
    }
    fn run_in<'a>(&'a self, d: &'a Database, q: Query, room: Room) -> Fut<'a, Result<(Answer, Room)>> {
        Box::pin(async move {
            self.asked.lock().unwrap().push((d.id.clone(), q.clone()));
            let takes = *self.takes.lock().unwrap();
            tokio::time::sleep(takes).await;
            if self.unsure.load(Relaxed) {
                return Err(tenant_control::Error::Uncertain("it may be stored or not".into()));
            }
            let mut results = Vec::new();
            for (n, s) in q.statements.iter().enumerate() {
                // (Nobody has an account that only the database knows.)
                if s.sql.contains("USER_ATTRIBUTES") {
                    results.push(Rows { rows: vec![vec![Sql::Integer(0)]], ..Default::default() });
                    continue;
                }
                let rows = self.rows.iter().find(|(part, _)| s.sql.contains(part)).ok_or_else(|| refused(format!("nothing told for {}", s.sql), 1146, "42S02", n))?;
                results.push(Rows { rows: rows.1.clone(), ..Default::default() });
            }
            Ok((Answer { results, ms: 0.0, changed_nothing: false }, room))
        })
    }
    fn users_changed<'a>(&'a self, _: &'a str) -> Fut<'a, ()> {
        Box::pin(async {})
    }
    fn end_user<'a>(&'a self, l: &'a Login) -> Fut<'a, ()> {
        Box::pin(async move { self.ended.lock().unwrap().push(format!("{}.{}", l.user, l.db)) })
    }
    fn info(&self) -> Value {
        json!({ "mysql_version": "8.4.13", "limits": { "max_statement_ms": 30_000 } })
    }
}

struct Node {
    _dir: tempfile::TempDir,
    mysql: Arc<Mysql>,
    told: Arc<Told>,
}

impl Node {
    async fn start(address: Address, rows: Vec<(&'static str, Vec<Vec<Sql>>)>) -> Node {
        let dir = tempfile::tempdir().unwrap();
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("mysql.db")), "mysql_control").unwrap();
        let catalog = Catalog::open(db, PRODUCT).unwrap();
        let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(dir.path().join("objects"))).unwrap();
        let log = Log::start("test", objects, Default::default()).await.unwrap();
        let told = Arc::new(Told { log: Some(log.clone()), rows, ..Default::default() });
        let mysql = Mysql::new(catalog.clone(), Usage::new(catalog), log, told.clone(), "local", address).unwrap();
        Node { _dir: dir, mysql, told }
    }

    async fn call(&self, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        let body = if body.is_null() { Body::empty() } else { Body::from(body.to_string()) };
        let req = Request::builder().method(method).uri(path).body(body).unwrap();
        let r = mysql_control::api::router(self.mysql.clone()).oneshot(req).await.unwrap();
        let status = r.status();
        (status, serde_json::from_slice(&axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap()).unwrap_or(Value::Null))
    }

    async fn ok(&self, method: &str, path: &str, body: Value) -> Value {
        let (status, v) = self.call(method, path, body).await;
        assert!(status.is_success(), "{method} {path}: {status} {v}");
        v
    }
}

fn shared() -> Address {
    Address::Shared { host: "127.0.0.1".into(), port: 3306, tls: false }
}

fn verifier(password: &str) -> [u8; 32] {
    use roll_crypto::sha2::{Digest, Sha256};
    Sha256::digest(Sha256::digest(password.as_bytes())).as_slice().try_into().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_user_is_let_in_by_its_password_until_it_changes() {
    let n = Node::start(Address::Domain("mysql.eu.roll.sh".into()), vec![]).await;
    let d = n.ok("POST", "/v1/mysql/databases", json!({ "name": "shop" })).await;
    let id = d["id"].as_str().unwrap();
    let password = d["user"]["password"].as_str().unwrap();
    assert_eq!(d["user"]["url"], format!("mysql://app:{password}@{id}.mysql.eu.roll.sh:3306/app"));
    assert_eq!(d["connection"], json!({ "host": format!("{id}.mysql.eu.roll.sh"), "port": 3306, "tls": true, "schema": "app" }));
    // What a login is checked with, and whether it may write.
    let login = |user: &str| {
        let users = &n.mysql.users;
        let records = users.records(id, user).unwrap()?;
        Some((records.first()?.verifier, users.access_of(id, user).unwrap()?))
    };
    assert!(login("app").unwrap() == (Verifier::Is(verifier(password)), Access::Full));
    assert!(n.mysql.users.records("my-other", "app").unwrap().is_none());
    // Several at a time, in their order. What can't be a name doesn't spoil the question for the others.
    let long = "x".repeat(300);
    let of = [(id, "app"), ("my-other", "app"), (id, "a\0b"), ("my\0", "app"), (id, long.as_str()), (id, "nobody"), (id, "\"'\\"), (id, "app")];
    let all = n.mysql.users.records_of(&of.map(|(db, user)| (db.to_string(), user.to_string()))).unwrap();
    let found: Vec<_> = all.iter().map(|r| r.as_ref().map(|r| r.len())).collect();
    assert_eq!(found, [Some(1), None, None, None, None, Some(0), Some(0), Some(1)]);
    assert!(n.mysql.users.records_of(&[]).unwrap().is_empty());

    let users = format!("/v1/mysql/databases/{id}/users");
    let r = n.ok("POST", &users, json!({ "name": "report", "access": "read_only" })).await;
    assert_eq!((login("report").unwrap().1, &r["login"]), (Access::ReadOnly, &json!("report")));
    assert_eq!(n.call("POST", &users, json!({ "name": "report" })).await.1["code"], "exists");
    for name in ["a.b", "roll", ""] {
        assert_eq!(n.call("POST", &users, json!({ "name": name })).await.1["code"], "invalid");
    }
    let new = n.ok("POST", &format!("{users}/report/password"), Value::Null).await;
    assert_ne!(new["password"], r["password"]);
    assert!(login("report").unwrap().0 == Verifier::Is(verifier(new["password"].as_str().unwrap())));
    let detail = n.ok("GET", &format!("/v1/mysql/databases/{id}"), Value::Null).await;
    assert_eq!((detail["users"][1]["name"].as_str(), detail["users"][1].get("password")), (Some("report"), None));

    // Connections of the old password end, and so do a deleted user's.
    assert_eq!(std::mem::take(&mut *n.told.ended.lock().unwrap()), [format!("report.{id}")]);
    n.ok("DELETE", &format!("{users}/report"), Value::Null).await;
    assert!(login("report").is_none());
    assert_eq!(*n.told.ended.lock().unwrap(), [format!("report.{id}")]);
    n.ok("DELETE", &format!("/v1/mysql/databases/{id}"), Value::Null).await;
    assert!(login("app").is_none(), "a deleted database lets nobody in");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_branch_has_a_password_of_its_own_and_none_of_the_parents_users() {
    let n = Node::start(shared(), vec![]).await;
    let d = n.ok("POST", "/v1/mysql/databases", json!({ "name": "main" })).await;
    let id = d["id"].as_str().unwrap();
    assert!(d["user"]["url"].as_str().unwrap().contains(&format!("//app.{id}:rlmy_")), "{d}");
    n.ok("POST", &format!("/v1/mysql/databases/{id}/users"), json!({ "name": "extra" })).await;
    let b = n.ok("POST", &format!("/v1/mysql/databases/{id}/branches"), json!({ "name": "try" })).await;
    assert_eq!((&b["name"], &b["parent_id"]), (&json!("try"), &json!(id)));
    assert_ne!(b["user"]["password"], d["user"]["password"]);
    let users = n.ok("GET", &format!("/v1/mysql/databases/{}/users", b["id"].as_str().unwrap()), Value::Null).await;
    assert_eq!(users.as_array().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn queries_run_in_app_and_the_schema_is_put_together() {
    let t = |s: &str| Sql::Text(s.into());
    let n = Node::start(
        shared(),
        vec![
            ("SELECT 1", vec![vec![Sql::Integer(1)]]),
            (".schemata", vec![vec![t("app")]]),
            (".tables", vec![vec![t("app"), t("a`b"), t("BASE TABLE"), t("")], vec![t("app"), t("v"), t("VIEW"), t("VIEW")]]),
            (".columns", vec![vec![t("app"), t("a`b"), t("id"), t("bigint"), t("NO"), Sql::Null, t("auto_increment"), t("PRI"), t("")]]),
            (
                ".statistics",
                vec![
                    vec![t("app"), t("a`b"), t("PRIMARY"), Sql::Integer(0), t("BTREE"), t("id")],
                    vec![t("app"), t("a`b"), t("two"), Sql::Integer(1), t("BTREE"), t("x")],
                    vec![t("app"), t("a`b"), t("two"), Sql::Integer(1), t("BTREE"), Sql::Null],
                ],
            ),
            (".key_column_usage", vec![vec![t("app"), t("a`b"), t("fk"), t("x"), t("app"), t("c"), t("id"), t("NO ACTION"), t("CASCADE")]]),
            ("SHOW CREATE TABLE `app`.`a``b`", vec![vec![t("a`b"), t("CREATE TABLE …")]]),
            ("SHOW CREATE TABLE `app`.`v`", vec![vec![t("v"), t("CREATE VIEW …"), t("utf8mb4")]]),
        ],
    )
    .await;
    let d = n.ok("POST", "/v1/mysql/databases", json!({ "name": "a" })).await;
    let one = format!("/v1/mysql/databases/{}", d["id"].as_str().unwrap());
    n.ok("POST", &format!("{one}/query"), json!({ "sql": "SELECT 1" })).await;
    assert_eq!(n.told.asked.lock().unwrap()[0].1.schema.as_deref(), Some("app"));
    let (status, e) = n.call("POST", &format!("{one}/query"), json!({ "sql": "SELECT 2" })).await;
    assert_eq!((status, &e["code"], &e["errno"], &e["sqlstate"]), (StatusCode::BAD_REQUEST, &json!("sql"), &json!(1146), &json!("42S02")));
    assert_eq!(n.call("POST", &format!("{one}/query"), json!({ "sql": "SELECT 1", "params": { "a": 1 } })).await.1["code"], "invalid");

    let s = n.ok("GET", &format!("{one}/schema?schema=app"), Value::Null).await;
    assert!(n.told.asked.lock().unwrap().iter().skip(2).all(|(_, q)| q.read_only));
    let table = &s["tables"][0];
    assert_eq!((&s["schemas"], &table["kind"], &table["sql"], &s["tables"][1]["kind"]), (&json!(["app"]), &json!("table"), &json!("CREATE TABLE …"), &json!("view")));
    assert_eq!(table["columns"][0], json!({ "name": "id", "type": "bigint", "nullable": false, "default": null, "extra": "auto_increment", "key": "PRI", "comment": "" }));
    assert_eq!(table["indexes"][1], json!({ "name": "two", "unique": false, "type": "BTREE", "columns": ["x", null] }));
    assert_eq!(table["foreign_keys"][0]["on_delete"], "CASCADE");
}

/// Whoever deletes a user, or gives them a new password, and goes before the answer: their connections end all the same. So they do
/// when nobody knows whether it was done.
#[tokio::test(flavor = "multi_thread")]
async fn a_users_connections_end_also_when_nobody_waits_for_that() {
    use mysql_control::users::Logins;
    use mysql_engine::{Directory, LoginRecord};
    let n = Node::start(shared(), vec![("DROP USER", vec![]), ("ALTER USER", vec![])]).await;
    let d = n.ok("POST", "/v1/mysql/databases", json!({ "name": "shop" })).await;
    let id = d["id"].as_str().unwrap();
    let sql = Logins { users: n.mysql.users.clone(), db: id.into() };
    sql.put(LoginRecord { id: 7, user: "ann".into(), host: "%".into(), verifier: Verifier::Is([9; 32]), locked: false, require_tls: false, max_connections: 0, owners: false, before: None }).await.unwrap();
    n.told.unsure.store(true, Relaxed);
    let (status, _) = n.call("POST", &format!("/v1/mysql/databases/{id}/users/ann/password"), Value::Null).await;
    assert_eq!((status, n.told.ended.lock().unwrap().pop()), (StatusCode::INTERNAL_SERVER_ERROR, Some(format!("ann.{id}"))));
    n.told.unsure.store(false, Relaxed);
    *n.told.takes.lock().unwrap() = Duration::from_millis(200);
    for (method, path) in [("POST", "/password"), ("DELETE", "")] {
        let path = format!("/v1/mysql/databases/{id}/users/ann{path}");
        let asks = n.call(method, &path, Value::Null);
        assert!(tokio::time::timeout(Duration::from_millis(50), asks).await.is_err(), "it was answered already");
        let ends = async { while n.told.ended.lock().unwrap().pop().is_none() { tokio::time::sleep(Duration::from_millis(10)).await } };
        tokio::time::timeout(Duration::from_secs(5), ends).await.unwrap_or_else(|_| panic!("{method} {path}: they go on"));
    }
    assert!(n.mysql.users.records(id, "ann").unwrap().is_none_or(|r| r.is_empty()));
}

/// One made in SQL is in the same list, gets a new password the same way, and keeps the one it has when
/// something else about it changes. A branch has nobody of its parent's who could log in.
#[tokio::test(flavor = "multi_thread")]
async fn users_made_in_sql_are_the_same_records() {
    use mysql_control::users::Logins;
    use mysql_engine::{Directory, LoginRecord};
    let n = Node::start(shared(), vec![("DROP USER", vec![]), ("ALTER USER", vec![])]).await;
    let d = n.ok("POST", "/v1/mysql/databases", json!({ "name": "shop" })).await;
    let id = d["id"].as_str().unwrap();
    let users = format!("/v1/mysql/databases/{id}/users");
    let sql = Logins { users: n.mysql.users.clone(), db: id.into() };
    let record = |verifier, locked| LoginRecord { id: 7, user: "o'neil".into(), host: "10.%".into(), verifier, locked, require_tls: true, max_connections: 3, owners: false, before: None };
    sql.put(record(Verifier::Is([9; 32]), false)).await.unwrap();
    // Locked, with the password it had.
    sql.put(record(Verifier::Unchanged, true)).await.unwrap();
    let kept = n.mysql.users.records(id, "o'neil").unwrap().unwrap();
    assert!(kept == [record(Verifier::Is([9; 32]), true)]);
    let listed = n.ok("GET", &users, Value::Null).await;
    assert_eq!((&listed[1]["name"], &listed[1]["access"], &listed[1]["host"], &listed[1]["can_log_in"]), (&json!("o'neil@10.%"), &Value::Null, &json!("10.%"), &json!(false)));

    // A name is somebody's, whoever made them.
    sql.put(LoginRecord { id: 8, user: "ann".into(), host: "%".into(), ..record(Verifier::None, false) }).await.unwrap();
    assert_eq!(n.call("POST", &users, json!({ "name": "ann" })).await.1["code"], "exists");
    let taken = sql.put(LoginRecord { id: 9, user: "app".into(), host: "%".into(), ..record(Verifier::None, false) }).await;
    assert_eq!(taken.unwrap_err().code, 1396);

    // It is changed and dropped where its account is, which tells the record.
    let new = n.ok("POST", &format!("{users}/ann@%25/password"), Value::Null).await;
    assert_eq!(n.told.asked.lock().unwrap().last().unwrap().1.statements[0].sql, format!("ALTER USER `ann`@`%` IDENTIFIED BY '{}'", new["password"].as_str().unwrap()));
    n.ok("DELETE", &format!("{users}/ann@%25"), Value::Null).await;
    assert_eq!(n.told.asked.lock().unwrap().last().unwrap().1.statements[0].sql, "DROP USER `ann`@`%`");
    assert_eq!(n.ok("GET", &users, Value::Null).await.as_array().unwrap().len(), 2);

    n.ok("POST", &users, json!({ "name": "report" })).await;
    let b = n.ok("POST", &format!("/v1/mysql/databases/{id}/branches"), json!({})).await;
    // (What the real engine is told: `a_user_made_in_sql_logs_in_until_its_password_changes`.)
    n.mysql.users.inherit(id, b["id"].as_str().unwrap()).unwrap();
    let branch = Logins { users: n.mysql.users.clone(), db: b["id"].as_str().unwrap().into() };
    let mut known: Vec<String> = branch.managed().await.unwrap().into_iter().map(|m| m.name).collect();
    known.sort();
    assert_eq!(known, ["app", "report"], "a view that report made is read as report");
    assert!(n.mysql.users.records(&branch.db, "report").unwrap().unwrap().is_empty());
    assert_eq!(n.ok("GET", &format!("/v1/mysql/databases/{}/users", branch.db), Value::Null).await.as_array().unwrap().len(), 1);
    // The name is free there.
    n.ok("POST", &format!("/v1/mysql/databases/{}/users", branch.db), json!({ "name": "report" })).await;
}

/// A mail service that takes a mail and never answers holds up neither the other accounts nor what else is to be done in that hour.
/// Whose mail wasn't confirmed is told an hour later, and after three tries once a day. (Both products', from what they share.)
#[tokio::test]
async fn a_mail_service_that_never_answers_stops_nothing_else() {
    let n = Node::start(shared(), vec![]).await;
    let c = &n.mysql.control;
    // (Each is past a bound of nothing.)
    c.allowances(Box::new(|of| {
        let tenant_control::For::Account(a) = of else { return Ok(None) };
        Ok(Some(tenant_control::Allowance { account: a.into(), plan: "free".into(), limits: Some(tenant_control::Limits::new(10, 0, 2)), capped: false }))
    }));
    let accounts: Vec<String> = (10..30).map(|i| format!("usr_{i}")).collect();
    for a in &accounts {
        c.catalog.sql().execute("INSERT INTO crowded (account, since_ms) VALUES (?1, 1)", [a.as_str()]).unwrap();
    }
    // Whose names begin so has no answer.
    let (silent, sent, tried) = (Arc::new(Mutex::new("usr_")), Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(0)));
    let (si, se, tr) = (silent.clone(), sent.clone(), tried.clone());
    c.notifies("https://roll.example/dashboard/mysql".into(), Box::new(move |account, _| {
        *tr.lock().unwrap() += 1;
        let (never, sent) = (account.starts_with(*si.lock().unwrap()), se.clone());
        Box::pin(async move {
            if never {
                std::future::pending::<()>().await;
            }
            sent.lock().unwrap().push(account.to_string());
            Ok(())
        })
    }));
    tokio::time::pause();
    // Some hours later: how long housekeeping takes, how many mails it tries, and who has had one then.
    let later = async |hours: i64, never: &'static str| {
        *silent.lock().unwrap() = never;
        *tried.lock().unwrap() = 0;
        c.catalog.sql().execute("UPDATE notices SET sent_ms = sent_ms - ?1", [hours * 3_600_000]).unwrap();
        let began = tokio::time::Instant::now();
        tokio::time::timeout(Duration::from_secs(3600), c.housekeeping()).await.expect("housekeeping waits for a mail").unwrap();
        let mut who = sent.lock().unwrap().clone();
        who.sort();
        (began.elapsed().as_secs(), *tried.lock().unwrap(), who)
    };
    let (took, tried, who) = later(1, "usr_").await;
    assert!((30..600).contains(&took) && tried < 20 && who.is_empty(), "{took} s, {tried} {who:?}");
    let (took, tried, who) = later(1, "usr_10").await;
    assert!(took < 60 && tried == 20 && who[..] == accounts[1..], "{took} s, {tried} {who:?}");
    assert_eq!(later(1, "usr_10").await.1, 1);
    assert_eq!(later(1, "nobody").await.1, 0, "it may have had three already");
    let (_, tried, who) = later(23, "nobody").await;
    assert!(tried == 1 && who == accounts, "{tried} {who:?}");
}
