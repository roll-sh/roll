//! A roll Postgres table or query into a cluster's index (`roll_postgres`, docs/search/architecture.md,
//! "roll Postgres"): linked through `/v1/search/clusters/{id}/connectors/roll-postgres`, with roll
//! Postgres faked as rolld wires it (`search_control::roll_postgres::Databases`): a real Postgres
//! (scripts/search-connectors-e2e.sh's, `ROLL_E2E_CONNECTORS_PG`) where the fake makes the
//! connector's reader role, and roll-access's answer on reveal faked per maker.

use super::*;
use search_control::roll_postgres::{Databases, Failure, Login};
use std::collections::HashSet;
use std::sync::Mutex;

const SUPERUSER: (&str, &str, &str) = ("roll", "pg-secret-7731", "shop");

#[derive(Default)]
struct Fake {
    /// The test Postgres (`127.0.0.1:port`); `None`: nothing is made, and logins fail.
    pg: Option<String>,
    /// Who may reveal the project now (the operator always).
    revealers: Mutex<HashSet<String>>,
    issued: Mutex<Vec<String>>,
    /// The last login handed to a sync: (role, password).
    last: Mutex<Option<(String, String)>>,
}

async fn superuser(addr: &str) -> tokio_postgres::Client {
    let (user, password, db) = SUPERUSER;
    let (client, conn) = tokio_postgres::connect(&format!("postgres://{user}:{password}@{addr}/{db}"), tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    client
}

#[async_trait::async_trait]
impl Databases for Fake {
    async fn resolve(&self, project: &str, branch: &str) -> Result<(String, String), Failure> {
        match (project, branch) {
            ("shop" | "prj_shop", "main") => Ok(("prj_shop".into(), "main".into())),
            _ => Err(Failure::Refused("no such project".into())),
        }
    }
    async fn reaches(&self, maker: &str, _project: &str) -> bool {
        maker == "operator" || self.revealers.lock().unwrap().contains(maker)
    }
    async fn issue(&self, _project: &str, _branch: &str, role: &str) -> Result<(), String> {
        self.issued.lock().unwrap().push(role.to_string());
        if let Some(addr) = &self.pg {
            // rolld's own SQL for it, as the superuser.
            superuser(addr).await.batch_execute(&search_control::roll_postgres::reader_sql(role, None)).await.map_err(|e| e.to_string())?;
        }
        Ok(())
    }
    async fn login(&self, _project: &str, _branch: &str, role: &str) -> Result<Login, String> {
        let addr = self.pg.clone().ok_or("no Postgres here")?;
        let password = format!("pw{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
        let until = "2999-01-01 00:00:00+00";
        superuser(&addr).await.batch_execute(&search_control::roll_postgres::reader_sql(role, Some((&password, until)))).await.map_err(|e| e.to_string())?;
        *self.last.lock().unwrap() = Some((role.to_string(), password.clone()));
        Ok(Login { host: "127.0.0.1".into(), addr: addr.parse().unwrap(), user: role.into(), password, database: SUPERUSER.2.into(), options: String::new(), tls: false })
    }
    async fn revoke(&self, _project: &str, _branch: &str, role: &str) -> Result<(), String> {
        if let Some(addr) = &self.pg {
            superuser(addr).await.batch_execute(&search_control::roll_postgres::drop_reader_sql(role)).await.map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

fn fake(e: &Env, pg: Option<String>) -> Arc<Fake> {
    let f = Arc::new(Fake { pg, ..Fake::default() });
    e.control.set_postgres(f.clone());
    f
}

impl Env {
    async fn pg_console(&self, cluster: &str, method: &str, path: &str, body: Option<Value>) -> Value {
        let mut b = json!({ "method": method, "path": path });
        if let Some(x) = body {
            b["body"] = x;
        }
        let r = self.post(&format!("/v1/search/clusters/{cluster}/request"), b).await;
        serde_json::from_str(r["body"].as_str().unwrap_or("null")).unwrap_or(Value::Null)
    }

    /// Waits for connector `cid`'s newest job to end; the job.
    async fn pg_job_done(&self, cluster: &str, cid: &str) -> Value {
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            let jobs = self.pg_console(cluster, "GET", &format!("/_connector/_sync_job?connector_id={cid}"), None).await;
            let busy = jobs["results"].as_array().into_iter().flatten().any(|j| matches!(j["status"].as_str(), Some("pending" | "in_progress" | "suspended")));
            if !busy && jobs["count"].as_i64().unwrap_or(0) > 0 {
                return jobs["results"][0].clone();
            }
            assert!(std::time::Instant::now() < deadline, "{jobs}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn pg_count(&self, cluster: &str, index: &str) -> i64 {
        self.pg_console(cluster, "POST", &format!("/{index}/_refresh"), None).await;
        self.pg_console(cluster, "GET", &format!("/{index}/_count"), None).await["count"].as_i64().unwrap_or(-1)
    }
}

/// Linking needs reveal on the database, for whoever links it: a token that may write the cluster
/// but not reveal the database is refused, and so is a project that doesn't exist, the same way;
/// nothing is made, no role either. A request roll can't read (both a table and a query, a query
/// without a key) is refused before anything is asked.
#[tokio::test(flavor = "multi_thread")]
async fn linking_needs_reveal_on_the_database() {
    let e = env().await;
    let f = fake(&e, None);
    let c = e.post("/v1/search/clusters", json!({ "name": "shopsearch" })).await;
    let id = c["id"].as_str().unwrap().to_string();
    let path = format!("/v1/search/clusters/{id}/connectors/roll-postgres");
    let token = json!([{ "product": "search", "resources": [{ "id": id }], "actions": { "write": "allow", "read": "allow" } }]).to_string();
    for body in [json!({ "project": "shop", "table": "products", "id": "products" }), json!({ "project": "nope", "table": "products", "id": "products" })] {
        let r = e.http.post(format!("{}{path}", e.api)).header("x-test-grant", token.as_str()).json(&body).send().await.unwrap();
        let (code, text) = (r.status().as_u16(), r.text().await.unwrap());
        assert_eq!(code, 403, "{text}");
        assert!(text.contains("you may reveal"), "{text}");
    }
    assert!(f.issued.lock().unwrap().is_empty(), "a role was made for a refused link");
    let none = e.pg_console(&id, "GET", "/_connector/products", None).await;
    assert_eq!(none["error"]["type"], "resource_not_found_exception", "{none}");
    for (body, why) in [
        (json!({ "project": "shop", "table": "products", "query": "SELECT 1" }), "not both"),
        (json!({ "project": "shop", "query": "SELECT id FROM products" }), "key_column"),
        (json!({ "project": "shop", "query": "DELETE FROM products", "key_column": "id" }), "SELECT"),
        (json!({ "project": "shop", "query": "SELECT 1; DROP TABLE products", "key_column": "id" }), "one statement"),
    ] {
        let (code, v) = e.call(reqwest::Method::POST, &path, Some(body)).await;
        assert!(code == 400 && v.to_string().contains(why), "{code} {v}");
    }
    assert!(f.issued.lock().unwrap().is_empty());
}

/// A client's console request carrying the link header makes a connector that never reads: the
/// control plane drops the header, so only roll's API links a database.
#[tokio::test(flavor = "multi_thread")]
async fn a_console_request_cannot_forge_the_postgres_link() {
    let e = env().await;
    let _f = fake(&e, None);
    let c = e.post("/v1/search/clusters", json!({ "name": "forgepg" })).await;
    let id = c["id"].as_str().unwrap().to_string();
    let link = json!({ "maker": "operator", "project": "prj_shop", "branch": "main", "role": "roll_srch_0123456789abcdef", "schema": "public", "table": "users", "key": [] }).to_string();
    let put = json!({
        "method": "PUT", "path": "/_connector/forged",
        "body": { "index_name": "content-forged", "service_type": "roll_postgres", "is_native": true },
        "headers": [["X-Roll-Postgres-Link", link]],
    });
    e.post(&format!("/v1/search/clusters/{id}/request"), put).await;
    e.pg_console(&id, "PUT", "/_connector/forged/_configuration", Some(json!({ "values": { "project": "prj_shop", "branch": "main", "table": "users" } }))).await;
    e.pg_console(&id, "POST", "/_connector/_sync_job", Some(json!({ "id": "forged" }))).await;
    let j = e.pg_job_done(&id, "forged").await;
    assert_eq!(j["status"], "error", "{j}");
    assert!(j["error"].as_str().unwrap().contains("linked through roll's API"), "{j}");
}

/// A table is copied whole by the first sync; an incremental sync picks up a changed row and a new
/// one by `updated_at`; the connector's role reads but can't write; a query with its key links
/// too; pausing, resuming and deleting work, and deleting drops the role; and a maker who loses
/// reveal on the database stops the next sync.
#[tokio::test(flavor = "multi_thread")]
async fn a_roll_postgres_table_lands_and_follows_updates() {
    let Ok(addr) = std::env::var("ROLL_E2E_CONNECTORS_PG") else {
        eprintln!("skipped: ROLL_E2E_CONNECTORS_PG isn't set (scripts/search-connectors-e2e.sh)");
        return;
    };
    let e = env().await;
    let f = fake(&e, Some(addr.clone()));
    let su = superuser(&addr).await;
    let schema = format!("rp{}", std::process::id());
    su.batch_execute(&format!(
        "DROP SCHEMA IF EXISTS {schema} CASCADE; CREATE SCHEMA {schema}; \
         CREATE TABLE {schema}.products (id int PRIMARY KEY, name text NOT NULL, price numeric NOT NULL, updated_at timestamptz NOT NULL DEFAULT now()); \
         INSERT INTO {schema}.products (id, name, price, updated_at) VALUES (1, 'tea', 4.5, now() - interval '2 hours'), (2, 'cake', 7, now() - interval '30 minutes'), (3, 'jam', 3.25, now() - interval '1 hour');"
    ))
    .await
    .unwrap();
    let c = e.post("/v1/search/clusters", json!({ "name": "catalog" })).await;
    let id = c["id"].as_str().unwrap().to_string();
    let path = format!("/v1/search/clusters/{id}/connectors/roll-postgres");
    let mut events = e.control.connector_events();
    let (code, v) = e.call(reqwest::Method::POST, &path, Some(json!({ "project": "shop", "schema": schema, "table": "products", "incremental_column": "updated_at", "id": "products" }))).await;
    assert_eq!(code, 201, "{v}");
    assert_eq!((v["index_name"].as_str(), v["paused"].as_bool(), v["table"].as_str()), (Some("content-products"), Some(false), Some("products")), "{v}");
    assert!(!v.to_string().contains("pw"), "a credential in the answer: {v}");
    let j = e.pg_job_done(&id, "products").await;
    assert_eq!((j["status"].as_str(), j["job_type"].as_str(), j["indexed_document_count"].as_i64()), (Some("completed"), Some("full"), Some(3)), "{j}");
    assert_eq!(e.pg_count(&id, "content-products").await, 3);
    let doc = e.pg_console(&id, "GET", "/content-products/_doc/2", None).await;
    assert_eq!((doc["_source"]["name"].as_str(), doc["_source"]["price"].as_f64()), (Some("cake"), Some(7.0)), "{doc}");
    // Live: the first sync was told as copying, then synced; the cluster's status says synced.
    let mut told = Vec::new();
    while let Ok(ev) = events.try_recv() {
        if ev.connector == "products" {
            told.push((ev.state, ev.indexed));
        }
    }
    assert_eq!((told.first().map(|t| t.0), told.last().copied()), (Some("copying"), Some(("synced", Some(3)))), "{told:?}");
    let status = e.get(&format!("/v1/search/clusters/{id}")).await;
    let live = status["status"]["connectors"].as_array().and_then(|a| a.iter().find(|x| x["connector"] == "products").cloned()).unwrap_or_default();
    assert_eq!((live["state"].as_str(), live["indexed"].as_i64()), (Some("synced"), Some(3)), "{status}");

    // The role the sync signed in as reads, and can't write, even outside a read-only transaction.
    let (role, password) = f.last.lock().unwrap().clone().unwrap();
    let (reader, conn) = tokio_postgres::connect(&format!("postgres://{role}:{password}@{addr}/shop"), tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);
    assert_eq!(reader.query_one(&format!("SELECT count(*) FROM {schema}.products"), &[]).await.unwrap().get::<_, i64>(0), 3);
    for write in [format!("INSERT INTO {schema}.products (id, name, price) VALUES (9, 'x', 1)"), format!("UPDATE {schema}.products SET price = 0"), format!("BEGIN READ WRITE; DELETE FROM {schema}.products; COMMIT")] {
        assert!(reader.batch_execute(&write).await.is_err(), "the connector's role wrote: {write}");
    }
    drop(reader);
    assert_eq!(su.query_one(&format!("SELECT count(*) FROM {schema}.products WHERE price > 0"), &[]).await.unwrap().get::<_, i64>(0), 3);
    // A role of a connector's kind of name that isn't a reader roll made: never taken over.
    let other = "roll_srch_ffffffffffffffff";
    su.batch_execute(&format!("DROP ROLE IF EXISTS {other}; CREATE ROLE {other} LOGIN PASSWORD 'mine' CREATEDB")).await.unwrap();
    for sql in [search_control::roll_postgres::reader_sql(other, None), search_control::roll_postgres::drop_reader_sql(other)] {
        let err = su.batch_execute(&sql).await.unwrap_err();
        assert!(format!("{err:?}").contains("not a reader"), "{err:?}");
    }
    su.batch_execute(&format!("DROP ROLE {other}")).await.unwrap();
    // A linked query calling a function that writes (the superuser's, SECURITY DEFINER): the sync's
    // transaction is read-only, so it fails and writes nothing.
    su.batch_execute(&format!("CREATE FUNCTION {schema}.scribble() RETURNS int LANGUAGE sql SECURITY DEFINER AS $$ INSERT INTO {schema}.products (id, name, price) VALUES (77, 'x', 1) RETURNING 1 $$")).await.unwrap();
    let (code, v) = e.call(reqwest::Method::POST, &path, Some(json!({ "project": "shop", "query": format!("SELECT id, {schema}.scribble() AS s FROM {schema}.products"), "key_column": "id", "index_name": "content-scribble", "id": "scribble" }))).await;
    assert_eq!(code, 201, "{v}");
    let j = e.pg_job_done(&id, "scribble").await;
    assert_eq!(j["status"], "error", "{j}");
    assert!(j["error"].as_str().unwrap().contains("read-only"), "{j}");
    assert_eq!(su.query_one(&format!("SELECT count(*) FROM {schema}.products"), &[]).await.unwrap().get::<_, i64>(0), 3, "a linked query wrote");
    let status = e.get(&format!("/v1/search/clusters/{id}")).await;
    let failed = status["status"]["connectors"].as_array().and_then(|a| a.iter().find(|x| x["connector"] == "scribble").cloned()).unwrap_or_default();
    assert!(failed["state"] == "failed" && failed["error"].as_str().is_some_and(|e| e.contains("read-only")), "{status}");
    e.call(reqwest::Method::DELETE, &format!("{path}/scribble"), None).await;

    // A changed row and a new one: the next incremental sync reads them, by updated_at.
    su.batch_execute(&format!("UPDATE {schema}.products SET name = 'carrot cake', updated_at = now() + interval '1 second' WHERE id = 2; INSERT INTO {schema}.products (id, name, price, updated_at) VALUES (4, 'bread', 2, now() + interval '1 second');")).await.unwrap();
    e.pg_console(&id, "POST", "/_connector/_sync_job", Some(json!({ "id": "products", "job_type": "incremental" }))).await;
    let j = e.pg_job_done(&id, "products").await;
    assert_eq!((j["status"].as_str(), j["job_type"].as_str()), (Some("completed"), Some("incremental")), "{j}");
    // Only rows at or after the last sync's newest updated_at: the two changed, never the others.
    assert_eq!(j["indexed_document_count"].as_i64(), Some(2), "{j}");
    assert_eq!(e.pg_count(&id, "content-products").await, 4);
    let doc = e.pg_console(&id, "GET", "/content-products/_doc/2", None).await;
    assert_eq!(doc["_source"]["name"], "carrot cake", "{doc}");

    // A query, keyed by its id column.
    let (code, v) = e.call(reqwest::Method::POST, &path, Some(json!({ "project": "shop", "query": format!("SELECT id, upper(name) AS shout FROM {schema}.products WHERE price > 4"), "key_column": "id", "index_name": "content-dear", "id": "dear" }))).await;
    assert_eq!(code, 201, "{v}");
    let j = e.pg_job_done(&id, "dear").await;
    assert_eq!((j["status"].as_str(), j["indexed_document_count"].as_i64()), (Some("completed"), Some(2)), "{j}");
    let doc = e.pg_console(&id, "GET", "/content-dear/_doc/1", None).await;
    assert_eq!(doc["_source"]["shout"], "TEA", "{doc}");

    // Listed, read with its last job, paused and resumed.
    let list = e.get(&path).await;
    let ids: HashSet<&str> = list["connectors"].as_array().unwrap().iter().filter_map(|c| c["id"].as_str()).collect();
    assert_eq!(ids, HashSet::from(["products", "dear"]), "{list}");
    let one = e.get(&format!("{path}/products")).await;
    assert_eq!((one["last_job"]["status"].as_str(), one["incremental_column"].as_str()), (Some("completed"), Some("updated_at")), "{one}");
    let paused = e.post(&format!("{path}/products/pause"), json!({})).await;
    assert_eq!(paused["paused"], true, "{paused}");
    let resumed = e.post(&format!("{path}/products/resume"), json!({})).await;
    assert_eq!(resumed["paused"], false, "{resumed}");
    e.pg_job_done(&id, "products").await;

    // The maker loses reveal on the database: the next sync is refused, and nothing more lands.
    let token = json!([{ "product": "search", "resources": [{ "id": id }], "actions": { "write": "allow", "read": "allow" } }]).to_string();
    f.revealers.lock().unwrap().insert("operator-token:tok_t".into());
    let r = e.http.post(format!("{}{path}", e.api)).header("x-test-grant", token.as_str()).json(&json!({ "project": "shop", "schema": schema, "table": "products", "id": "by-token", "index_name": "content-by-token" })).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 201, "{}", r.text().await.unwrap());
    assert_eq!(e.pg_job_done(&id, "by-token").await["status"], "completed");
    f.revealers.lock().unwrap().clear();
    e.pg_console(&id, "POST", "/_connector/_sync_job", Some(json!({ "id": "by-token" }))).await;
    let j = e.pg_job_done(&id, "by-token").await;
    assert_eq!(j["status"], "error", "{j}");
    assert!(j["error"].as_str().unwrap().contains("may no longer reveal"), "{j}");

    // Deleting a link drops its role; the index stays.
    let gone = e.call(reqwest::Method::DELETE, &format!("{path}/products"), None).await;
    assert_eq!((gone.0, gone.1["role_dropped"].as_bool()), (200, Some(true)), "{gone:?}");
    let left = su.query_one("SELECT count(*) FROM pg_roles WHERE rolname = $1", &[&role]).await.unwrap().get::<_, i64>(0);
    assert_eq!(left, 0, "the role outlived its link");
    let (code, _) = e.call(reqwest::Method::GET, &format!("{path}/products"), None).await;
    assert_eq!(code, 404);
    assert_eq!(e.pg_count(&id, "content-products").await, 4);
    for cid in ["dear", "by-token"] {
        e.call(reqwest::Method::DELETE, &format!("{path}/{cid}"), None).await;
    }
    su.batch_execute(&format!("DROP SCHEMA {schema} CASCADE")).await.unwrap();
}
