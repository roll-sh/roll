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
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rolld"));
    cmd.env_clear().env("PATH", home).env("ROLL_HOME", home).env("ROLL_PRODUCTS", "sqlite,mysql").env("ROLL_ADMIN_TOKEN", ADMIN);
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_killed_rolld_has_everything_it_acknowledged() {
    let home = tempfile::tempdir().unwrap();
    let rolld = start(home.path()).await;
    let (status, d) = rolld.api(Method::POST, ADMIN, "/v1/sqlite/databases", json!({ "name": "shop" })).await;
    assert_eq!(status, StatusCode::CREATED, "{d}");
    let (id, token) = (d["id"].as_str().unwrap(), d["auth"]["token"].as_str().unwrap());
    assert!(d["url"].as_str().unwrap().ends_with(rolld.data.rsplit(':').next().unwrap()), "{d}: the address it's at");
    rolld.sql(token, "CREATE TABLE t (a)").await;
    rolld.sql(token, "INSERT INTO t VALUES (1), (2)").await;
    // (All the memory that a worker is promised, in this program: what its allocator reserves counts too, on Linux.)
    let sort = "WITH RECURSIVE s(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM s WHERE i < 60) SELECT sum(length(b)) FROM (SELECT randomblob(1000000) AS b FROM s ORDER BY b)";
    assert_eq!(rolld.sql(token, sort).await, json!([[60_000_000]]));
    let (status, m) = rolld.api(Method::POST, ADMIN, "/v1/mysql/databases", json!({ "name": "shop" })).await;
    assert!(status == StatusCode::CREATED && m["user"]["password"].as_str().unwrap().starts_with("rlmy_"), "{m}");
    let mut client = mysql_async::Conn::from_url(m["user"]["url"].as_str().unwrap()).await.unwrap();
    client.query_drop("CREATE TABLE t (a INT PRIMARY KEY)").await.unwrap();
    client.exec_drop("INSERT INTO t VALUES (?), (?)", (1, 2)).await.unwrap();
    drop(rolld);

    let rolld = start(home.path()).await;
    assert_eq!(rolld.sql(token, "SELECT a FROM t").await, json!([[1], [2]]));
    let mysql = format!("/v1/mysql/databases/{}", m["id"].as_str().unwrap());
    let (_, r) = rolld.api(Method::POST, ADMIN, &format!("{mysql}/query"), json!({ "sql": "SELECT a FROM t ORDER BY a", "read_only": true })).await;
    assert_eq!(r["results"][0]["rows"], json!([[1], [2]]), "{r}");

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
}
