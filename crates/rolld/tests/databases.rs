//! roll sqlite and roll mysql in a rolld of their own: their routes behind the gate, roll sqlite's
//! port with SQLite in rolld's confined workers, roll mysql's with a MySQL client, and what a killed
//! rolld had acknowledged.

mod common;

use mysql_async::prelude::Queryable;
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};
use std::path::Path;
use std::process::{Child, Command};

const ADMIN: &str = "databases-test-operator-token-0123456789";

struct Rolld {
    child: Child,
    started: common::Started,
    api: String,
    data: String,
}

impl Drop for Rolld {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

async fn start(home: &Path) -> Rolld {
    start_with(home, &[]).await
}

async fn start_with(home: &Path, env: &[(&str, &str)]) -> Rolld {
    start_by(Command::new(env!("CARGO_BIN_EXE_rolld")), home, env).await
}

async fn start_by(mut cmd: Command, home: &Path, env: &[(&str, &str)]) -> Rolld {
    cmd.env_clear().env("PATH", home).env("ROLL_HOME", home).env("ROLL_PRODUCTS", "sqlite,mysql").env("ROLL_ADMIN_TOKEN", ADMIN).envs(env.iter().copied());
    let started = common::on_any_port(&mut cmd, common::LISTENERS, home);
    let mut child = cmd.spawn().expect("rolld starts");
    let addrs = started.addrs(&mut child).await;
    Rolld { child, started, api: addrs.url("api"), data: addrs.url("sqlite") }
}

impl Rolld {
    async fn ask(&self, url: String, method: Method, token: &str, body: Value) -> (StatusCode, Value) {
        let mut req = Client::new().request(method, url).bearer_auth(token);
        if !body.is_null() {
            req = req.json(&body);
        }
        let r = req.send().await.unwrap();
        (r.status(), r.json().await.unwrap_or(Value::Null))
    }

    /// The control API as `token`.
    async fn api(&self, method: Method, token: &str, path: &str, body: Value) -> (StatusCode, Value) {
        self.ask(format!("{}{path}", self.api), method, token, body).await
    }

    async fn sql(&self, token: &str, sql: &str) -> Value {
        let (status, v) = self.ask(format!("{}/query", self.data), Method::POST, token, json!({ "sql": sql })).await;
        assert!(status.is_success(), "{sql}: {status} {v}\n{}", self.started.tail());
        v["results"][0]["rows"].clone()
    }
}

/// The segments of the log that both products write, in a rolld whose object storage is its home.
fn segments(home: &Path) -> usize {
    fn files(dir: &Path) -> Vec<std::path::PathBuf> {
        let entries = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path());
        entries.flat_map(|p| if p.is_dir() { files(&p) } else { vec![p] }).collect()
    }
    files(home).iter().filter(|p| p.to_string_lossy().contains("/dblog/seg/")).count()
}

/// Each database commits more often than a wake's first commits, which go into its manifest: the rest is only in the log.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_killed_rolld_has_everything_it_acknowledged() {
    const COMMITS: i64 = 12;
    let home = tempfile::tempdir().unwrap();
    let rolld = start(home.path()).await;
    let (status, d) = rolld.api(Method::POST, ADMIN, "/v1/sqlite/databases", json!({ "name": "shop" })).await;
    assert_eq!(status, StatusCode::CREATED, "{d}");
    let (id, token) = (d["id"].as_str().unwrap(), d["auth"]["token"].as_str().unwrap());
    assert!(d["url"].as_str().unwrap().ends_with(rolld.data.rsplit(':').next().unwrap()), "{d}: the address it's at");
    rolld.sql(token, "CREATE TABLE t (a)").await;
    // (All the memory that a worker is promised, in this program: what its allocator reserves counts too, on Linux.)
    let sort = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 60) SELECT sum(length(b)) FROM (SELECT randomblob(1000000) AS b FROM s ORDER BY b)";
    assert_eq!(rolld.sql(token, sort).await, json!([[60_000_000]]));
    let (status, m) = rolld.api(Method::POST, ADMIN, "/v1/mysql/databases", json!({ "name": "shop" })).await;
    assert!(status == StatusCode::CREATED && m["user"]["password"].as_str().unwrap().starts_with("rlmy_"), "{m}");
    let mut client = mysql_async::Conn::from_url(m["user"]["url"].as_str().unwrap()).await.unwrap();
    client.query_drop("CREATE TABLE t (a INT PRIMARY KEY)").await.unwrap();
    // (One right after the other, and then it's killed: neither database has closed, which would put its state in order.)
    let before = segments(home.path());
    for n in 1..=COMMITS {
        rolld.sql(token, &format!("INSERT INTO t VALUES ({n})")).await;
    }
    let sqlite = segments(home.path());
    assert!(sqlite > before, "roll sqlite's commits are in no segment: {before} before, {sqlite} after");
    for n in 1..=COMMITS {
        client.exec_drop("INSERT INTO t VALUES (?)", (n,)).await.unwrap();
    }
    let mysql = segments(home.path());
    assert!(mysql > sqlite, "roll mysql's commits are in no segment: {sqlite} before, {mysql} after");
    drop(rolld);

    let rolld = start(home.path()).await;
    let all: Value = (1..=COMMITS).map(|n| json!([n])).collect();
    assert_eq!(rolld.sql(token, "SELECT a FROM t").await, all);
    let mysql = format!("/v1/mysql/databases/{}", m["id"].as_str().unwrap());
    let (_, r) = rolld.api(Method::POST, ADMIN, &format!("{mysql}/query"), json!({ "sql": "SELECT a FROM t ORDER BY a", "read_only": true })).await;
    assert_eq!(r["results"][0]["rows"], all, "{r}");

    // Nobody without a token of roll's reaches the control API, and a database's own token is none.
    for wrong in [token, "nonsense"] {
        assert_eq!(rolld.api(Method::GET, wrong, "/v1/sqlite/databases", Value::Null).await.0, StatusCode::UNAUTHORIZED);
    }
    // A roll token that may only write: its SQL never drops a table, and it's shown no credential.
    let rules = json!({ "name": "agent", "rules": [{ "product": "sqlite", "resources": "*", "actions": { "read": "allow", "write": "allow" } }] });
    let (status, t) = rolld.api(Method::POST, ADMIN, "/v1/access/tokens", rules).await;
    assert!(status.is_success(), "{t}");
    let agent = t["token"].as_str().unwrap_or_else(|| panic!("{t}"));
    let query = format!("/v1/sqlite/databases/{id}/query");
    assert_eq!(rolld.api(Method::POST, agent, &query, json!({ "sql": "INSERT INTO t VALUES (3)" })).await.0, StatusCode::OK);
    assert_eq!(rolld.api(Method::POST, agent, &query, json!({ "sql": "DROP TABLE t" })).await.0, StatusCode::FORBIDDEN);
    let (status, made) = rolld.api(Method::POST, agent, &format!("/v1/sqlite/databases/{id}/branches"), json!({})).await;
    assert_eq!((status, &made["auth"]["token"]), (StatusCode::CREATED, &json!("[redacted]")), "{made}");
    assert_eq!(rolld.api(Method::POST, agent, &format!("/v1/sqlite/databases/{id}/tokens"), json!({})).await.0, StatusCode::FORBIDDEN);
}

/// A worker of SQLite's stands still while it has nothing to do, and while others have their turn. One like that ends with its rolld too,
/// whether that is killed or stops in order (a swap): it's nobody's then.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rolld_that_ends_leaves_no_stopped_worker_behind() {
    let status = |pid: u32, what: &str| std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?.lines().find_map(|l| Some(l.strip_prefix(what)?.trim().to_string()));
    let children = |of: u32| std::fs::read_dir("/proc").unwrap().flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).filter(|p| status(*p, "PPid:") == Some(of.to_string())).collect::<Vec<u32>>();
    let wait = async |what: &str, is: &dyn Fn() -> bool| {
        let began = std::time::Instant::now();
        while !is() {
            assert!(began.elapsed().as_secs() < 30, "not {what} within 30 s");
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        println!("{what} after {:?}", began.elapsed());
    };
    let home = tempfile::tempdir().unwrap();
    for signal in [libc::SIGKILL, libc::SIGTERM] {
        let mut rolld = start(home.path()).await;
        let (_, d) = rolld.api(Method::POST, ADMIN, "/v1/sqlite/databases", json!({ "name": "still" })).await;
        rolld.sql(d["auth"]["token"].as_str().unwrap(), "SELECT 1").await;
        let workers: Vec<u32> = children(rolld.child.id()).into_iter().flat_map(children).collect();
        assert_eq!(workers.len(), 1, "{workers:?}");
        wait("standing still", &|| status(workers[0], "State:").is_some_and(|s| s.starts_with('T'))).await;
        // (This test's own child, which it hasn't reaped.)
        unsafe { libc::kill(rolld.child.id() as libc::pid_t, signal) };
        wait("gone", &|| status(workers[0], "State:").is_none_or(|s| s.starts_with('Z'))).await;
        let _ = rolld.child.wait();
    }
}

/// A database that moves to another project leaves the logins its old one made for it behind
/// (docs/secrets.md, "When a resource moves"): the token and the user roll secrets made there stop,
/// and one made by hand goes on. What forbids something in the new project is about it from then on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_database_that_moves_leaves_its_old_projects_logins_behind() {
    let home = tempfile::tempdir().unwrap();
    let rolld = start(home.path()).await;
    let ask = async |method: Method, path: String, body: Value| {
        let (status, v) = rolld.api(method, ADMIN, &path, body).await;
        assert!(status.is_success(), "{path}: {status} {v}\n{}", rolld.started.tail());
        v
    };
    let mut projects = Vec::new();
    for name in ["shop", "archive"] {
        projects.push(ask(Method::POST, "/v1/workspace/projects".into(), json!({ "name": name })).await["id"].as_str().unwrap().to_string());
    }
    let mut made = Vec::new();
    let mut ops = Vec::new();
    for (kind, key, field) in [("sqlite", "DATABASE_AUTH_TOKEN", "token"), ("mysql", "DATABASE_URL", "url")] {
        let d = ask(Method::POST, format!("/v1/{kind}/databases"), json!({ "name": "shop" })).await;
        let id = d["id"].as_str().unwrap().to_string();
        ask(Method::PUT, format!("/v1/workspace/projects/{}/resources/{kind}/{id}", projects[0]), json!({ "x": 0, "y": 0 })).await;
        ask(Method::PUT, format!("/v1/workspace/projects/{}/homes/{kind}/{id}", projects[0]), Value::Null).await;
        ops.push(json!({ "op": "set", "key": key, "link": { "kind": kind, "ref": id, "field": field, "mode": "managed" } }));
        made.push(d);
    }
    let environment = format!("/v1/secrets/projects/{}/environments/production", projects[0]);
    ask(Method::POST, format!("{environment}/changes"), json!({ "ops": ops })).await;
    let values = ask(Method::GET, format!("{environment}/values?path=/"), Value::Null).await["values"].clone();
    let (token, url) = (values["DATABASE_AUTH_TOKEN"].as_str().unwrap(), values["DATABASE_URL"].as_str().unwrap());
    let opens = async |token: &str| rolld.ask(format!("{}/query", rolld.data), Method::POST, token, json!({ "sql": "SELECT 1" })).await.0;
    assert_eq!(opens(token).await, StatusCode::OK);
    mysql_async::Conn::from_url(url).await.unwrap();

    for (kind, d) in [("sqlite", &made[0]), ("mysql", &made[1])] {
        ask(Method::PUT, format!("/v1/workspace/projects/{}/homes/{kind}/{}", projects[1], d["id"].as_str().unwrap()), Value::Null).await;
    }
    // The move ends them right after its answer.
    let mut ended = (false, false);
    for _ in 0..200 {
        ended = (opens(token).await == StatusCode::UNAUTHORIZED, mysql_async::Conn::from_url(url).await.is_err());
        if ended == (true, true) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(ended, (true, true), "the old project's logins still open them\n{}", rolld.started.tail());
    assert_eq!(opens(made[0]["auth"]["token"].as_str().unwrap()).await, StatusCode::OK, "one made by hand is the database's own");
    mysql_async::Conn::from_url(made[1]["user"]["url"].as_str().unwrap()).await.unwrap();

    // A guardrail on the new project holds both from now on, though no card shows them there.
    let every = |product: &str| json!({ "product": product, "resources": "*", "actions": { "read": "allow", "write": "allow" } });
    let agent = ask(Method::POST, "/v1/access/tokens".into(), json!({ "name": "agent", "rules": [every("sqlite"), every("mysql")] })).await["token"].as_str().unwrap().to_string();
    let never = |product: &str| json!({ "product": product, "resources": [{ "project": projects[1] }], "actions": ["write"] });
    for (kind, d) in [("sqlite", &made[0]), ("mysql", &made[1])] {
        let rename = async || rolld.api(Method::PATCH, &agent, &format!("/v1/{kind}/databases/{}", d["id"].as_str().unwrap()), json!({ "name": "till" })).await;
        assert_eq!(rename().await.0, StatusCode::OK, "{kind}");
        ask(Method::PUT, "/v1/access/policy".into(), json!({ "never": [never(kind)] })).await;
        let (status, v) = rename().await;
        assert_eq!((status, &v["code"]), (StatusCode::FORBIDDEN, &json!("policy_never")), "{kind}: {v}");
    }
}

/// What an account may have is its plan's (docs/databases/README.md): whose project a database is made in decides whose
/// limit it is, each product has its own, and a larger plan holds at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_accounts_plan_says_how_many_databases_it_has() {
    let home = tempfile::tempdir().unwrap();
    // (Orgs are roll code's. Billing is on, and nobody asked: Stripe's address is a port that nobody listens on.)
    let billing = [("ROLL_PRODUCTS", "sqlite,mysql,code"), ("ROLL_STRIPE_SECRET_KEY", "sk_test_databases"), ("ROLL_STRIPE_WEBHOOK_SECRET", "whsec_databases"), ("ROLL_STRIPE_API_URL", "http://127.0.0.1:9")];
    let rolld = start_with(home.path(), &billing).await;
    let ask = async |method: Method, path: &str, body: Value| {
        let (status, v) = rolld.api(method, ADMIN, path, body).await;
        assert!(status.is_success(), "{path}: {status} {v}\n{}", rolld.started.tail());
        v
    };
    let org = ask(Method::POST, "/v1/orgs", json!({ "name": "acme" })).await["id"].as_str().unwrap().to_string();
    let account = format!("/v1/billing/accounts/{org}");
    // (One that the operator makes is roll's own, which has no limit.)
    ask(Method::PATCH, &account, json!({ "internal": false })).await;
    let project = ask(Method::POST, "/v1/workspace/projects", json!({ "name": "shop", "org": "acme" })).await["id"].as_str().unwrap().to_string();
    let make = async |kind: &str| {
        let r = Client::new().post(format!("{}/v1/{kind}/databases", rolld.api)).bearer_auth(ADMIN).header("x-roll-project", &project).json(&json!({ "name": "d" })).send().await.unwrap();
        (r.status(), r.json::<Value>().await.unwrap())
    };
    let mut first = Value::Null;
    for n in 0..10 {
        let (status, d) = make("mysql").await;
        assert_eq!(status, StatusCode::CREATED, "{n}: {d}");
        if n == 0 {
            first = d["id"].clone();
        }
    }
    let (status, no) = make("mysql").await;
    assert!(status == StatusCode::CONFLICT && no["code"] == "limit_reached" && no["error"].as_str().unwrap().contains("the free plan has 10 roll mysql databases"), "{status} {no}");
    let (status, d) = make("sqlite").await;
    assert_eq!(status, StatusCode::CREATED, "{d}");
    let first = first.as_str().unwrap();
    ask(Method::PUT, &format!("/v1/workspace/projects/{project}/homes/mysql/{first}"), Value::Null).await;
    let usage = ask(Method::GET, &format!("/v1/mysql/databases/{first}/usage"), Value::Null).await;
    assert_eq!((&usage["account"]["plan"], &usage["account"]["databases"], &usage["account"]["max_databases"], &usage["cost"]), (&json!("free"), &json!(10), &json!(10), &Value::Null), "{usage}");

    ask(Method::PATCH, &account, json!({ "plan": "pro" })).await;
    let (status, d) = make("mysql").await;
    assert_eq!(status, StatusCode::CREATED, "{d}");
}

/// People who signed in, each with a project of theirs.
struct Person<'a> {
    rolld: &'a Rolld,
    http: Client,
    session: (String, String),
    project: String,
}

impl Person<'_> {
    async fn new<'a>(rolld: &'a Rolld, outbox: &Path, name: &str, admin: bool) -> Person<'a> {
        let http = Client::new();
        let cookie = common::sign_in(&http, &rolld.api, ADMIN, outbox, json!({ "email": format!("{name}@example.com"), "admin": admin })).await;
        let s: Value = http.get(format!("{}/v1/accounts/session", rolld.api)).header("cookie", &cookie).send().await.unwrap().json().await.unwrap();
        let mut p = Person { rolld, http, session: (cookie, s["csrf"].as_str().unwrap().to_string()), project: String::new() };
        let (status, v) = p.ask(Method::POST, "/v1/workspace/projects", json!({ "name": name })).await;
        assert!(status.is_success(), "{status} {v}");
        p.project = v["id"].as_str().unwrap().into();
        p
    }

    async fn ask(&self, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        let mut req = self.http.request(method, format!("{}{path}", self.rolld.api)).header("cookie", &self.session.0).header("x-roll-csrf", &self.session.1);
        if !self.project.is_empty() {
            req = req.header("x-roll-project", &self.project);
        }
        if !body.is_null() {
            req = req.json(&body);
        }
        let r = req.send().await.unwrap();
        (r.status(), r.json().await.unwrap_or_default())
    }

    /// A new database of theirs: its id.
    async fn makes(&self, kind: &str) -> String {
        let (status, d) = self.ask(Method::POST, &format!("/v1/{kind}/databases"), json!({ "name": "d" })).await;
        assert_eq!(status, StatusCode::CREATED, "{kind}: {d}\n{}", self.rolld.started.tail());
        d["id"].as_str().unwrap().into()
    }

    /// What the refusal of another one says.
    async fn makes_no_more(&self, kind: &str) -> String {
        let (status, no) = self.ask(Method::POST, &format!("/v1/{kind}/databases"), json!({ "name": "d" })).await;
        assert!(status == StatusCode::CONFLICT && no["code"] == "limit_reached", "{kind}: {status} {no}");
        no["error"].as_str().unwrap().into()
    }

    /// Whether 2 MB more fit in one of theirs; else what is said.
    async fn grows(&self, kind: &str, id: &str) -> Result<(), String> {
        let sql = match kind {
            "sqlite" => "CREATE TABLE large AS SELECT randomblob(2000000) AS a",
            _ => "CREATE TABLE large AS WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1000) SELECT RANDOM_BYTES(1000) AS a, RANDOM_BYTES(1000) AS b FROM n",
        };
        let (status, v) = self.ask(Method::POST, &format!("/v1/{kind}/databases/{id}/query"), json!({ "sql": sql })).await;
        if status.is_success() { Ok(()) } else { Err(v.to_string()) }
    }

    async fn may_have(&self, kind: &str, id: &str) -> Value {
        let (status, v) = self.ask(Method::GET, &format!("/v1/{kind}/databases/{id}/usage"), Value::Null).await;
        assert!(status.is_success(), "{status} {v}");
        v["account"].clone()
    }
}

/// Without billing a setting says which plan's limits every account has, in each product by itself: how many databases, and how much they
/// store. Nobody is told of a plan to change to. roll's own accounts have no limit, and without the setting nobody has one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_billing_every_account_has_one_plans_limits() {
    let home = tempfile::tempdir().unwrap();
    let outbox = home.path().join("outbox");
    // (Orgs are roll code's.)
    let rolld = start_with(home.path(), &[("ROLL_PRODUCTS", "sqlite,mysql,code"), ("ROLL_DATABASES_PLAN", "free"), ("ROLL_ACCOUNTS_OUTBOX", outbox.to_str().unwrap())]).await;
    let (ada, bob, root) = (Person::new(&rolld, &outbox, "ada", false).await, Person::new(&rolld, &outbox, "bob", false).await, Person::new(&rolld, &outbox, "root", true).await);
    for (kind, most) in [("mysql", 10i64), ("sqlite", 100)] {
        let catalog = code_sql::Db::open_sqlite(&home.path().join(format!("databases/{kind}.db")), code_sql::SqliteOptions::default()).unwrap();
        // Ada has as many as she may. (All but two of them are only in the catalog.)
        let first = ada.makes(kind).await;
        let more = "INSERT INTO databases (id, name, region, tenant, history_days, protected, size_bytes, created_ms, account) SELECT ?1, ?1, region, ?1, 0, 0, 0, created_ms, account FROM databases WHERE id = ?2";
        for i in 0..most - 2 {
            catalog.execute(more, code_sql::params![format!("x-{i}"), &first]).unwrap();
        }
        ada.makes(kind).await;
        let no = ada.makes_no_more(kind).await;
        assert_eq!(no, format!("an account may have {most} roll {kind} databases, and this account has {most}: delete one"));
        let has = ada.may_have(kind, &first).await;
        assert_eq!((&has["plan"], &has["databases"], &has["max_databases"]), (&Value::Null, &json!(most), &json!(most)), "{has}");
        ada.grows(kind, &first).await.unwrap();

        // Bob stores as much as he may, and so does an admin, whose account is roll's own.
        for (who, is_limited) in [(&bob, true), (&root, false)] {
            let id = who.makes(kind).await;
            catalog.execute("UPDATE databases SET size_bytes = 500 * 1048576 WHERE id = ?1", [&id]).unwrap();
            let stored = "INSERT INTO usage_days (id, day, queries, rows_read, rows_written, commits, wakes, stored_bytes) VALUES (?1, ?2, 0, 0, 0, 0, 0, 500 * 1048576) ON CONFLICT (id, day) DO UPDATE SET stored_bytes = excluded.stored_bytes";
            catalog.execute(stored, code_sql::params![&id, code_sql::now_ms() / 86_400_000]).unwrap();
            if is_limited {
                let no = who.makes_no_more(kind).await;
                assert_eq!(no, format!("an account may store 500 MB in roll {kind}, and this account's databases there store 500 MB: delete what isn't needed"));
                let no = who.grows(kind, &id).await.unwrap_err();
                assert!(no.contains(if kind == "sqlite" { "the database may not grow any further" } else { "1114" }) && !no.contains("plan"), "{no}");
            } else {
                assert_eq!(who.may_have(kind, &id).await, Value::Null);
                who.grows(kind, &id).await.unwrap();
                who.makes(kind).await;
            }
        }
    }

    // What she makes with a token of hers is hers, and not the operator's: a project, and an org with one.
    let rules = json!([{ "product": "*", "resources": "*", "actions": { "read": "allow", "write": "allow", "delete": "allow", "reveal": "allow", "admin": "allow" } }]);
    let (status, t) = ada.ask(Method::POST, "/v1/access/tokens", json!({ "name": "hers", "rules": rules })).await;
    assert!(status.is_success(), "{status} {t}");
    let token = t["token"].as_str().or(t["secret"].as_str()).unwrap_or_else(|| panic!("{t}")).to_string();
    let with_token = async |method: Method, path: &str, project: Option<&str>, body: Value| {
        let mut req = Client::new().request(method, format!("{}{path}", rolld.api)).bearer_auth(&token);
        if let Some(p) = project {
            req = req.header("x-roll-project", p);
        }
        if !body.is_null() {
            req = req.json(&body);
        }
        let r = req.send().await.unwrap();
        let (status, v) = (r.status(), r.json::<Value>().await.unwrap_or_default());
        assert!(status.is_success(), "{path}: {status} {v}\n{}", rolld.started.tail());
        v
    };
    with_token(Method::POST, "/v1/orgs", None, json!({ "name": "adas" })).await;
    for at in [json!({ "name": "by-token" }), json!({ "name": "in-her-org", "org": "adas" })] {
        let project = with_token(Method::POST, "/v1/workspace/projects", None, at.clone()).await["id"].as_str().unwrap().to_string();
        // (She has as many as she may already. The org has none yet.)
        let free = at["org"].is_string();
        let made = Client::new().post(format!("{}/v1/mysql/databases", rolld.api)).bearer_auth(&token).header("x-roll-project", &project).json(&json!({ "name": "d" })).send().await.unwrap();
        let (status, v) = (made.status(), made.json::<Value>().await.unwrap());
        if !free {
            assert!(status == StatusCode::CONFLICT && v["code"] == "limit_reached", "{at}: {status} {v}");
            continue;
        }
        assert_eq!(status, StatusCode::CREATED, "{at}: {v}");
        let usage = with_token(Method::GET, &format!("/v1/mysql/databases/{}/usage", v["id"].as_str().unwrap()), None, Value::Null).await;
        assert_eq!((&usage["account"]["databases"], &usage["account"]["max_databases"]), (&json!(1), &json!(10)), "{at}: {usage}");
    }

    // (Set to nothing it's as if it weren't set.)
    let home = tempfile::tempdir().unwrap();
    let outbox = home.path().join("outbox");
    let rolld = start_with(home.path(), &[("ROLL_DATABASES_PLAN", ""), ("ROLL_ACCOUNTS_OUTBOX", outbox.to_str().unwrap())]).await;
    let ada = Person::new(&rolld, &outbox, "ada", false).await;
    let mut id = String::new();
    for _ in 0..11 {
        id = ada.makes("mysql").await;
    }
    assert_eq!(ada.may_have("mysql", &id).await, Value::Null);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_is_tried_out_is_there_for_admins_alone() {
    is_there_for_admins_alone("sqlite", "mysql").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn so_it_is_with_roll_mysql() {
    is_there_for_admins_alone("mysql", "sqlite").await;
}

/// `tried` is there for roll's admins. A person finds nothing of it, whatever they ask with, and `open` beside it is there for both.
async fn is_there_for_admins_alone(tried: &str, open: &str) {
    let home = tempfile::tempdir().unwrap();
    let outbox = home.path().join("outbox");
    let rolld = start_with(home.path(), &[(format!("ROLL_{}_TRIAL", tried.to_uppercase()).as_str(), "1"), ("ROLL_ACCOUNTS_OUTBOX", outbox.to_str().unwrap())]).await;
    let (_, info) = rolld.api(Method::GET, "", "/v1/info", Value::Null).await;
    assert_eq!((&info["products"], &info["trial"]), (&json!([open]), &json!([tried])));

    let http = Client::new();
    let session = async |email: &str, admin: bool| {
        let cookie = common::sign_in(&http, &rolld.api, ADMIN, &outbox, json!({ "email": email, "admin": admin })).await;
        let s: Value = http.get(format!("{}/v1/accounts/session", rolld.api)).header("cookie", &cookie).send().await.unwrap().json().await.unwrap();
        (cookie, s["csrf"].as_str().unwrap().to_string())
    };
    let (root, ada) = (session("root@example.com", true).await, session("ada@example.com", false).await);
    let ask = async |who: &(String, String), method: Method, path: &str, project: Option<&str>, body: Value| {
        let mut req = http.request(method, format!("{}{path}", rolld.api)).header("cookie", &who.0).header("x-roll-csrf", &who.1);
        if let Some(p) = project {
            req = req.header("x-roll-project", p);
        }
        if !body.is_null() {
            req = req.json(&body);
        }
        let r = req.send().await.unwrap();
        (r.status(), r.json::<Value>().await.unwrap_or_default())
    };
    let ok = |(status, v): (StatusCode, Value)| {
        assert!(status.is_success(), "{status} {v}\n{}", rolld.started.tail());
        v
    };
    let hers = ok(ask(&ada, Method::POST, "/v1/workspace/projects", None, json!({ "name": "shop" })).await)["id"].as_str().unwrap().to_string();
    let (api, databases) = (format!("/v1/{tried}"), format!("/v1/{tried}/databases"));
    // The admin's: it's made, used, and even on the person's canvas.
    let d = ok(ask(&root, Method::POST, &databases, None, json!({ "name": "ours" })).await);
    let id = d["id"].as_str().unwrap();
    let said = ok(ask(&root, Method::POST, &format!("{databases}/{id}/query"), None, json!({ "sql": "SELECT 42" })).await).to_string();
    assert!(said.contains("42"), "{said}");
    let card = format!("/v1/workspace/projects/{hers}/resources/{tried}/{id}");
    ok(ask(&root, Method::PUT, &card, None, json!({ "x": 0, "y": 0 })).await);

    let rules = json!([{ "product": "*", "resources": "*", "actions": { "read": "allow", "write": "allow", "delete": "allow", "reveal": "allow" } }]);
    let wide = ok(ask(&ada, Method::POST, "/v1/access/tokens", None, json!({ "name": "wide", "rules": rules })).await);
    let wide = wide["token"].as_str().or(wide["secret"].as_str()).unwrap_or_else(|| panic!("{wide}")).to_string();
    let one = format!("{databases}/{id}");
    for (method, path, project, body) in [
        (Method::GET, api.as_str(), None, Value::Null),
        (Method::GET, databases.as_str(), None, Value::Null),
        (Method::GET, one.as_str(), None, Value::Null),
        (Method::DELETE, one.as_str(), None, Value::Null),
        (Method::POST, databases.as_str(), Some(hers.as_str()), json!({ "name": "d" })),
        (Method::POST, databases.as_str(), None, json!({ "name": "d" })),
    ] {
        let mut req = http.request(method.clone(), format!("{}{path}", rolld.api)).bearer_auth(&wide);
        if let Some(p) = project {
            req = req.header("x-roll-project", p);
        }
        if !body.is_null() {
            req = req.json(&body);
        }
        let r = req.send().await.unwrap();
        let by_token = (r.status(), r.json::<Value>().await.unwrap_or_default());
        let by_session = ask(&ada, method.clone(), path, project, body.clone()).await;
        for (with, (status, v)) in [("her token", by_token), ("her session", by_session)] {
            assert!(status == StatusCode::NOT_FOUND && v["error"] == format!("roll {tried} is off on this node (ROLL_PRODUCTS)"), "{method} {path} with {with}: {status} {v}");
        }
    }
    ok(ask(&ada, Method::GET, &format!("/v1/{open}/databases"), None, Value::Null).await);
    // Not even where an admin made her project its home: a link in roll secrets would hand her its credentials. (The other's does.)
    let secret = |product: &str| if product == "sqlite" { "token" } else { "password" };
    let address = if tried == "sqlite" { "url" } else { "host" };
    let m = ok(ask(&root, Method::POST, &format!("/v1/{open}/databases"), None, json!({ "name": "ours" })).await);
    for (kind, r, field, mode, on) in [(tried, id, secret(tried), "managed", false), (tried, id, address, "live", false), (open, m["id"].as_str().unwrap(), secret(open), "managed", true)] {
        ok(ask(&root, Method::PUT, &format!("/v1/workspace/projects/{hers}/homes/{kind}/{r}"), None, Value::Null).await);
        ok(ask(&root, Method::PUT, &format!("/v1/workspace/projects/{hers}/resources/{kind}/{r}"), None, json!({ "x": 0, "y": 0 })).await);
        let link = json!({ "ops": [{ "op": "set", "key": "DB", "link": { "kind": kind, "ref": r, "field": field, "mode": mode } }] });
        let changes = format!("/v1/secrets/projects/{hers}/environments/development/changes");
        let (status, v) = ask(&ada, Method::POST, &changes, None, link).await;
        assert_eq!(status.is_success(), on, "{kind} {field}: {status} {v}");
        assert!(on || status == StatusCode::FORBIDDEN, "{kind} {field}: {status} {v}");
    }
    let (status, no) = ask(&ada, Method::PUT, &format!("/v1/workspace/projects/{hers}/resources/{tried}/{}-1", if tried == "sqlite" { "sq" } else { "my" }), None, json!({ "x": 0, "y": 0 })).await;
    assert!(status.is_client_error(), "{status} {no}");
    let seen = ok(ask(&ada, Method::GET, "/v1/workspace/projects", None, Value::Null).await).to_string();
    assert!(seen.contains(&hers) && !seen.contains(id), "{seen}");
    for (who, token, has) in [("the operator", ADMIN, true), ("her token", wide.as_str(), false)] {
        let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });
        let tools = http.post(format!("{}/v1/mcp", rolld.api)).bearer_auth(token).header("accept", "application/json").json(&list).send().await.unwrap().text().await.unwrap();
        assert!(tools.contains(&format!("\"{open}_create_database\"")) && tools.contains(&format!("\"{tried}_create_database\"")) == has, "{who}: {}", &tools[..tools.len().min(600)]);
    }
    let offered = ok(ask(&ada, Method::GET, "/v1/access/catalog", None, Value::Null).await);
    let offers = |p: &str| offered["products"].as_array().unwrap().iter().any(|o| o == p);
    assert!(offers(open) && !offers(tried), "{}", offered["products"]);
}

/// Whoever measures how much of a core somebody has, and whoever takes all cores for seconds, take turns. (Beside
/// `queries_that_work_hold_what_their_database_may_have` bob had 6 to 13 statements a second alone, and 27 to 33 without it: what he
/// had beside ada said nothing then, and was red now and then.)
#[cfg(target_os = "linux")]
static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The node's cores are shared by owner over both products together: beside one who is busy in both, another's statement in
/// roll sqlite has half of the only core. (With cores of its own for each product it had a quarter of that, or less. gVisor holds
/// no process to a core: there this says little.) And small statements are answered in both.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_owner_busy_in_both_products_has_as_much_as_another() {
    let _turn = TURN.lock().await;
    use std::os::unix::process::CommandExt;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    use std::time::{Duration, Instant};
    const SOME: &str = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 200000) SELECT count(*) FROM s";
    const JOIN: &str = "WITH RECURSIVE n AS (SELECT 1 AS i UNION ALL SELECT i + 1 FROM n WHERE i < 200) SELECT COUNT(*) FROM n a, n b WHERE a.i + b.i = -1";
    let home = tempfile::tempdir().unwrap();
    let outbox = home.path().join("outbox");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rolld"));
    // Safety: it asks the kernel for this process's cores, and leaves it one of them. Nothing is allocated.
    unsafe {
        cmd.pre_exec(|| {
            let (mut set, size) = (std::mem::zeroed::<libc::cpu_set_t>(), size_of::<libc::cpu_set_t>());
            if libc::sched_getaffinity(0, size, &mut set) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            let last = (0..8 * size).rev().find(|c| libc::CPU_ISSET(*c, &set)).unwrap_or(0);
            libc::CPU_ZERO(&mut set);
            libc::CPU_SET(last, &mut set);
            if libc::sched_setaffinity(0, size, &set) == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
        });
    }
    let rolld = Arc::new(start_by(cmd, home.path(), &[("ROLL_ACCOUNTS_OUTBOX", outbox.to_str().unwrap())]).await);
    let http = Client::new();
    let ask = async |who: &(String, String), path: &str, project: &str, body: Value| {
        let mut req = http.post(format!("{}{path}", rolld.api)).header("cookie", &who.0).header("x-roll-csrf", &who.1).json(&body);
        if !project.is_empty() {
            req = req.header("x-roll-project", project);
        }
        let r = req.send().await.unwrap();
        let (status, v) = (r.status(), r.json::<Value>().await.unwrap_or_default());
        assert!(status.is_success(), "{path}: {status} {v}\n{}", rolld.started.tail());
        v
    };
    // Of each: a database of roll sqlite's, by its token, and one of roll mysql's, by its owner's session.
    let mut all = vec![];
    for email in ["ada@example.com", "bob@example.com"] {
        let cookie = common::sign_in(&http, &rolld.api, ADMIN, &outbox, json!({ "email": email })).await;
        let s: Value = http.get(format!("{}/v1/accounts/session", rolld.api)).header("cookie", &cookie).send().await.unwrap().json().await.unwrap();
        let who = (cookie, s["csrf"].as_str().unwrap().to_string());
        let project = ask(&who, "/v1/workspace/projects", "", json!({ "name": "shop" })).await["id"].as_str().unwrap().to_string();
        let sqlite = ask(&who, "/v1/sqlite/databases", &project, json!({ "name": "s" })).await["auth"]["token"].as_str().unwrap().to_string();
        let mysql = ask(&who, "/v1/mysql/databases", &project, json!({ "name": "m" })).await["id"].as_str().unwrap().to_string();
        all.push((who, sqlite, format!("{}/v1/mysql/databases/{mysql}/query", rolld.api)));
    }
    let (bob, ada) = (all.pop().unwrap(), all.pop().unwrap());
    async fn in_mysql(http: &Client, who: &((String, String), String, String), sql: &str) {
        let r = http.post(&who.2).header("cookie", &who.0.0).header("x-roll-csrf", &who.0.1).json(&json!({ "sql": sql })).send().await.unwrap();
        assert!(r.status().is_success(), "{}", r.text().await.unwrap());
    }
    rolld.sql(&bob.1, SOME).await;
    in_mysql(&http, &bob, "SELECT 1").await;
    // How many of his statements end in so long.
    let bobs = async |long: Duration| {
        let (began, mut n) = (Instant::now(), 0.0);
        while began.elapsed() < long {
            rolld.sql(&bob.1, SOME).await;
            n += 1.0;
        }
        n / began.elapsed().as_secs_f64()
    };
    let alone = bobs(Duration::from_secs(2)).await;
    let (ended, mut busy) = (Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]), tokio::task::JoinSet::new());
    for _ in 0..4 {
        let (n, http, hers) = (ended.clone(), http.clone(), ada.clone());
        busy.spawn(async move {
            loop {
                in_mysql(&http, &hers, JOIN).await;
                n[0].fetch_add(1, Relaxed);
            }
        });
        let (n, rolld, token) = (ended.clone(), rolld.clone(), ada.1.clone());
        busy.spawn(async move {
            loop {
                rolld.sql(&token, SOME).await;
                n[1].fetch_add(1, Relaxed);
            }
        });
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    let beside = bobs(Duration::from_secs(4)).await;
    let mut took = [vec![], vec![]];
    for _ in 0..30 {
        for (n, took) in took.iter_mut().enumerate() {
            let began = Instant::now();
            if n == 0 { in_mysql(&http, &bob, "SELECT 1").await } else { drop(rolld.sql(&bob.1, "SELECT 1").await) }
            took.push(began.elapsed());
        }
    }
    took.iter_mut().for_each(|t| t.sort());
    println!("bob has {beside:.1} statements a second beside ada, {alone:.1} alone; SELECT 1 in roll mysql {:.1?} (longest {:.1?}), in roll sqlite {:.1?} ({:.1?}); ada's: {ended:?}", took[0][15], took[0][29], took[1][15], took[1][29]);
    assert!(ended.iter().all(|n| n.load(Relaxed) > 0), "{ended:?}");
    assert!(beside / alone > 0.35, "{beside} beside, {alone} alone");
    // (gVisor stops a worker late, and lets it go on late.)
    if !std::fs::read_to_string("/proc/version").unwrap_or_default().to_lowercase().contains("gvisor") {
        assert!(took.iter().all(|t| t[15] < Duration::from_millis(300)), "{took:?}");
    }
}

/// Neither is released: a node that wasn't told to run them has nothing of them, behind the edge
/// either. No port, no file, no name in a certificate (public logs would show it), and no route.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_node_without_them_has_nothing_of_them() {
    use base64::Engine;
    let home = tempfile::tempdir().unwrap();
    let certs = home.path().join("certs");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rolld"));
    cmd.env_clear().env("PATH", home.path()).env("ROLL_HOME", home.path()).env("ROLL_PRODUCTS", "tasks").env("ROLL_ADMIN_TOKEN", ADMIN);
    cmd.envs([("ROLL_EDGE", "1"), ("ROLL_EDGE_DOMAIN", "roll.test"), ("ROLL_EDGE_SITE_DOMAIN", "rollsite.test"), ("ROLL_EDGE_REGION", "r1")]).env("ROLL_EDGE_CERT_DIR", &certs);
    let listeners: Vec<&str> = common::LISTENERS.iter().chain(common::EDGE).copied().collect();
    let started = common::on_any_port(&mut cmd, &listeners, home.path());
    let mut child = cmd.spawn().expect("rolld starts");
    let addrs = started.addrs(&mut child).await;
    let rolld = Rolld { child, started, api: addrs.url("api"), data: String::new() };
    assert!(addrs.get("edge-https").is_some(), "the edge is on");
    for port in ["sqlite", "mysql", "edge-mysql"] {
        assert_eq!(addrs.get(port), None, "{port}");
    }
    assert!(!home.path().join("databases").exists());
    let pem = std::fs::read_to_string(certs.join("edge.crt")).unwrap();
    let body: String = pem.lines().skip(1).take_while(|l| !l.starts_with("-----")).collect();
    let der = base64::engine::general_purpose::STANDARD.decode(body).unwrap();
    let names = String::from_utf8_lossy(&der);
    assert!(names.contains("*.pg.r1.roll.test") && !names.contains("sqlite") && !names.contains("mysql"));
    for path in ["/v1/sqlite", "/v1/mysql/databases"] {
        let (status, v) = rolld.api(Method::GET, ADMIN, path, Value::Null).await;
        assert!(status == StatusCode::NOT_FOUND && v["error"].as_str().unwrap().contains("is off on this node"), "{path}: {status} {v}");
    }
    // Nor does a project take a card of one: a release from before them would fail on it after a rollback.
    let (_, p) = rolld.api(Method::POST, ADMIN, "/v1/workspace/projects", json!({ "name": "shop" })).await;
    let project = format!("/v1/workspace/projects/{}", p["id"].as_str().unwrap());
    for (what, body) in [("resources/sqlite/sq-1", json!({ "x": 0, "y": 0 })), ("homes/mysql/my-1", Value::Null)] {
        let (status, v) = rolld.api(Method::PUT, ADMIN, &format!("{project}/{what}"), body).await;
        assert!(status == StatusCode::BAD_REQUEST && v["error"].as_str().unwrap().contains("is off here"), "{what}: {status} {v}");
    }
}

/// Through the gate, which reads a body too: while queries work, rolld holds what their database may have, and not many times
/// what they sent.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn queries_that_work_hold_what_their_database_may_have() {
    let _turn = TURN.lock().await;
    let home = tempfile::tempdir().unwrap();
    let rolld = start(home.path()).await;
    let resident = || {
        let of = std::fs::read_to_string(format!("/proc/{}/status", rolld.child.id())).unwrap();
        let kb = of.lines().find_map(|l| l.strip_prefix("VmRSS:")).unwrap().trim().trim_end_matches(" kB").parse::<i64>().unwrap();
        kb >> 10
    };
    let rules = json!([{ "product": "mysql", "resources": "*", "actions": { "read": "allow" } }]);
    let (_, t) = rolld.api(Method::POST, ADMIN, "/v1/access/tokens", json!({ "name": "agent", "rules": rules })).await;
    let token = t["token"].as_str().unwrap_or_else(|| panic!("{t}"));
    let (_, d) = rolld.api(Method::POST, ADMIN, "/v1/mysql/databases", json!({ "name": "shop" })).await;
    let url = format!("{}/v1/mysql/databases/{}/query", rolld.api, d["id"].as_str().unwrap());
    let ask = async |body: String| {
        let r = Client::new().post(&url).bearer_auth(token).header("content-type", "application/json").body(body).send().await.unwrap();
        (r.status(), r.text().await.unwrap())
    };
    let (status, said) = ask(json!({ "sql": "SELECT ?", "params": [1], "read_only": true }).to_string()).await;
    assert_eq!(status, StatusCode::OK, "{said}");

    // Close to the 4 MiB that the gate reads, in values of two bytes each.
    let one = format!(r#"{{"sql":"SELECT 1","params":[{}]}}"#, vec!["1"; 50_000].join(","));
    let body = format!(r#"{{"read_only":true,"statements":[{{"sql":"SELECT SLEEP(8)"}},{}]}}"#, vec![one; 40].join(","));
    let before = resident();
    let all = futures::future::join_all((0..16).map(|_| ask(body.clone())));
    let (all, held) = tokio::join!(all, async {
        tokio::time::sleep(std::time::Duration::from_secs(6)).await;
        resident() - before
    });
    println!("16 of {} kB: {held} MB more while they work", body.len() >> 10);
    // (1210: "SELECT 1" has no place for a value.)
    assert!(all.iter().all(|(s, said)| *s == StatusCode::BAD_REQUEST && said.contains("1210") || *s == StatusCode::SERVICE_UNAVAILABLE && said.contains("busy")), "{:?}", all[0]);
    assert!(all.iter().any(|(s, _)| *s == StatusCode::BAD_REQUEST));
    // (One database may have 192 MB at most.)
    assert!(held < 250, "{held} MB");
}
