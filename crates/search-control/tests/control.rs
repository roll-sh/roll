//! The roll search control plane end to end: `/v1/search` API → node → Elasticsearch clients
//! over HTTP. Object storage is a temp directory, or S3 with `ROLL_E2E_S3_BUCKET`.

use search_control::{Control, SearchConfig};
use serde_json::{Value, json};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::time::Duration;

/// Fails any single allocation over 1 GiB, as Linux does, so a buffer sized from a peer's count
/// aborts the tests on every platform (macOS would hand it out lazily).
struct Capped;

const MAX_ALLOC: usize = 1 << 30;

unsafe impl GlobalAlloc for Capped {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.size() > MAX_ALLOC { std::ptr::null_mut() } else { unsafe { System.alloc(layout) } }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if layout.size() > MAX_ALLOC { std::ptr::null_mut() } else { unsafe { System.alloc_zeroed(layout) } }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size > MAX_ALLOC { std::ptr::null_mut() } else { unsafe { System.realloc(ptr, layout, new_size) } }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOC: Capped = Capped;

struct Env {
    control: Arc<Control>,
    api: String,
    es: String,
    http: reqwest::Client,
    home: std::path::PathBuf,
    objects: search_store::Objects,
    cfg: SearchConfig,
}

impl Drop for Env {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

async fn env_with(f: impl FnOnce(&mut SearchConfig)) -> Env {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let i = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let home = std::env::temp_dir().join(format!("roll-search-control-{}-{n}-{i}", std::process::id()));
    let objects = search_store::test_objects("control");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let es_addr = listener.local_addr().unwrap();
    let mut cfg = SearchConfig::local(home.clone());
    cfg.node_name = format!("test-{i}");
    cfg.http_port = es_addr.port();
    cfg.gc_interval = None;
    // Tests without a sealer keep secrets as given (a test of the refusal turns it off).
    cfg.unsealed_secrets = true;
    f(&mut cfg);
    let control = Control::new(cfg.clone(), objects.clone()).await.unwrap();
    tokio::spawn(search_server::serve(listener, control.node.clone(), search_server::ListenOptions::default()));
    let api_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", api_listener.local_addr().unwrap());
    let router = search_control::api::router(control.clone()).layer(axum::middleware::from_fn(as_person));
    tokio::spawn(async move { axum::serve(api_listener, router).await });
    Env { control, api, es: format!("http://{es_addr}"), http: reqwest::Client::new(), home, objects, cfg }
}

async fn env() -> Env {
    env_with(|_| {}).await
}

/// What rolld's gate puts on a request, from `x-test-as`: `admin` is a signed-in admin (who also
/// carries `Operator`), `usr_…` a signed-in person who isn't one. Without it, an open daemon's
/// request (neither).
async fn as_person(mut req: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    // `x-test-grant`: a scoped token's rules (JSON), as the gate leaves them for the product, with
    // `reveal` capable when the rules allow it (the gate's `roll_auth::Capable`).
    if let Some(rules) = req.headers().get("x-test-grant").and_then(|v| serde_json::from_slice::<roll_auth::scope::Scope>(v.as_bytes()).ok()) {
        if req.headers().get("x-test-capable").is_some_and(|v| v == "reveal") {
            req.extensions_mut().insert(roll_auth::Capable(vec![roll_auth::scope::Action::Reveal]));
        }
        req.extensions_mut().insert(roll_auth::Operator);
        // The gate's decision in another index of the route's cluster.
        let cluster = req.uri().path().strip_prefix("/v1/search/clusters/").and_then(|r| r.split('/').next()).map(str::to_string);
        let r = rules.clone();
        req.extensions_mut().insert(roll_auth::OtherIndex(Arc::new(move |index: &str, act: roll_auth::scope::Action| {
            let res = roll_auth::scope::Resource { product: "search".into(), id: cluster.clone(), index: Some(index.into()), ..Default::default() };
            r.outcome(&roll_auth::scope::Target::One(res), act) == roll_auth::scope::Outcome::Allow
        })));
        req.extensions_mut().insert(roll_auth::Grant { id: "tok_t".into(), name: "t".into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(rules), user: None, ask_otherwise: false, consented: false });
        // `x-test-index-scope`: the indices the gate's decision reaches on a `filters_index` route
        // (comma-separated patterns, `*` for the whole resource).
        if let Some(s) = req.headers().get("x-test-index-scope").and_then(|v| v.to_str().ok()).map(str::to_string) {
            let reach = (s != "*").then(|| s.split(',').map(str::to_string).collect());
            req.extensions_mut().insert(roll_auth::IndexScope(reach));
        }
    }
    // `x-test-operator`: the operator's own token (what rolld's gate marks it with).
    if req.headers().contains_key("x-test-operator") {
        req.extensions_mut().insert(roll_auth::Operator);
    }
    // `x-test-roll`: a call rolld makes in process for roll's own work (`rolld::secrets::Api`).
    if req.headers().contains_key("x-test-roll") {
        req.extensions_mut().insert(roll_auth::Operator);
        req.extensions_mut().insert(search_control::audit::InProcess);
    }
    // `x-test-from`: the client address the gate decided (`roll_auth::ClientIp`). Without it the
    // request is one roll makes in process, which has nobody's address.
    if let Some(ip) = req.headers().get("x-test-from").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok()) {
        req.extensions_mut().insert(roll_auth::ClientIp(ip));
    }
    // `x-test-project`: the project the gate decided a create by (`X-Roll-Project`).
    if let Some(p) = req.headers().get("x-test-project").and_then(|v| v.to_str().ok()).map(str::to_string) {
        req.extensions_mut().insert(roll_auth::InProject(p));
    }
    let who = req.headers().get("x-test-as").and_then(|v| v.to_str().ok()).map(str::to_string);
    if let Some(who) = who {
        let admin = who == "admin";
        if admin {
            req.extensions_mut().insert(roll_auth::Operator);
        }
        req.extensions_mut().insert(roll_auth::SignedIn { user: format!("usr_{who}"), handle: who, admin, code_owner: None, fresh_until: 0, session: "ses_test".into() });
    }
    next.run(req).await
}

impl Env {
    async fn call(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> (u16, Value) {
        let mut req = self.http.request(method, format!("{}{path}", self.api));
        if let Some(b) = body {
            req = req.json(&b);
        }
        let r = req.send().await.unwrap();
        let status = r.status().as_u16();
        let text = r.text().await.unwrap();
        (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }

    async fn get(&self, path: &str) -> Value {
        let (s, v) = self.call(reqwest::Method::GET, path, None).await;
        assert_eq!(s, 200, "{path}: {v}");
        v
    }

    async fn post(&self, path: &str, body: Value) -> Value {
        let (s, v) = self.call(reqwest::Method::POST, path, Some(body)).await;
        assert_eq!(s, 200, "{path}: {v}");
        v
    }

    /// [`Env::call`] as a signed-in person (see [`as_person`]).
    async fn call_as(&self, who: &str, method: reqwest::Method, path: &str, body: Option<Value>) -> (u16, Value) {
        let mut req = self.http.request(method, format!("{}{path}", self.api)).header("x-test-as", who);
        if let Some(b) = body {
            req = req.json(&b);
        }
        let r = req.send().await.unwrap();
        let status = r.status().as_u16();
        let text = r.text().await.unwrap();
        (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }

    /// [`Env::call_as`], from the address `from` (see [`as_person`]).
    async fn call_from(&self, who: &str, from: &str, method: reqwest::Method, path: &str, body: Option<Value>) -> (u16, Value) {
        let mut req = self.http.request(method, format!("{}{path}", self.api)).header("x-test-as", who).header("x-test-from", from);
        if let Some(b) = body {
            req = req.json(&b);
        }
        let r = req.send().await.unwrap();
        let status = r.status().as_u16();
        let text = r.text().await.unwrap();
        (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }

    /// A request to the Elasticsearch port, as a client with Basic auth would send it.
    async fn es(&self, user: &str, password: &str, method: reqwest::Method, path: &str, body: Option<Value>) -> (u16, Value) {
        let mut req = self.http.request(method, format!("{}{path}", self.es)).basic_auth(user, Some(password));
        if let Some(b) = body {
            req = req.json(&b);
        }
        let r = req.send().await.unwrap();
        let status = r.status().as_u16();
        let text = r.text().await.unwrap();
        (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
    }
}

/// A node's catalog and the key that seals its passwords, copied to another home: a node that
/// starts on another machine. On Postgres the catalog is the schema `Db::open_or_test` named
/// next to the SQLite path (`search.db.pg-schema`), so that goes too: without it the new node
/// opens an empty catalog.
fn copy_catalog(from: &std::path::Path, to: &std::path::Path) {
    for f in ["search.db", "search.db-wal", "search.db-shm", "search.db.pg-schema", "key"] {
        let _ = std::fs::copy(from.join(f), to.join(f));
    }
}

fn creds(v: &Value) -> (String, String) {
    (v["username"].as_str().unwrap().to_string(), v["password"].as_str().unwrap().to_string())
}

/// A console response's JSON body.
fn body(r: &Value) -> Value {
    serde_json::from_str(r["body"].as_str().unwrap()).unwrap()
}

fn index_names(v: &Value) -> Vec<String> {
    let mut names: Vec<String> = v.as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
    names.sort();
    names
}

/// A cluster's life through `/v1/search` and an Elasticsearch client, on a node with the
/// deployment's key (passwords sealed in the catalog).
#[tokio::test]
async fn lifecycle() {
    let e = env_with(|c| c.sealer = search_control::Sealer::from_secret("0123456789abcdef0123456789abcdef")).await;

    {
        let c = e.post("/v1/search/clusters", json!({"name": "app"})).await;
        let id = c["id"].as_str().unwrap().to_string();
        assert!(id.starts_with("srch_"));
        assert_eq!(c["name"], "app");
        assert_eq!(c["flavor"], "elasticsearch");
        assert_eq!(c["status"]["state"], "asleep");
        assert_eq!(c["url"], e.es.as_str());
        let (user, pw) = creds(&c);
        assert_eq!(user, "app");
        assert_eq!(pw.len(), 32);

        // The password is shown once.
        let shown = e.get(&format!("/v1/search/clusters/{id}")).await;
        assert!(shown.get("password").is_none(), "{shown}");
        let listed = e.get("/v1/search/clusters").await;
        assert_eq!(listed.as_array().unwrap().len(), 1);
        assert!(listed[0].get("password").is_none());
        // By name too.
        assert_eq!(e.get("/v1/search/clusters/app").await["id"], id.as_str());

        // Validation and conflicts.
        let (s, v) = e.call(reqwest::Method::POST, "/v1/search/clusters", Some(json!({"name": "app"}))).await;
        assert_eq!((s, v["error"].as_str().unwrap()), (409, "That name isn't free"));
        for bad in [json!({"name": "App"}), json!({"name": "my_app"}), json!({"name": "x", "flavor": "solr"}), json!({"name": "x", "max_in_flight": 0}), json!({"name": "x", "at": 5})] {
            let (s, v) = e.call(reqwest::Method::POST, "/v1/search/clusters", Some(bad.clone())).await;
            assert_eq!(s, 400, "{bad}: {v}");
        }
        let (s, _) = e.call(reqwest::Method::GET, "/v1/search/clusters/nope", None).await;
        assert_eq!(s, 404);

        // The dashboard calls the API from another origin.
        let pre = e
            .http
            .request(reqwest::Method::OPTIONS, format!("{}/v1/search/clusters/{id}", e.api))
            .header("origin", "http://localhost:3000")
            .header("access-control-request-method", "PATCH")
            .send()
            .await
            .unwrap();
        assert!(pre.status().is_success());
        assert!(pre.headers().contains_key("access-control-allow-origin"));

        // An Elasticsearch client with Basic auth.
        let r = e.http.get(format!("{}/", e.es)).basic_auth(&user, Some(&pw)).send().await.unwrap();
        assert_eq!(r.status().as_u16(), 200);
        assert_eq!(r.headers().get("x-elastic-product").unwrap(), "Elasticsearch");
        let root: Value = r.json().await.unwrap();
        assert_eq!(root["cluster_name"], "app");
        assert_eq!(root["version"]["number"], "9.5.5");
        let (s, v) = e.es(&user, &pw, reqwest::Method::PUT, "/products", Some(json!({"mappings": {"properties": {"title": {"type": "text"}}}}))).await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(v["acknowledged"], true);
        let (s, v) = e.es(&user, "wrong", reqwest::Method::GET, "/", None).await;
        assert_eq!(s, 401, "{v}");
        assert_eq!(v["error"]["type"], "security_exception");
        // Other ways to present the password: Bearer `<cluster>_<secret>` and ApiKey.
        let r = e.http.get(format!("{}/products", e.es)).bearer_auth(format!("app_{pw}")).send().await.unwrap();
        assert_eq!(r.status().as_u16(), 200);
        use base64::Engine;
        let key = base64::engine::general_purpose::STANDARD.encode(format!("app:{pw}"));
        let r = e.http.get(format!("{}/products", e.es)).header("authorization", format!("ApiKey {key}")).send().await.unwrap();
        assert_eq!(r.status().as_u16(), 200);

        let (s, v) = e.es(&user, &pw, reqwest::Method::PUT, "/products/_doc/1?refresh=true", Some(json!({"title": "shoe"}))).await;
        assert_eq!(s, 201, "{v}");

        let shown = e.get(&format!("/v1/search/clusters/{id}")).await;
        assert_eq!(shown["status"]["state"], "loaded");
        assert_eq!(shown["status"]["indices"], 1);
        // Live, while the metered `docs` waits for the next sample.
        assert_eq!(shown["status"]["docs"], 1, "{shown}");

        // Indices listing.
        let idx = e.get(&format!("/v1/search/clusters/{id}/indices")).await;
        let idx = idx.as_array().unwrap();
        assert_eq!(idx.len(), 1, "{idx:?}");
        assert_eq!(idx[0]["index"], "products");
        assert!(idx[0]["health"].is_string());
        assert_eq!(idx[0]["primaries"], 1);

        // The console.
        let r = e.post(&format!("/v1/search/clusters/{id}/request"), json!({"method": "get", "path": "/products/_mapping"})).await;
        assert_eq!(r["status"], 200, "{r}");
        assert_eq!(r["json"], true);
        assert_eq!(body(&r)["products"]["mappings"]["properties"]["title"]["type"], "text");
        assert!(r["took_ms"].is_u64());
        let r = e.post(&format!("/v1/search/clusters/{id}/request"), json!({"method": "PUT", "path": "/logs", "body": {"settings": {"number_of_shards": 2}}})).await;
        assert_eq!(r["status"], 200, "{r}");
        let r = e.post(&format!("/v1/search/clusters/{id}/request"), json!({"method": "GET", "path": "/missing"})).await;
        assert_eq!(r["status"], 404);
        assert_eq!(body(&r)["error"]["type"], "index_not_found_exception");
        // The body is Elasticsearch's own text: key order is kept (`root_cause` first).
        assert!(r["body"].as_str().unwrap().starts_with(r#"{"error":{"root_cause""#), "{r}");
        let r = e.post(&format!("/v1/search/clusters/{id}/request"), json!({"method": "HEAD", "path": "/logs"})).await;
        assert_eq!((r["status"].as_u64(), r["body"].as_str()), (Some(200), Some("")));
        let r = e.post(&format!("/v1/search/clusters/{id}/request"), json!({"method": "GET", "path": "/_cat/indices?v&s=index"})).await;
        assert_eq!(r["json"], false);
        assert!(r["body"].as_str().unwrap().contains("products"), "{r}");
        let (s, _) = e.call(reqwest::Method::POST, &format!("/v1/search/clusters/{id}/request"), Some(json!({"method": "GET", "path": "no-slash"}))).await;
        assert_eq!(s, 400);
        let (s, _) = e.call(reqwest::Method::POST, &format!("/v1/search/clusters/{id}/request"), Some(json!({"method": "TRACE", "path": "/"}))).await;
        assert_eq!(s, 400);

        // Password rotation: the old one stops working at once, on the loaded cluster.
        let rotated = e.post(&format!("/v1/search/clusters/{id}/password"), json!({})).await;
        let (_, pw2) = creds(&rotated);
        assert_ne!(pw2, pw);
        assert!(rotated["password_rotated_at"].is_i64());
        assert_eq!(e.es(&user, &pw, reqwest::Method::GET, "/", None).await.0, 401);
        assert_eq!(e.es(&user, &pw2, reqwest::Method::GET, "/", None).await.0, 200);

        // Unload, and wake on the next request with the metadata intact.
        let r = e.post(&format!("/v1/search/clusters/{id}/unload"), json!({})).await;
        assert_eq!(r["unloaded"], true);
        assert_eq!(e.get(&format!("/v1/search/clusters/{id}")).await["status"]["state"], "asleep");
        assert!(e.control.node.loaded().is_empty());
        let (s, v) = e.es(&user, &pw2, reqwest::Method::GET, "/_mapping", None).await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(index_names(&v), ["logs", "products"]);
        assert_eq!(e.get(&format!("/v1/search/clusters/{id}")).await["status"]["state"], "loaded");

        // Settings.
        let (s, v) = e.call(reqwest::Method::PATCH, &format!("/v1/search/clusters/{id}"), Some(json!({"idle_timeout_s": 0, "max_in_flight": 8, "max_body_mb": 1}))).await;
        assert_eq!(s, 200, "{v}");
        assert_eq!((v["idle_timeout_s"].as_i64(), v["max_in_flight"].as_i64(), v["max_body_mb"].as_i64()), (Some(0), Some(8), Some(1)));
        // The body limit applies live: 413 like Elasticsearch's http.max_content_length.
        let big = "x".repeat(2 << 20);
        let r = e
            .http
            .put(format!("{}/products/_doc/1", e.es))
            .basic_auth(&user, Some(&pw2))
            .header("content-type", "application/json")
            .body(format!("{{\"title\":\"{big}\"}}"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), 413);
        let (s, _) = e.call(reqwest::Method::PATCH, &format!("/v1/search/clusters/{id}"), Some(json!({"max_body_mb": 0}))).await;
        assert_eq!(s, 400);

        // Usage: metered while loaded.
        e.control.sample().await.unwrap();
        let u = e.get(&format!("/v1/search/clusters/{id}/usage?days=1")).await;
        assert_eq!(u["cluster_id"], id.as_str());
        // Every request the node admitted: 7 from clients (also across the unload), the indices
        // listing and 5 console requests. Not counted: wrong passwords, the 413, the console's own
        // 400s.
        assert_eq!(u["requests"], 13, "the node's request counts are metered: {u}");
        assert!(u["loaded_seconds"].as_i64().unwrap() >= 1, "{u}");
        assert!(u["loaded_gib_hours"].as_f64().unwrap() > 0.0);
        let cost = &u["cost"];
        assert!(cost["total_usd"].as_f64().unwrap() > 0.0);
        for other in ["elastic_cloud_usd", "opensearch_service_usd", "opensearch_serverless_usd"] {
            assert!(cost[other].as_f64().unwrap() > cost["total_usd"].as_f64().unwrap(), "{other}: {cost}");
        }
        let info = e.get("/v1/search").await;
        assert_eq!(info["version"], "9.5.5");
        assert_eq!(info["loaded"], 1);
        assert_eq!(info["pricing"]["usd_per_gb_month_s3"], 0.023);

        // Delete: the cluster is gone for clients and the API, and its data from storage.
        let (s, v) = e.call(reqwest::Method::DELETE, &format!("/v1/search/clusters/{id}"), None).await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(v["deleted"], id.as_str());
        assert_eq!(e.es(&user, &pw2, reqwest::Method::GET, "/", None).await.0, 401);
        let (s, _) = e.call(reqwest::Method::GET, &format!("/v1/search/clusters/{id}"), None).await;
        assert_eq!(s, 404);
        assert!(!e.control.data.cluster_exists("app").await.unwrap());
        // The name is free again, and the new cluster starts empty.
        let c = e.post("/v1/search/clusters", json!({"name": "app"})).await;
        let (user, pw) = creds(&c);
        let (s, v) = e.es(&user, &pw, reqwest::Method::GET, "/_mapping", None).await;
        assert_eq!((s, index_names(&v)), (200, Vec::<String>::new()));
    }

    // With the deployment's key, passwords are sealed in the catalog and still authenticate: a
    // cluster's, its branch's (sealed under its own id) and a rotated one.
    {
        let c = e.post("/v1/search/clusters", json!({"name": "sealed"})).await;
        let id = c["id"].as_str().unwrap().to_string();
        let (user, pw) = creds(&c);
        assert_eq!(e.es(&user, &pw, reqwest::Method::GET, "/", None).await.0, 200);
        let (bu, bp) = creds(&e.post(&format!("/v1/search/clusters/{id}/branches"), json!({"name": "sealed-dev"})).await);
        assert_eq!(e.es(&bu, &bp, reqwest::Method::GET, "/", None).await.0, 200);
        let (_, rotated) = creds(&e.post(&format!("/v1/search/clusters/{id}/password"), json!({})).await);
        assert_eq!(e.es(&user, &rotated, reqwest::Method::GET, "/", None).await.0, 200);
        assert_eq!(e.es(&user, &pw, reqwest::Method::GET, "/", None).await.0, 401);
    }
    e.control.shutdown().await.unwrap();
}

/// Signed-in people's own clusters (docs/accounts.md, "Phase 2"), capped per person
/// (`--search-max-*-per-person`), and branches homed with their parent.
#[tokio::test]
async fn people_reach_only_their_own_clusters_within_their_caps() {
    use reqwest::Method;
    let e = env_with(|c| c.person_caps = search_control::store::Caps { clusters: 3, always_on: 1 }).await;

    // Each person lists and reaches only theirs (another's is a 404, as if it didn't exist), what
    // they create and branch is theirs, a branch keeps its parent's owner whoever cuts it, and
    // admins and the operator see everything.
    {
        let names = |v: &Value| v.as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        let (s, a) = e.call_as("alice", Method::POST, "/v1/search/clusters", Some(json!({ "name": "alice-app" }))).await;
        assert_eq!((s, a["owner"].as_str()), (200, Some("usr_alice")), "{a}");
        let (s, b) = e.call_as("bob", Method::POST, "/v1/search/clusters", Some(json!({ "name": "bob-app" }))).await;
        assert_eq!((s, b["owner"].as_str()), (200, Some("usr_bob")), "{b}");
        let ops = e.post("/v1/search/clusters", json!({ "name": "ops" })).await;
        assert!(ops["owner"].is_null(), "the operator's has no owner: {ops}");
        let (_, by_admin) = e.call_as("admin", Method::POST, "/v1/search/clusters", Some(json!({ "name": "admins" }))).await;
        assert!(by_admin["owner"].is_null(), "nor an admin's: {by_admin}");

        assert_eq!(names(&e.call_as("alice", Method::GET, "/v1/search/clusters", None).await.1), ["alice-app"]);
        assert_eq!(names(&e.call_as("bob", Method::GET, "/v1/search/clusters", None).await.1), ["bob-app"]);
        assert_eq!(names(&e.call_as("admin", Method::GET, "/v1/search/clusters", None).await.1), ["alice-app", "bob-app", "ops", "admins"]);

        // Bob's cluster, by name or id, and the operator's: no such cluster for alice, on every route.
        let bob_id = b["id"].as_str().unwrap();
        for path in [
            "/v1/search/clusters/bob-app".to_string(),
            format!("/v1/search/clusters/{bob_id}"),
            "/v1/search/clusters/ops/usage".into(),
            "/v1/search/clusters/bob-app/indices".into(),
            "/v1/search/clusters/bob-app/audit".into(),
        ] {
            let (s, v) = e.call_as("alice", Method::GET, &path, None).await;
            assert_eq!((s, v["error"].as_str()), (404, Some(&*format!("no search cluster {}", path.split('/').nth(4).unwrap()))), "{path}");
        }
        assert_eq!(e.call_as("alice", Method::POST, "/v1/search/clusters/bob-app/password", Some(json!({}))).await.0, 404);
        assert_eq!(e.call_as("alice", Method::POST, "/v1/search/clusters/bob-app/request", Some(json!({ "method": "GET", "path": "/" }))).await.0, 404);
        assert_eq!(e.call_as("alice", Method::DELETE, "/v1/search/clusters/bob-app", None).await.0, 404);
        assert_eq!(e.call_as("alice", Method::POST, "/v1/search/clusters", Some(json!({ "name": "stolen", "parent": "bob-app" }))).await.0, 404, "nor branch it");
        assert_eq!(e.call_as("bob", Method::GET, "/v1/search/clusters/bob-app", None).await.0, 200, "bob's is still there");
        for path in ["/v1/search/clusters/bob-app/metrics", "/v1/search/clusters/bob-app/slowlog"] {
            assert_eq!(e.call_as("alice", Method::GET, path, None).await.0, 404, "{path}");
        }
        // Which node holds a cluster is the operator's to know (`status.node`), not its owner's.
        let (_, shown) = e.call_as("bob", Method::GET, "/v1/search/clusters/bob-app", None).await;
        assert!(shown["status"].is_object() && shown["status"].get("node").is_none(), "{shown}");

        // Her own branch is hers; one an admin cuts from her cluster is hers too.
        let (s, dev) = e.call_as("alice", Method::POST, "/v1/search/clusters/alice-app/branches", Some(json!({ "name": "alice-dev" }))).await;
        assert_eq!((s, dev["owner"].as_str()), (200, Some("usr_alice")), "{dev}");
        let (s, cut) = e.call_as("admin", Method::POST, "/v1/search/clusters", Some(json!({ "name": "alice-fix", "parent": "alice-app" }))).await;
        assert_eq!((s, cut["owner"].as_str()), (200, Some("usr_alice")), "{cut}");
        assert_eq!(names(&e.call_as("alice", Method::GET, "/v1/search/clusters", None).await.1), ["alice-app", "alice-dev", "alice-fix"]);
        assert_eq!(names(&e.call_as("bob", Method::GET, "/v1/search/clusters", None).await.1), ["bob-app"]);

        // The node-wide figures and where the data is are the operator's.
        let (_, mine) = e.call_as("alice", Method::GET, "/v1/search", None).await;
        assert!(mine["storage"].is_null() && mine["cache"].is_null() && mine["loaded"].is_null() && mine["pricing"].is_object(), "{mine}");
        let (_, all) = e.call_as("admin", Method::GET, "/v1/search", None).await;
        assert!(all["storage"].is_string() && all["cache"].is_object(), "{all}");
    }

    // A person's clusters and always-on clusters are capped; branches count toward the parent's
    // owner, and the operator and admins aren't held to it.
    {
        let create = |name: &str, idle: Option<i64>| json!({ "name": name, "idle_timeout_s": idle });
        let (s, a1) = e.call_as("carol", Method::POST, "/v1/search/clusters", Some(create("a1", None))).await;
        assert_eq!(s, 200, "{a1}");
        let (u, p) = creds(&a1);
        assert_eq!(e.es(&u, &p, Method::PUT, "/notes/_doc/1?refresh=true", Some(json!({"t": "x"}))).await.0, 201);
        assert_eq!(e.call_as("carol", Method::POST, "/v1/search/clusters", Some(create("a2", Some(0)))).await.0, 200);
        let (_, info) = e.call_as("carol", Method::GET, "/v1/search", None).await;
        assert_eq!(info["caps"], json!({ "clusters": 3, "always_on": 1 }));

        // A second always-on one, made or switched to: 409, and the cap still lets a2 change.
        let (s, v) = e.call_as("carol", Method::POST, "/v1/search/clusters", Some(create("a3", Some(0)))).await;
        let msg = v["error"].as_str().unwrap_or_default();
        assert!(s == 409 && msg.starts_with("you have 1 always-on") && msg.contains("may have 1") && msg.contains("sleeps when idle") && msg.contains("--search-max-always-on-per-person"), "{s} {v}");
        let (s, v) = e.call_as("carol", Method::PATCH, "/v1/search/clusters/a1", Some(json!({ "idle_timeout_s": 0 }))).await;
        assert_eq!((s, v["error"].as_str()), (409, Some(msg)));
        assert_eq!(e.call_as("carol", Method::PATCH, "/v1/search/clusters/a2", Some(json!({ "max_in_flight": 8 }))).await.0, 200);

        // A branch counts: the third cluster is one, and past the cap neither a create nor a branch passes.
        let branched = e.control.data.stats().branches;
        assert_eq!(e.call_as("carol", Method::POST, "/v1/search/clusters/a1/branches", Some(json!({ "name": "a1-dev" }))).await.0, 200);
        assert_eq!(e.control.data.stats().branches, branched + 1, "a branch of a1 copies its storage");
        let (s, v) = e.call_as("carol", Method::POST, "/v1/search/clusters", Some(create("a4", None))).await;
        let msg = v["error"].as_str().unwrap_or_default();
        assert!(s == 409 && msg.starts_with("you have 3 search clusters") && msg.contains("may have 3") && msg.contains("--search-max-clusters-per-person"), "{s} {v}");
        let before = e.control.data.stats();
        let (s, v) = e.call_as("carol", Method::POST, "/v1/search/clusters", Some(json!({ "name": "a1-x", "parent": "a1" }))).await;
        assert_eq!((s, v["error"].as_str()), (409, Some(msg)));
        assert!(e.control.store.by_name("a1-x").await.unwrap().is_none());
        // Refused before anything was written to storage (or removed again).
        let after = e.control.data.stats();
        assert_eq!((after.branches, after.clusters_deleted), (before.branches, before.clusters_deleted));

        // An admin isn't capped, even cutting a branch that is carol's or switching hers to always-on.
        let (s, cut) = e.call_as("admin", Method::POST, "/v1/search/clusters", Some(json!({ "name": "a1-fix", "parent": "a1" }))).await;
        assert_eq!((s, cut["owner"].as_str()), (200, Some("usr_carol")), "{cut}");
        assert_eq!(e.call_as("admin", Method::PATCH, "/v1/search/clusters/a1", Some(json!({ "idle_timeout_s": 0 }))).await.0, 200);
        assert!(e.call_as("admin", Method::GET, "/v1/search", None).await.1["caps"].is_null());
        // Alice's count toward nobody else: dave still makes his.
        assert_eq!(e.call_as("dave", Method::POST, "/v1/search/clusters", Some(create("b1", None))).await.0, 200);
        // One handed to a workspace project (its home: rolld's `on_homed`) is no one's, and counts
        // toward who made it.
        for name in ["b2", "b3"] {
            let (s, v) = e.call_as("dave", Method::POST, "/v1/search/clusters", Some(create(name, None))).await;
            assert_eq!(s, 200, "{v}");
            assert!(e.control.store.disown(v["id"].as_str().unwrap()).unwrap());
            let (_, v) = e.call_as("admin", Method::GET, &format!("/v1/search/clusters/{name}"), None).await;
            assert!(v["owner"].is_null() && v["made_by"] == "usr_dave", "{v}");
        }
        assert_eq!(e.call_as("dave", Method::POST, "/v1/search/clusters", Some(create("b4", None))).await.0, 409, "what dave made for a project counts toward him");

        // A deleted cluster frees its place (carol: a1, a2, a1-dev and the admin's a1-fix; two go),
        // and restoring one past the cap is the same 409 as a create.
        let fix = cut["id"].as_str().unwrap().to_string();
        let dev = e.control.store.by_name("a1-dev").await.unwrap().unwrap().id;
        for id in [&fix, &dev] {
            assert_eq!(e.call_as("carol", Method::DELETE, &format!("/v1/search/clusters/{id}"), None).await.0, 200);
        }
        assert_eq!(e.call_as("carol", Method::POST, "/v1/search/clusters", Some(create("a5", None))).await.0, 200);
        let (s, v) = e.call_as("carol", Method::POST, &format!("/v1/search/clusters/{fix}/restore"), None).await;
        assert!(s == 409 && v["error"].as_str().unwrap_or_default().starts_with("you have 3 search clusters"), "{s} {v}");
        assert!(e.control.store.by_name("a1-fix").await.unwrap().is_none());
        // An admin restores it whatever her count.
        assert_eq!(e.call_as("admin", Method::POST, &format!("/v1/search/clusters/{fix}/restore"), None).await.0, 200);
    }

    // A person's branch that the workspace can't put in its parent's project isn't made: the create
    // answers 503 and the branch is gone, never left its maker's.
    {
        e.control.on_branch(Box::new(|_, _| Err("the workspace can't be written".into())));
        let (s, v) = e.call_as("erin", Method::POST, "/v1/search/clusters", Some(json!({ "name": "orders" }))).await;
        assert_eq!(s, 200, "{v}");
        for (path, body) in [("/v1/search/clusters/orders/branches", json!({ "name": "copy" })), ("/v1/search/clusters", json!({ "name": "copy", "parent": "orders" }))] {
            let (s, v) = e.call_as("erin", Method::POST, path, Some(body)).await;
            assert_eq!(s, 503, "{path}: {v}");
            assert_eq!(e.call_as("erin", Method::GET, "/v1/search/clusters/copy", None).await.0, 404, "{path}: the branch is gone");
        }
    }
}

/// A cluster's request metrics and slow log, before and after the metering pass, and none of a
/// deleted cluster's for one that takes its name.
#[tokio::test]
async fn metrics_and_slow_logs() {
    use reqwest::Method;
    let e = env().await;

    // Requests show up in a cluster's metrics by kind, before and after the metering pass moves
    // them to the catalog; a search and a write past their index's slow log thresholds show up in
    // its slow log as Elasticsearch formats them, the search's source cut at 1,000 characters and
    // the document's at `index.indexing.slowlog.source`, with the client's `X-Opaque-Id` and never
    // its credentials.
    {
        let c = e.post("/v1/search/clusters", json!({ "name": "perf" })).await;
        let (user, pw) = creds(&c);
        let settings = json!({ "settings": {
            "index.search.slowlog.threshold.query.warn": "0ms",
            "index.indexing.slowlog.threshold.index.info": "0ms",
            "index.indexing.slowlog.source": "5",
        } });
        assert_eq!(e.es(&user, &pw, Method::PUT, "/logs", Some(settings)).await.0, 200);
        assert_eq!(e.es(&user, &pw, Method::PUT, "/logs/_doc/1?refresh=true", Some(json!({ "msg": "hello world" }))).await.0, 201);
        let long = "x".repeat(2000);
        let search = json!({ "query": { "match": { "msg": long } } });
        let r = e.http.post(format!("{}/logs/_search", e.es)).basic_auth(&user, Some(&pw)).header("X-Opaque-Id", "trace-1").json(&search).send().await.unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(e.es(&user, &pw, Method::GET, "/missing/_search", None).await.0, 404);

        let totals = |m: &Value, kind: &str, what: &str| m["totals"][kind][what].as_u64().unwrap_or(0);
        // Before the pass: what the node recorded and hasn't handed on.
        let live = e.get("/v1/search/clusters/perf/metrics?range=1h").await;
        assert_eq!((totals(&live, "search", "requests"), totals(&live, "search", "2xx"), totals(&live, "search", "4xx")), (2, 1, 1), "{live}");
        assert_eq!((totals(&live, "index", "requests"), totals(&live, "other", "requests")), (1, 1), "{live}");
        assert!(live["totals"]["search"]["p50_ms"].as_f64().is_some_and(|ms| ms > 0.0), "{live}");
        assert!(!live["points"].as_array().unwrap().is_empty() && live["step_s"] == 60, "{live}");
        // After it: the same numbers, from the catalog.
        e.control.sample().await.unwrap();
        let kept = e.get("/v1/search/clusters/perf/metrics?range=1h").await;
        assert_eq!(kept["totals"]["all"]["requests"], live["totals"]["all"]["requests"], "{kept}");
        for range in ["24h", "14d"] {
            let m = e.get(&format!("/v1/search/clusters/perf/metrics?range={range}")).await;
            assert_eq!(totals(&m, "all", "requests"), 4, "{range}: {m}");
        }
        assert_eq!(e.call(Method::GET, "/v1/search/clusters/perf/metrics?range=1y", None).await.0, 400);

        let log = e.get("/v1/search/clusters/perf/slowlog").await;
        let entries = log["entries"].as_array().unwrap();
        let query = entries.iter().find(|x| x["log.logger"] == "index.search.slowlog.query").unwrap_or_else(|| panic!("{log}"));
        let source = query["elasticsearch.slowlog.source"].as_str().unwrap();
        assert!(source.chars().count() == 1000 && source.starts_with("{\"query\":{\"match\":{\"msg\":\"xxx"), "{query}");
        assert_eq!((query["log.level"].as_str(), query["elasticsearch.slowlog.id"].as_str()), (Some("WARN"), Some("trace-1")), "{query}");
        assert_eq!((query["elasticsearch.slowlog.message"].as_str(), query["elasticsearch.slowlog.total_hits"].as_str()), (Some("[logs][0]"), Some("0 hits")), "{query}");
        let write = entries.iter().find(|x| x["log.logger"] == "index.indexing.slowlog.index").unwrap_or_else(|| panic!("{log}"));
        assert_eq!((write["log.level"].as_str(), write["elasticsearch.slowlog.id"].as_str(), write["elasticsearch.slowlog.source"].as_str()), (Some("INFO"), Some("1"), Some("{\"msg")), "{write}");
        let text = log.to_string();
        assert!(!text.contains(&pw) && !text.to_ascii_lowercase().contains("authorization"), "no credential in a slow log");
        // Moved to the catalog by the pass above: still there, newest first.
        assert_eq!(entries.first().map(|x| &x["log.logger"]), Some(&json!("index.search.slowlog.query")));
    }

    // What a deleted cluster recorded and nobody had handed on yet (slow log, request metrics,
    // analytics, requests to bill) goes with it: a cluster that takes its name at once starts with
    // none of it, before and after the next metering pass.
    {
        let old = e.post("/v1/search/clusters", json!({ "name": "shop" })).await;
        let (user, pw) = creds(&old);
        let settings = json!({ "settings": { "index.search.slowlog.threshold.query.warn": "0ms", "index.roll.analytics.enabled": true } });
        assert_eq!(e.es(&user, &pw, Method::PUT, "/orders", Some(settings)).await.0, 200);
        for _ in 0..3 {
            assert_eq!(e.es(&user, &pw, Method::POST, "/orders/_search", Some(json!({ "query": { "match": { "card": "4111 1111" } } }))).await.0, 200);
        }
        assert!(!e.get("/v1/search/clusters/shop/slowlog").await["entries"].as_array().unwrap().is_empty());
        assert_eq!(e.call(Method::DELETE, "/v1/search/clusters/shop", None).await.0, 200);
        let new = e.post("/v1/search/clusters", json!({ "name": "shop" })).await;
        assert_ne!(new["id"], old["id"]);
        let id = new["id"].as_str().unwrap().to_string();
        for pass in ["before the pass", "after it"] {
            let log = e.get(&format!("/v1/search/clusters/{id}/slowlog")).await;
            assert_eq!(log["entries"], json!([]), "{pass}: {log}");
            let m = e.get(&format!("/v1/search/clusters/{id}/metrics?range=1h")).await;
            assert_eq!(m["totals"]["all"]["requests"].as_u64().unwrap_or(0), 0, "{pass}: {m}");
            let a = e.get(&format!("/v1/search/clusters/{id}/analytics?range=24h")).await;
            assert_eq!(a["totals"]["searches"].as_u64(), Some(0), "{pass}: {a}");
            let u = e.get(&format!("/v1/search/clusters/{id}/usage?days=1")).await;
            assert_eq!(u["requests"].as_i64().unwrap_or(0), 0, "{pass}: {u}");
            e.control.sample().await.unwrap();
        }
    }
}

/// A cluster's Prometheus scrape (`…/metrics/prometheus`): OpenMetrics 1.0 text a scraper
/// parses, with the Performance tab's numbers once a metering pass has them, only its owner's to
/// read, and never waking a sleeping cluster.
#[tokio::test]
async fn a_prometheus_scrape_shows_the_performance_numbers() {
    use reqwest::Method;
    let e = env().await;
    let c = e.post("/v1/search/clusters", json!({ "name": "scraped" })).await;
    let (user, pw) = creds(&c);
    assert_eq!(e.es(&user, &pw, Method::PUT, "/logs", None).await.0, 200);
    assert_eq!(e.es(&user, &pw, Method::PUT, "/logs/_doc/1?refresh=true", Some(json!({ "msg": "hi" }))).await.0, 201);
    assert_eq!(e.es(&user, &pw, Method::POST, "/logs/_search", Some(json!({ "query": { "match_all": {} } }))).await.0, 200);
    assert_eq!(e.es(&user, &pw, Method::GET, "/missing/_search", None).await.0, 404);

    let scrape = |who: Option<&'static str>| {
        let mut req = e.http.get(format!("{}/v1/search/clusters/scraped/metrics/prometheus", e.api));
        if let Some(w) = who {
            req = req.header("x-test-as", w);
        }
        async move {
            let r = req.send().await.unwrap();
            let (status, ct) = (r.status().as_u16(), r.headers().get("content-type").map(|v| v.to_str().unwrap().to_string()));
            (status, ct, r.text().await.unwrap())
        }
    };
    // Counters are the catalog's: nothing until the metering pass hands the node's minutes on.
    let (s, ct, text) = scrape(None).await;
    assert_eq!((s, ct.as_deref()), (200, Some("application/openmetrics-text; version=1.0.0; charset=utf-8")), "{text}");
    let before = openmetrics_samples(&text);
    assert_eq!(before[r#"roll_search_requests_total{cluster="scraped",kind="search",outcome="ok"}"#], 0.0, "{text}");
    e.control.sample().await.unwrap();
    let (_, _, text) = scrape(None).await;
    let m = openmetrics_samples(&text);
    let id = c["id"].as_str().unwrap();
    let req = |kind: &str, outcome: &str| m[&format!(r#"roll_search_requests_total{{cluster="scraped",kind="{kind}",outcome="{outcome}"}}"#)];
    assert_eq!((req("search", "ok"), req("search", "client_error"), req("index", "ok"), req("other", "ok")), (1.0, 1.0, 1.0, 1.0), "{text}");
    assert!(text.contains(&format!(r#"cluster_id="{id}""#)), "{text}");
    let ran = m[r#"roll_search_request_duration_seconds_bucket{cluster="scraped",kind="search",le="+Inf"}"#];
    assert_eq!(ran, 2.0, "both searches ran: {text}");
    assert!(m[r#"roll_search_request_duration_seconds_bucket{cluster="scraped",kind="search",le="10.0"}"#] == ran, "{text}");
    assert_eq!((m[r#"roll_search_awake{cluster="scraped"}"#], m[r#"roll_search_documents{cluster="scraped"}"#]), (1.0, 1.0), "{text}");
    assert!(m[r#"roll_search_stored_bytes{cluster="scraped"}"#] >= 0.0 && m.contains_key(r#"roll_search_request_cpu_seconds_total{cluster="scraped"}"#), "{text}");
    let midnight = { let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as f64; now - now % 86_400.0 };
    assert_eq!(m[r#"roll_search_requests_created{cluster="scraped",kind="search",outcome="ok"}"#], midnight, "counters start at 00:00 UTC");
    assert!(!text.contains(&pw), "no credential in a scrape");

    // Somebody else's: no such cluster, as on every route of it.
    assert_eq!(scrape(Some("mallory")).await.0, 404);
    // Asleep: a scrape reads the catalog and leaves it asleep.
    assert_eq!(e.call(Method::POST, "/v1/search/clusters/scraped/unload", None).await.0, 200);
    let (_, _, text) = scrape(None).await;
    let asleep = openmetrics_samples(&text);
    assert_eq!(asleep[r#"roll_search_awake{cluster="scraped"}"#], 0.0, "{text}");
    assert_eq!(asleep[r#"roll_search_requests_total{cluster="scraped",kind="search",outcome="ok"}"#], 1.0, "{text}");
    assert_eq!(e.get("/v1/search/clusters/scraped").await["status"]["state"], "asleep");
}

/// A fake OTLP/HTTP collector: what it was sent (path, headers, body), and what it answers
/// (status, `Retry-After`, body), which a test changes as it goes.
type Collected = Arc<std::sync::Mutex<Vec<(String, axum::http::HeaderMap, Value)>>>;
type Answer = Arc<std::sync::Mutex<(u16, Option<&'static str>, String)>>;

async fn collector() -> (String, Collected, Answer) {
    let seen: Collected = Arc::default();
    let answer: Answer = Arc::new(std::sync::Mutex::new((200, None, "{}".to_string())));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/otlp", listener.local_addr().unwrap());
    let (keep, says) = (seen.clone(), answer.clone());
    let router = axum::Router::new().fallback(move |uri: axum::http::Uri, headers: axum::http::HeaderMap, body: String| {
        let (status, retry, text) = says.lock().unwrap().clone();
        if status == 200 {
            keep.lock().unwrap().push((uri.path().to_string(), headers, serde_json::from_str(&body).unwrap_or(Value::Null)));
        }
        async move {
            let mut r = axum::response::Response::new(axum::body::Body::from(text));
            *r.status_mut() = axum::http::StatusCode::from_u16(status).unwrap();
            if let Some(v) = retry {
                r.headers_mut().insert("retry-after", v.parse().unwrap());
            }
            r
        }
    });
    tokio::spawn(async move { axum::serve(listener, router).await });
    (base, seen, answer)
}

/// The log records a collector was sent under `scope`, in order.
fn otlp_logs(seen: &Collected, scope: &str) -> Vec<Value> {
    let seen = seen.lock().unwrap();
    let mut out = Vec::new();
    for (_, _, body) in seen.iter().filter(|(p, _, _)| p == "/otlp/v1/logs") {
        for rl in body["resourceLogs"].as_array().into_iter().flatten() {
            for sl in rl["scopeLogs"].as_array().into_iter().flatten().filter(|sl| sl["scope"]["name"] == scope) {
                out.extend(sl["logRecords"].as_array().cloned().unwrap_or_default());
            }
        }
    }
    out
}

/// The `roll.search.requests` data points a collector was sent.
fn otlp_requests(seen: &Collected) -> Vec<Value> {
    let seen = seen.lock().unwrap();
    let mut out = Vec::new();
    for (_, _, body) in seen.iter().filter(|(p, _, _)| p == "/otlp/v1/metrics") {
        for m in body.pointer("/resourceMetrics/0/scopeMetrics/0/metrics").and_then(Value::as_array).into_iter().flatten() {
            if m["name"] == "roll.search.requests" {
                out.extend(m["sum"]["dataPoints"].as_array().cloned().unwrap_or_default());
            }
        }
    }
    out
}

fn attr<'a>(record: &'a Value, key: &str) -> Option<&'a Value> {
    record["attributes"].as_array()?.iter().find(|a| a["key"] == key).map(|a| &a["value"])
}

/// Push over OTLP (search-control's `exports`): a cluster's finished minutes of request metrics,
/// its slow log and its audit log reach a collector with its own headers, each once; a stranger
/// can't see or set it; a collector's key is never answered, not even when the collector echoes
/// it back in an error; a collector that fails holds its batch and says why, and the next batch
/// after it's fixed goes; a test send is queued and its outcome shown; and each stream's read
/// position survives a restart.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_export_pushes_metrics_slow_logs_and_audit_over_otlp() {
    use reqwest::Method;
    const KEY: &str = "Bearer collector-key-0123456789";
    let (base, seen, answer) = collector().await;
    let e = env_with(|c| {
        c.exports_allow_private = true;
        c.alert_retry = Duration::from_secs(3600);
    })
    .await;
    let c = e.post("/v1/search/clusters", json!({ "name": "pushed" })).await;
    let id = c["id"].as_str().unwrap().to_string();
    let (user, pw) = creds(&c);
    let path = format!("/v1/search/clusters/{id}/export");
    assert_eq!(e.get(&path).await, json!({ "export": null, "other_targets": 0, "targets": [], "max_targets": 4 }));

    // A stranger neither sees nor sets it.
    let set = json!({ "url": format!("{base}?tenant=a-query-secret"), "headers": { "Authorization": KEY, "X-Scope-OrgID": "tenant-1" } });
    for (m, body) in [(Method::GET, None), (Method::PUT, Some(set.clone())), (Method::DELETE, None)] {
        assert_eq!(e.call_as("stranger", m, &path, body).await.0, 404);
    }
    // Bad streams and headers are refused, naming the header but never its value.
    for bad in [json!({ "url": base, "streams": ["traces"] }), json!({ "url": base, "headers": { "Content-Type": "text/plain" } }), json!({ "url": base, "headers": { "x-key": "bad\nvalue-secret" } })] {
        let (s, v) = e.call(Method::PUT, &path, Some(bad)).await;
        assert!(s == 400 && !v.to_string().contains("value-secret"), "{s} {v}");
    }
    let (s, v) = e.call(Method::PUT, &path, Some(set)).await;
    assert_eq!(s, 200, "{v}");
    let shown = v.to_string();
    assert!(!shown.contains("collector-key") && !shown.contains("a-query-secret") && !shown.contains("tenant-1"), "{shown}");
    assert_eq!((&v["export"]["url"], &v["export"]["headers"]), (&json!(base), &json!(["authorization", "x-scope-orgid"])), "{v}");

    // Traffic: requests (a search slow enough for its log), a failed login for the audit log.
    let slow = json!({ "settings": { "index.search.slowlog.threshold.query.warn": "0ms" } });
    assert_eq!(e.es(&user, &pw, Method::PUT, "/logs", Some(slow)).await.0, 200);
    assert_eq!(e.es(&user, &pw, Method::PUT, "/logs/_doc/1?refresh=true", Some(json!({ "msg": "hello" }))).await.0, 201);
    assert_eq!(e.es(&user, &pw, Method::POST, "/logs/_search", Some(json!({ "query": { "match": { "msg": "hello" } } }))).await.0, 200);
    assert_eq!(e.es(&user, "not-the-password", Method::GET, "/logs/_search", None).await.0, 401);
    e.control.sample().await.unwrap();
    e.control.node.audit.flush_all().await;
    // Minutes go once they're finished and settled: as if ten minutes on.
    let later = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64 + 600_000;
    e.control.deliver_exports_at(later()).await;

    let points = otlp_requests(&seen);
    let searched: u64 = points.iter().filter(|p| attr(p, "kind") == Some(&json!({ "stringValue": "search" }))).map(|p| p["asInt"].as_str().unwrap().parse::<u64>().unwrap()).sum();
    assert!(searched >= 1, "{points:?}");
    let slowlog = otlp_logs(&seen, "roll.search.slowlog");
    assert_eq!(slowlog.len(), 1, "{slowlog:?}");
    assert_eq!(attr(&slowlog[0], "log.logger"), Some(&json!({ "stringValue": "index.search.slowlog.query" })), "{}", slowlog[0]);
    assert_eq!(slowlog[0]["severityText"], "WARN");
    let audit = otlp_logs(&seen, "roll.search.audit");
    assert!(audit.iter().any(|r| r["body"]["stringValue"] == "authentication_failed"), "{audit:?}");
    {
        let seen = seen.lock().unwrap();
        for (p, h, body) in seen.iter() {
            assert_eq!((h.get("authorization").and_then(|v| v.to_str().ok()), h.get("x-scope-orgid").and_then(|v| v.to_str().ok())), (Some(KEY), Some("tenant-1")), "{p}");
            assert_eq!(body.pointer("/resourceLogs/0/resource/attributes/1/value/stringValue").or(body.pointer("/resourceMetrics/0/resource/attributes/1/value/stringValue")), Some(&json!("pushed")), "{p}: {body}");
        }
    }
    let state = e.get(&path).await;
    for s in ["metrics", "slowlog", "audit"] {
        assert_eq!(state["export"]["streams"][s]["state"], "ok", "{s}: {state}");
        assert!(state["export"]["streams"][s]["last_success_at"].is_i64(), "{s}: {state}");
    }
    // Again: nothing new, nothing sent twice.
    let sent = seen.lock().unwrap().len();
    e.control.deliver_exports_at(later()).await;
    assert_eq!(seen.lock().unwrap().len(), sent);

    // The collector fails, echoing the key it was sent: the batch is held, the stream says why
    // without the key, and waits as the collector asked.
    *answer.lock().unwrap() = (503, Some("120"), format!("{{\"message\":\"overloaded; key {KEY} throttled\"}}"));
    assert_eq!(e.es(&user, &pw, Method::POST, "/logs/_search", Some(json!({ "query": { "match": { "msg": "again" } } }))).await.0, 200);
    e.control.sample().await.unwrap();
    e.control.deliver_exports_at(later()).await;
    let state = e.get(&path).await;
    let held = &state["export"]["streams"]["slowlog"];
    assert_eq!((&held["state"], &held["failures"]), (&json!("error"), &json!(1)), "{state}");
    let why = held["last_error"].as_str().unwrap();
    assert!(why.contains("503") && why.contains("overloaded") && !state.to_string().contains("collector-key"), "{state}");
    let wait = held["retry_at"].as_i64().unwrap() - held["last_error_at"].as_i64().unwrap();
    assert!((119_000..=121_000).contains(&wait), "Retry-After's two minutes: {wait}");
    // Fixed, and the export set again (its key kept): the held batch goes, once.
    *answer.lock().unwrap() = (200, None, "{}".to_string());
    assert_eq!(e.call(Method::PUT, &path, Some(json!({ "url": base }))).await.0, 200);
    e.control.deliver_exports_at(later()).await;
    assert_eq!(otlp_logs(&seen, "roll.search.slowlog").len(), 2);
    assert_eq!(seen.lock().unwrap().last().unwrap().1.get("authorization").unwrap(), KEY, "the key kept");

    // A test send: queued, sent by the worker, its outcome on the export; a second one at once
    // is refused.
    let (s, v) = e.call(Method::POST, &format!("{path}/test"), None).await;
    assert_eq!(s, 202, "{v}");
    assert_eq!(e.call(Method::POST, &format!("{path}/test"), None).await.0, 409);
    e.control.deliver_exports_at(later()).await;
    assert!(otlp_logs(&seen, "roll.search.export").iter().any(|r| r["body"]["stringValue"] == "roll search export test"));
    assert_eq!(e.get(&path).await["export"]["test"]["ok"], true);
    // What the calls above wrote to the audit log goes too, before the restart below.
    e.control.node.audit.flush_all().await;
    e.control.deliver_exports_at(later()).await;

    // A restart (the catalog copied to a new node) keeps each stream's place: nothing is sent
    // again, and only what's new goes.
    let mut cfg = e.cfg.clone();
    cfg.home = e.home.with_extension("restarted");
    std::fs::create_dir_all(&cfg.home).unwrap();
    copy_catalog(&e.home, &cfg.home);
    let restarted_home = cfg.home.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    cfg.http_port = listener.local_addr().unwrap().port();
    let control = Control::new(cfg, e.objects.clone()).await.unwrap();
    let sent = seen.lock().unwrap().len();
    control.deliver_exports_at(later()).await;
    assert_eq!(seen.lock().unwrap().len(), sent, "nothing sent again after a restart");
    let entry = json!({ "log.level": "WARN", "log.logger": "index.search.slowlog.query", "elasticsearch.slowlog.message": "[logs][0]", "elasticsearch.slowlog.took": "9ms" });
    control.store.record_slowlog(&id, &[(later() - 600_000, entry.to_string())]).await.unwrap();
    control.deliver_exports_at(later()).await;
    let after = otlp_logs(&seen, "roll.search.slowlog");
    assert_eq!(after.len(), 3, "{after:?}");
    assert_eq!(after[2]["body"]["stringValue"], "[logs][0] took 9ms");
    control.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(restarted_home);

    // Stopped: its places go with it.
    assert_eq!(e.call(Method::DELETE, &path, None).await.0, 204);
    assert_eq!(e.get(&path).await, json!({ "export": null, "other_targets": 0, "targets": [], "max_targets": 4 }));
    assert_eq!(e.call(Method::POST, &format!("{path}/test"), None).await.0, 404);
}

fn slow_entry(ms: &str) -> String {
    json!({ "log.level": "WARN", "log.logger": "index.search.slowlog.query", "elasticsearch.slowlog.message": "[logs][0]", "elasticsearch.slowlog.took": ms }).to_string()
}

fn later_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64 + 600_000
}

/// An export moved to another collector (scheme, host or port) without its own headers is
/// refused, so the first collector's key never reaches a host someone else chose; `{}` sends it
/// none, and another path on the same collector keeps the key (review of #1972).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_collector_never_gets_the_old_ones_key() {
    use reqwest::Method;
    let (a, seen_a, _) = collector().await;
    let (b, seen_b, _) = collector().await;
    let e = env_with(|c| c.exports_allow_private = true).await;
    let c = e.post("/v1/search/clusters", json!({ "name": "moved" })).await;
    let id = c["id"].as_str().unwrap().to_string();
    let path = format!("/v1/search/clusters/{id}/export");
    let set = json!({ "url": a, "headers": { "authorization": "Bearer key-of-collector-a" }, "streams": ["slowlog"] });
    assert_eq!(e.call(Method::PUT, &path, Some(set)).await.0, 200);
    let (s, v) = e.call(Method::PUT, &path, Some(json!({ "url": b, "streams": ["slowlog"] }))).await;
    assert!(s == 400 && v["error"].as_str().unwrap().contains("[headers]") && !v.to_string().contains("key-of-collector-a"), "{s} {v}");
    // Another path on the same collector keeps its key.
    assert_eq!(e.call(Method::PUT, &path, Some(json!({ "url": format!("{a}/"), "streams": ["slowlog"] }))).await.0, 200);
    e.control.store.record_slowlog(&id, &[(later_ms() - 600_000, slow_entry("1ms"))]).await.unwrap();
    e.control.deliver_exports_at(later_ms()).await;
    let sent_a: Vec<_> = seen_a.lock().unwrap().iter().map(|(_, h, _)| h.get("authorization").and_then(|v| v.to_str().ok()).map(str::to_string)).collect();
    assert_eq!(sent_a, [Some("Bearer key-of-collector-a".to_string())]);
    // To b with no headers: b gets the next batch, and no key.
    assert_eq!(e.call(Method::PUT, &path, Some(json!({ "url": b, "headers": {}, "streams": ["slowlog"] }))).await.0, 200);
    e.control.store.record_slowlog(&id, &[(later_ms() - 600_000, slow_entry("2ms"))]).await.unwrap();
    e.control.deliver_exports_at(later_ms()).await;
    let seen = seen_b.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert!(seen.iter().all(|(_, h, _)| h.get("authorization").is_none()), "collector b was sent collector a's key");
}

/// A batch a collector keeps refusing (a 413) holds its stream, which says so on the export, as
/// does an audit object that won't read; the cluster's admin moves the stream past either
/// (`…/export/streams/{stream}/skip`), never roll; and an export whose maker may no longer
/// administer the cluster pauses, saying so, until they may again (review of #1972).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_batch_holds_its_stream_until_an_admin_skips_it() {
    use reqwest::Method;
    let (base, seen, answer) = collector().await;
    let e = env_with(|c| c.exports_allow_private = true).await;
    let admins = Arc::new(std::sync::Mutex::new(Some(true)));
    let may = admins.clone();
    e.control.set_export_makers(Arc::new(move |_maker: search_control::alerts::Maker<'_>, _cluster: &str| may.lock().unwrap().ok_or_else(|| "unread".to_string())));
    let (s, c) = e.call_as("pat", Method::POST, "/v1/search/clusters", Some(json!({ "name": "refused" }))).await;
    assert_eq!(s, 200, "{c}");
    let (id, name) = (c["id"].as_str().unwrap().to_string(), c["name"].as_str().unwrap().to_string());
    let path = format!("/v1/search/clusters/{id}/export");
    let (s, v) = e.call_as("pat", Method::PUT, &path, Some(json!({ "url": base, "streams": ["slowlog"] }))).await;
    assert_eq!(s, 200, "{v}");

    // Refused for good: held, failing, and the next try waits.
    *answer.lock().unwrap() = (413, None, "{\"message\":\"request entity too large\"}".to_string());
    e.control.store.record_slowlog(&id, &[(later_ms() - 600_000, slow_entry("1ms"))]).await.unwrap();
    e.control.deliver_exports_at(later_ms()).await;
    let v = e.get(&path).await;
    assert_eq!((&v["export"]["status"], &v["export"]["streams"]["slowlog"]["state"]), (&json!("failing"), &json!("error")), "{v}");
    assert!(v["export"]["streams"]["slowlog"]["last_error"].as_str().unwrap().contains("413"), "{v}");
    let skip = format!("{path}/streams/slowlog/skip");
    assert_eq!(e.call_as("stranger", Method::POST, &skip, None).await.0, 404);
    assert_eq!(e.call(Method::POST, &format!("{path}/streams/metrics/skip"), None).await.0, 404, "not one of its streams");
    let (s, v) = e.call(Method::POST, &skip, None).await;
    assert_eq!((s, &v["skipped"]), (200, &json!(1)), "{v}");
    assert_eq!(e.call(Method::POST, &skip, None).await.0, 409, "nothing held now");
    *answer.lock().unwrap() = (200, None, "{}".to_string());
    e.control.store.record_slowlog(&id, &[(later_ms() - 600_000, slow_entry("2ms"))]).await.unwrap();
    e.control.deliver_exports_at(later_ms()).await;
    let sent = otlp_logs(&seen, "roll.search.slowlog");
    assert_eq!(sent.len(), 1, "only what came after the skip: {sent:?}");
    assert_eq!(sent[0]["body"]["stringValue"], "[logs][0] took 2ms");

    // An audit object that won't read: the stream says so, and the admin skips it unread.
    assert_eq!(e.call_as("pat", Method::PUT, &path, Some(json!({ "url": base, "streams": ["slowlog", "audit"] }))).await.0, 200);
    e.control.node.audit.flush_all().await;
    let key = search_store::keys::audit_key(&name, later_ms() - 600_000, later_ms() - 600_000, 7);
    e.objects.put(&key, bytes::Bytes::from_static(b"not zstd")).await.unwrap();
    e.control.deliver_exports_at(later_ms()).await;
    let v = e.get(&path).await;
    let audit = &v["export"]["streams"]["audit"];
    assert!(audit["state"] == "error" && audit["last_error"].as_str().unwrap().contains("building the next batch failed"), "{v}");
    let (s, v) = e.call(Method::POST, &format!("{path}/streams/audit/skip"), None).await;
    assert_eq!((s, &v["skipped"]), (200, &Value::Null), "{v}");
    assert_eq!(e.get(&path).await["export"]["streams"]["audit"]["state"], "ok");

    // Whether its maker still may couldn't be looked up: nothing is sent, and it isn't called paused.
    *admins.lock().unwrap() = None;
    e.control.store.record_slowlog(&id, &[(later_ms() - 600_000, slow_entry("3ms"))]).await.unwrap();
    e.control.deliver_exports_at(later_ms()).await;
    let v = e.get(&path).await;
    assert_eq!((&v["export"]["status"], &v["export"]["paused"]), (&json!("ok"), &Value::Null), "{v}");
    assert_eq!(otlp_logs(&seen, "roll.search.slowlog").len(), 1, "sent without knowing whether its maker may");

    // They may no longer administer the cluster: paused, saying why, until they may again.
    *admins.lock().unwrap() = Some(false);
    e.control.deliver_exports_at(later_ms()).await;
    let v = e.get(&path).await;
    assert_eq!((&v["export"]["status"], &v["export"]["streams"]["slowlog"]["state"]), (&json!("paused"), &json!("ok")), "{v}");
    assert!(v["export"]["paused"].as_str().unwrap().contains("administer"), "{v}");
    assert_eq!(otlp_logs(&seen, "roll.search.slowlog").len(), 1, "nothing sent while paused");
    *admins.lock().unwrap() = Some(true);
    e.control.deliver_exports_at(later_ms()).await;
    assert_eq!(otlp_logs(&seen, "roll.search.slowlog").len(), 2);
    assert_eq!(e.get(&path).await["export"]["status"], "ok");
}

/// On Postgres a line's number is handed out before its write commits, so a later number could be
/// read first and the export would move past the earlier one. The trimming in `record_slowlog`
/// reads what the other write adds: of two that overlap, one runs again and takes new numbers. Each
/// line goes out once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_log_line_written_beside_a_later_one_is_exported() {
    use reqwest::Method;
    let (base, seen, _) = collector().await;
    let e = env_with(|c| c.exports_allow_private = true).await;
    let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(e.home.join("search.db")), "search").unwrap();
    if db.pg_schema().is_none() {
        eprintln!("skipped: SQLite has one writer");
        return;
    }
    let c = e.post("/v1/search/clusters", json!({ "name": "overlap" })).await;
    let id = c["id"].as_str().unwrap().to_string();
    // One line short of what a cluster keeps, before the export starts: never sent.
    let old = later_ms() - 700_000;
    let lines: Vec<_> = (1..search_es::slowlog::MAX_ENTRIES as i64).map(|n| (old + n, slow_entry("old"))).collect();
    e.control.store.record_slowlog(&id, &lines).await.unwrap();
    let set = json!({ "url": base, "streams": ["slowlog"] });
    assert_eq!(e.call(Method::PUT, &format!("/v1/search/clusters/{id}/export"), Some(set)).await.0, 200);

    // The oldest line is held: the first write, two lines, has its numbers and waits to trim it.
    let (held, holding) = std::sync::mpsc::channel::<i64>();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let (db2, id2) = (db.clone(), id.clone());
    let holder = std::thread::spawn(move || {
        db2.write(|x| {
            x.execute("UPDATE search_slowlog SET data = data WHERE cluster_id = ?1 AND at = ?2", code_sql::params![id2, old + 1])?;
            held.send(x.query_row("SELECT CAST(pg_backend_pid() AS BIGINT)", (), |r| r.get(0))?).unwrap();
            wait.recv().unwrap();
            // Undone, so it's in nobody's way.
            Err::<(), _>(code_sql::Error::Other("let go".into()))
        })
    });
    let pid = tokio::task::spawn_blocking(move || holding.recv().unwrap()).await.unwrap();
    let (control, id2) = (e.control.clone(), id.clone());
    let first = tokio::spawn(async move { control.store.record_slowlog(&id2, &[(later_ms() - 600_000, slow_entry("1ms")), (later_ms() - 600_000, slow_entry("2ms"))]).await });
    let waits = || db.read(|x| x.query_row("SELECT COUNT(*) FROM pg_stat_activity WHERE CAST(?1 AS INTEGER) = ANY(pg_blocking_pids(pid))", code_sql::params![pid], |r| r.get::<_, i64>(0))).unwrap();
    for n in 0.. {
        if waits() > 0 {
            break;
        }
        assert!(n < 500, "the first write never waited");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    // The second, a later number, is there and sent before the first one ends.
    e.control.store.record_slowlog(&id, &[(later_ms() - 600_000, slow_entry("3ms"))]).await.unwrap();
    e.control.deliver_exports_at(later_ms()).await;
    let sent = || otlp_logs(&seen, "roll.search.slowlog").iter().map(|r| r["body"]["stringValue"].as_str().unwrap().replace("[logs][0] took ", "")).collect::<Vec<_>>();
    assert_eq!(sent(), ["3ms"]);
    assert!(!first.is_finished());

    go.send(()).unwrap();
    assert!(holder.join().unwrap().is_err());
    first.await.unwrap().unwrap();
    e.control.deliver_exports_at(later_ms()).await;
    e.control.deliver_exports_at(later_ms()).await;
    assert_eq!(sent(), ["3ms", "1ms", "2ms"], "every line, once");
}

/// A skip moves past the batch the collector refused, not the bigger one built now from the
/// same position: entries recorded after the refusal were never sent, so they aren't the admin's
/// to lose (review r2 of #1972).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_skip_drops_only_the_refused_batch() {
    use reqwest::Method;
    let (base, seen, answer) = collector().await;
    let e = env_with(|c| c.exports_allow_private = true).await;
    let c = e.post("/v1/search/clusters", json!({ "name": "skipsize" })).await;
    let id = c["id"].as_str().unwrap().to_string();
    let path = format!("/v1/search/clusters/{id}/export");
    assert_eq!(e.call(Method::PUT, &path, Some(json!({ "url": base, "streams": ["slowlog"] }))).await.0, 200);
    *answer.lock().unwrap() = (413, None, "{\"message\":\"too large\"}".to_string());
    e.control.store.record_slowlog(&id, &[(later_ms() - 600_000, slow_entry("1ms"))]).await.unwrap();
    e.control.deliver_exports_at(later_ms()).await;
    assert_eq!(e.get(&path).await["export"]["streams"]["slowlog"]["state"], "error");
    // Three more come in while the refused one is held (the next try waits its backoff).
    for ms in ["2ms", "3ms", "4ms"] {
        e.control.store.record_slowlog(&id, &[(later_ms() - 600_000, slow_entry(ms))]).await.unwrap();
    }
    let (s, v) = e.call(Method::POST, &format!("{path}/streams/slowlog/skip"), None).await;
    assert_eq!(s, 200, "{v}");
    *answer.lock().unwrap() = (200, None, "{}".to_string());
    e.control.deliver_exports_at(later_ms()).await;
    let sent = otlp_logs(&seen, "roll.search.slowlog");
    assert_eq!((&v["skipped"], sent.len()), (&json!(1), 3), "the skip dropped entries never sent: {v} then {sent:?}");
    assert_eq!(sent[0]["body"]["stringValue"], "[logs][0] took 2ms");
}

/// A stream that held a refused batch, then was paused (its maker lost admin) and resumed,
/// still shows the held batch and can still be skipped: the pause is the export's (review r2 of
/// #1972).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pause_keeps_a_held_batch_visible_and_skippable() {
    use reqwest::Method;
    let (base, _seen, answer) = collector().await;
    let e = env_with(|c| c.exports_allow_private = true).await;
    let admins = Arc::new(std::sync::Mutex::new(Some(true)));
    let may = admins.clone();
    e.control.set_export_makers(Arc::new(move |_maker: search_control::alerts::Maker<'_>, _cluster: &str| may.lock().unwrap().ok_or_else(|| "unread".to_string())));
    let (s, c) = e.call_as("pat", Method::POST, "/v1/search/clusters", Some(json!({ "name": "pausedheld" }))).await;
    assert_eq!(s, 200, "{c}");
    let id = c["id"].as_str().unwrap().to_string();
    let path = format!("/v1/search/clusters/{id}/export");
    assert_eq!(e.call_as("pat", Method::PUT, &path, Some(json!({ "url": base, "streams": ["slowlog"] }))).await.0, 200);
    *answer.lock().unwrap() = (413, None, "{\"message\":\"too large\"}".to_string());
    e.control.store.record_slowlog(&id, &[(later_ms() - 600_000, slow_entry("1ms"))]).await.unwrap();
    e.control.deliver_exports_at(later_ms()).await;
    assert_eq!(e.get(&path).await["export"]["status"], "failing");
    *admins.lock().unwrap() = Some(false);
    e.control.deliver_exports_at(later_ms()).await;
    let v = e.get(&path).await;
    assert_eq!((&v["export"]["status"], &v["export"]["streams"]["slowlog"]["state"]), (&json!("paused"), &json!("error")), "{v}");
    *admins.lock().unwrap() = Some(true);
    e.control.deliver_exports_at(later_ms()).await;
    let v = e.get(&path).await;
    let (s, skip) = e.call(Method::POST, &format!("{path}/streams/slowlog/skip"), None).await;
    assert!(v["export"]["status"] == "failing" && v["export"]["streams"]["slowlog"]["last_error"].as_str().is_some_and(|w| w.contains("413")) && s == 200, "resumed: {v}; skip {s} {skip}");
}

/// A batch a collector calls too large (413) is halved and sent again at once, down to what it
/// takes, so every entry arrives once and in order without anyone skipping (review r2 of #1972).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_batch_too_large_for_the_collector_is_halved() {
    use reqwest::Method;
    // Takes at most two log records a request.
    let got: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/otlp", listener.local_addr().unwrap());
    let keep = got.clone();
    let router = axum::Router::new().fallback(move |body: String| {
        let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        let records: Vec<String> = v.pointer("/resourceLogs/0/scopeLogs/0/logRecords").and_then(Value::as_array).into_iter().flatten().map(|r| r["body"]["stringValue"].as_str().unwrap_or("").to_string()).collect();
        let status = if records.len() > 2 {
            axum::http::StatusCode::PAYLOAD_TOO_LARGE
        } else {
            keep.lock().unwrap().extend(records);
            axum::http::StatusCode::OK
        };
        async move { status }
    });
    tokio::spawn(async move { axum::serve(listener, router).await });
    let e = env_with(|c| c.exports_allow_private = true).await;
    let c = e.post("/v1/search/clusters", json!({ "name": "halved" })).await;
    let id = c["id"].as_str().unwrap().to_string();
    let path = format!("/v1/search/clusters/{id}/export");
    assert_eq!(e.call(Method::PUT, &path, Some(json!({ "url": base, "streams": ["slowlog"] }))).await.0, 200);
    let entries: Vec<(i64, String)> = (1..=5).map(|i| (later_ms() - 600_000, slow_entry(&format!("{i}ms")))).collect();
    e.control.store.record_slowlog(&id, &entries).await.unwrap();
    e.control.deliver_exports_at(later_ms()).await;
    let want: Vec<String> = (1..=5).map(|i| format!("[logs][0] took {i}ms")).collect();
    assert_eq!(*got.lock().unwrap(), want);
    let v = e.get(&path).await;
    assert_eq!((&v["export"]["status"], &v["export"]["streams"]["slowlog"]["records"]), (&json!("ok"), &json!(5)), "{v}");
}

/// Two targets, as Datadog's agentless intakes need: metrics to one URL and logs to another, each
/// used as is (`exact`) with its own key, and each target's streams on their own, so one collector
/// failing holds only its own batches; a URL used as is takes one signal's streams, a name is
/// checked, and a cluster has at most four targets.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn targets_send_metrics_and_logs_to_their_own_urls_with_their_own_keys() {
    use reqwest::Method;
    let (m, seen_m, _) = collector().await;
    let (l, seen_l, answer_l) = collector().await;
    let e = env_with(|c| {
        c.exports_allow_private = true;
        c.alert_retry = Duration::from_secs(3600);
    })
    .await;
    let c = e.post("/v1/search/clusters", json!({ "name": "twotargets" })).await;
    let id = c["id"].as_str().unwrap().to_string();
    let (user, pw) = creds(&c);
    let path = format!("/v1/search/clusters/{id}/export");
    // As is, each URL takes one signal: metrics with logs is refused, and so is a bad name.
    let both = json!({ "url": format!("{m}/v1/metrics"), "exact": true, "streams": ["metrics", "slowlog"] });
    assert_eq!(e.call(Method::PUT, &format!("{path}?target=dd-metrics"), Some(both)).await.0, 400);
    assert_eq!(e.call(Method::PUT, &format!("{path}?target=Bad_Name"), Some(json!({ "url": m }))).await.0, 400);
    let metrics = json!({ "url": format!("{m}/v1/metrics"), "exact": true, "streams": ["metrics"], "headers": { "dd-api-key": "metrics-key-0123" } });
    let (s, v) = e.call(Method::PUT, &format!("{path}?target=dd-metrics"), Some(metrics)).await;
    assert_eq!(s, 200, "{v}");
    let logs = json!({ "url": format!("{l}/v1/logs"), "exact": true, "streams": ["slowlog"], "headers": { "dd-api-key": "logs-key-0123" } });
    assert_eq!(e.call(Method::PUT, &format!("{path}?target=dd-logs"), Some(logs)).await.0, 200);
    let v = e.get(&path).await;
    let names: std::collections::BTreeSet<&str> = v["targets"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names, std::collections::BTreeSet::from(["dd-logs", "dd-metrics"]), "{v}");
    assert_eq!((&v["export"], &v["other_targets"]), (&Value::Null, &json!(2)), "no default target, two others: {v}");
    assert!(!v.to_string().contains("-key-0123"), "{v}");

    // Traffic, a slow log entry; delivered: each collector gets its own signal with its own key.
    assert_eq!(e.es(&user, &pw, Method::PUT, "/logs", None).await.0, 200);
    assert_eq!(e.es(&user, &pw, Method::POST, "/logs/_search", Some(json!({ "query": { "match_all": {} } }))).await.0, 200);
    e.control.sample().await.unwrap();
    e.control.store.record_slowlog(&id, &[(later_ms() - 600_000, slow_entry("1ms"))]).await.unwrap();
    e.control.deliver_exports_at(later_ms()).await;
    let sent = |seen: &Collected| seen.lock().unwrap().iter().map(|(p, h, _)| (p.clone(), h.get("dd-api-key").and_then(|v| v.to_str().ok()).map(str::to_string))).collect::<std::collections::BTreeSet<_>>();
    assert_eq!(sent(&seen_m), std::collections::BTreeSet::from([("/otlp/v1/metrics".to_string(), Some("metrics-key-0123".to_string()))]));
    assert_eq!(sent(&seen_l), std::collections::BTreeSet::from([("/otlp/v1/logs".to_string(), Some("logs-key-0123".to_string()))]));
    assert!(!otlp_requests(&seen_m).is_empty() && otlp_logs(&seen_l, "roll.search.slowlog").len() == 1);

    // The logs collector fails: only its target holds.
    *answer_l.lock().unwrap() = (503, Some("3600"), "{}".to_string());
    e.control.store.record_slowlog(&id, &[(later_ms() - 600_000, slow_entry("2ms"))]).await.unwrap();
    e.control.deliver_exports_at(later_ms()).await;
    let v = e.get(&format!("{path}?target=dd-logs")).await;
    assert_eq!((&v["export"]["name"], &v["export"]["status"]), (&json!("dd-logs"), &json!("failing")), "{v}");
    let metrics_target = v["targets"].as_array().unwrap().iter().find(|t| t["name"] == "dd-metrics").unwrap();
    assert_eq!((&metrics_target["status"], &metrics_target["exact"]), (&json!("ok"), &json!(true)), "{v}");
    // Its held batch is skipped by the target's name; there's no default target to skip on.
    assert_eq!(e.call(Method::POST, &format!("{path}/streams/slowlog/skip"), None).await.0, 404);
    let (s, skip) = e.call(Method::POST, &format!("{path}/streams/slowlog/skip?target=dd-logs"), None).await;
    assert_eq!((s, &skip["target"], &skip["skipped"]), (200, &json!("dd-logs"), &json!(1)), "{skip}");
    // A change that leaves out `exact` and `streams` keeps them (a key rotated from the CLI).
    let (s, v) = e.call(Method::PUT, &format!("{path}?target=dd-metrics"), Some(json!({ "url": format!("{m}/v1/metrics"), "headers": { "dd-api-key": "metrics-key-0456" } }))).await;
    assert_eq!((s, &v["export"]["exact"], &v["export"]["streams"].as_object().map(|o| o.len())), (200, &json!(true), &Some(1)), "{v}");
    // A test to a target sending metrics alone goes as a metric point to its URL.
    assert_eq!(e.call(Method::POST, &format!("{path}/test?target=dd-metrics"), None).await.0, 202);
    e.control.deliver_exports_at(later_ms()).await;
    assert_eq!(e.get(&format!("{path}?target=dd-metrics")).await["export"]["test"]["ok"], true);
    assert!(seen_m.lock().unwrap().iter().any(|(p, _, b)| p == "/otlp/v1/metrics" && b.to_string().contains("roll.search.export.test")));

    // At most four; deleting one leaves the others.
    for t in ["third", "fourth"] {
        assert_eq!(e.call(Method::PUT, &format!("{path}?target={t}"), Some(json!({ "url": m, "streams": ["audit"] }))).await.0, 200);
    }
    assert_eq!(e.call(Method::PUT, &format!("{path}?target=fifth"), Some(json!({ "url": m }))).await.0, 409);
    // A misspelt parameter is refused, never read as `default`.
    assert_eq!(e.call(Method::DELETE, &format!("{path}?targte=third"), None).await.0, 400);
    assert_eq!(e.call(Method::DELETE, &format!("{path}?target=third"), None).await.0, 204);
    assert_eq!(e.call(Method::DELETE, &format!("{path}?target=third"), None).await.0, 404);
    assert_eq!(e.get(&path).await["targets"].as_array().unwrap().len(), 3);
}

/// A collector that keeps each body's bytes as sent (a protobuf one isn't text), with its path
/// and headers, and answers the status and body a test sets. What it refuses isn't kept.
type RawCollected = Arc<std::sync::Mutex<Vec<(String, axum::http::HeaderMap, Vec<u8>)>>>;
type RawAnswer = Arc<std::sync::Mutex<(u16, Vec<u8>)>>;

async fn raw_collector() -> (String, RawCollected, RawAnswer) {
    let seen: RawCollected = Arc::default();
    let answer: RawAnswer = Arc::new(std::sync::Mutex::new((200, Vec::new())));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/otlp", listener.local_addr().unwrap());
    let (keep, says) = (seen.clone(), answer.clone());
    let router = axum::Router::new().fallback(move |uri: axum::http::Uri, headers: axum::http::HeaderMap, body: axum::body::Bytes| {
        let (status, bytes) = says.lock().unwrap().clone();
        if status == 200 {
            keep.lock().unwrap().push((uri.path().to_string(), headers, body.to_vec()));
        }
        async move { (axum::http::StatusCode::from_u16(status).unwrap(), bytes) }
    });
    tokio::spawn(async move { axum::serve(listener, router).await });
    (base, seen, answer)
}

/// A target's `encoding` (search-control's `exports`, `roll_otlp::proto`): a target that asks
/// for protobuf is sent OTLP/HTTP protobuf (`application/x-protobuf`, its own headers) that the
/// official definitions decode to the very records a JSON target beside it is sent, for metrics,
/// the slow log, the audit log and a test; the JSON target's bytes are what they were before
/// encodings; a protobuf collector's `partial_success` and its refusal are read; a change that
/// says no encoding keeps the target's, one that says another changes it, and anything else is
/// refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_protobuf_target_sends_the_same_records_as_a_json_one() {
    use opentelemetry_proto::tonic::collector::logs::v1::{ExportLogsPartialSuccess, ExportLogsServiceRequest, ExportLogsServiceResponse};
    use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
    use opentelemetry_proto::tonic::logs::v1::LogRecord;
    use prost::Message as _;
    use reqwest::Method;
    const PB_KEY: &str = "pb-collector-key-0123456789";
    let (json_base, json_seen, _) = raw_collector().await;
    let (pb_base, pb_seen, pb_answer) = raw_collector().await;
    let e = env_with(|c| {
        c.exports_allow_private = true;
        c.alert_retry = Duration::from_secs(3600);
    })
    .await;
    let c = e.post("/v1/search/clusters", json!({ "name": "encoded" })).await;
    let id = c["id"].as_str().unwrap().to_string();
    let (user, pw) = creds(&c);
    let path = format!("/v1/search/clusters/{id}/export");
    let pb_path = format!("{path}?target=pb");

    // json or protobuf, nothing else; a target that says neither sends JSON.
    let (s, v) = e.call(Method::PUT, &path, Some(json!({ "url": json_base, "encoding": "grpc" }))).await;
    assert!(s == 400 && v.to_string().contains("[encoding] is json or protobuf"), "{s} {v}");
    let (s, v) = e.call(Method::PUT, &path, Some(json!({ "url": json_base, "headers": { "x-key": "json-collector-key-0123" } }))).await;
    assert_eq!((s, &v["export"]["encoding"]), (200, &json!("json")), "{v}");
    let (s, v) = e.call(Method::PUT, &pb_path, Some(json!({ "url": pb_base, "encoding": "protobuf", "headers": { "dd-api-key": PB_KEY } }))).await;
    assert_eq!((s, &v["export"]["encoding"]), (200, &json!("protobuf")), "{v}");

    // Traffic for all three streams (a search slow enough for its log, a failed login).
    let slow = json!({ "settings": { "index.search.slowlog.threshold.query.warn": "0ms" } });
    assert_eq!(e.es(&user, &pw, Method::PUT, "/logs", Some(slow)).await.0, 200);
    assert_eq!(e.es(&user, &pw, Method::PUT, "/logs/_doc/1?refresh=true", Some(json!({ "msg": "hello" }))).await.0, 201);
    assert_eq!(e.es(&user, &pw, Method::POST, "/logs/_search", Some(json!({ "query": { "match": { "msg": "hello" } } }))).await.0, 200);
    assert_eq!(e.es(&user, "not-the-password", Method::GET, "/logs/_search", None).await.0, 401);
    e.control.sample().await.unwrap();
    e.control.node.audit.flush_all().await;
    e.control.deliver_exports_at(later_ms()).await;

    let header = |h: &axum::http::HeaderMap, name: &str| h.get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
    // Each collector's bodies at one signal's path, in the order sent.
    let bodies = |seen: &RawCollected, path: &str| seen.lock().unwrap().iter().filter(|(p, _, _)| p == path).map(|(_, _, b)| b.clone()).collect::<Vec<_>>();
    // The JSON target: `application/json`, and the bytes serde_json writes for the batch (compact,
    // keys in order), as before encodings.
    {
        let seen = json_seen.lock().unwrap();
        assert!(seen.len() >= 3, "metrics, slow log and audit: {}", seen.len());
        for (p, h, body) in seen.iter() {
            assert_eq!((header(h, "content-type").as_deref(), header(h, "x-key").as_deref()), (Some("application/json"), Some("json-collector-key-0123")), "{p}");
            assert_eq!(&serde_json::to_vec(&serde_json::from_slice::<Value>(body).unwrap()).unwrap(), body, "{p}");
        }
    }
    // The protobuf target: `application/x-protobuf` with its own key, never JSON.
    {
        let seen = pb_seen.lock().unwrap();
        assert!(seen.len() >= 3, "metrics, slow log and audit: {}", seen.len());
        for (p, h, body) in seen.iter() {
            assert_eq!((header(h, "content-type").as_deref(), header(h, "dd-api-key").as_deref(), header(h, "x-key")), (Some("application/x-protobuf"), Some(PB_KEY), None), "{p}");
            assert!(serde_json::from_slice::<Value>(body).is_err(), "{p}");
        }
    }
    // Metrics: the official decoding of the protobuf is the official reading of the JSON.
    let json_metrics: Vec<ExportMetricsServiceRequest> = bodies(&json_seen, "/otlp/v1/metrics").iter().map(|b| serde_json::from_slice(b).unwrap()).collect();
    let pb_metrics: Vec<ExportMetricsServiceRequest> = bodies(&pb_seen, "/otlp/v1/metrics").iter().map(|b| ExportMetricsServiceRequest::decode(b.as_slice()).unwrap()).collect();
    assert_eq!(pb_metrics, json_metrics);
    let names: Vec<&str> = pb_metrics[0].resource_metrics[0].scope_metrics[0].metrics.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["roll.search.requests", "roll.search.request.duration"]);
    // Logs, by scope: the same records in the same order.
    let records = |requests: &[ExportLogsServiceRequest], scope: &str| -> Vec<LogRecord> {
        let scopes = requests.iter().flat_map(|r| &r.resource_logs).flat_map(|rl| &rl.scope_logs);
        scopes.filter(|sl| sl.scope.as_ref().is_some_and(|s| s.name == scope)).flat_map(|sl| sl.log_records.clone()).collect()
    };
    let json_logs = || bodies(&json_seen, "/otlp/v1/logs").iter().map(|b| serde_json::from_slice(b).unwrap()).collect::<Vec<ExportLogsServiceRequest>>();
    let pb_logs = || bodies(&pb_seen, "/otlp/v1/logs").iter().map(|b| ExportLogsServiceRequest::decode(b.as_slice()).unwrap()).collect::<Vec<ExportLogsServiceRequest>>();
    let (jl, pl) = (json_logs(), pb_logs());
    let slowlog = records(&pl, "roll.search.slowlog");
    assert_eq!((slowlog.len(), slowlog[0].severity_text.as_str()), (1, "WARN"), "{slowlog:?}");
    assert_eq!(slowlog, records(&jl, "roll.search.slowlog"));
    assert_eq!(pl[0].resource_logs[0].resource, jl[0].resource_logs[0].resource, "the same resource");
    // The audit log: the protobuf target was set a moment later, so it's sent no entry the JSON
    // one isn't, and each is the same record.
    let (json_audit, pb_audit) = (records(&jl, "roll.search.audit"), records(&pl, "roll.search.audit"));
    let failed = pb_audit.iter().find(|r| r.body.as_ref().is_some_and(|b| b.value == Some(opentelemetry_proto::tonic::common::v1::any_value::Value::StringValue("authentication_failed".into())))).expect("the failed login");
    assert_eq!(failed.severity_text, "WARN");
    assert!(pb_audit.iter().all(|r| json_audit.contains(r)), "{pb_audit:?}\n{json_audit:?}");
    // What bounds a log batch is its JSON: the protobuf of the same batch is smaller.
    let slow_batch = |seen: &RawCollected, as_json: bool| {
        let all = bodies(seen, "/otlp/v1/logs");
        let is = |b: &Vec<u8>| if as_json { serde_json::from_slice::<ExportLogsServiceRequest>(b).unwrap() } else { ExportLogsServiceRequest::decode(b.as_slice()).unwrap() };
        all.into_iter().find(|b| !records(&[is(b)], "roll.search.slowlog").is_empty()).unwrap()
    };
    assert!(slow_batch(&pb_seen, false).len() < slow_batch(&json_seen, true).len());

    // A test to each: the JSON target's is byte for byte the body roll sent before encodings,
    // and the protobuf target's is that record.
    for p in [&path, &pb_path] {
        let test = p.replace("/export", "/export/test");
        assert_eq!(e.call(Method::POST, &test, None).await.0, 202);
    }
    e.control.deliver_exports_at(later_ms()).await;
    let state = e.get(&path).await;
    let at = state["export"]["test"]["at"].as_i64().unwrap();
    assert!(state["targets"].as_array().unwrap().iter().all(|t| t["test"]["ok"] == true), "{state}");
    let golden = format!(
        r#"{{"resourceLogs":[{{"resource":{{"attributes":[{{"key":"service.name","value":{{"stringValue":"roll-search"}}}},{{"key":"roll.search.cluster","value":{{"stringValue":"encoded"}}}},{{"key":"roll.search.cluster_id","value":{{"stringValue":"{id}"}}}}]}},"scopeLogs":[{{"logRecords":[{{"attributes":[{{"key":"event.name","value":{{"stringValue":"roll.search.export.test"}}}}],"body":{{"stringValue":"roll search export test"}},"severityNumber":9,"severityText":"INFO","timeUnixNano":"{at}000000"}}],"scope":{{"name":"roll.search.export"}}}}]}}]}}"#
    );
    let tested = bodies(&json_seen, "/otlp/v1/logs").into_iter().map(|b| String::from_utf8(b).unwrap()).find(|b| b.contains(r#""name":"roll.search.export"}"#)).expect("the test's body");
    assert_eq!(tested, golden);
    let sent = records(&pb_logs(), "roll.search.export");
    let mut expected = records(&[serde_json::from_str(&golden).unwrap()], "roll.search.export");
    expected[0].time_unix_nano = sent[0].time_unix_nano;
    assert_eq!(sent, expected);

    // The protobuf collector takes a batch in part, in protobuf: the stream counts what it
    // rejected, in its words, and the batch isn't sent again. Its count is its own word: more
    // than the batch held counts as the batch (review of #2664).
    let partial = ExportLogsServiceResponse { partial_success: Some(ExportLogsPartialSuccess { rejected_log_records: i64::MAX, error_message: "too old".into() }) };
    *pb_answer.lock().unwrap() = (200, partial.encode_to_vec());
    e.control.store.record_slowlog(&id, &[(later_ms() - 600_000, slow_entry("2ms"))]).await.unwrap();
    e.control.deliver_exports_at(later_ms()).await;
    let pb = e.get(&pb_path).await["export"]["streams"]["slowlog"].clone();
    assert_eq!((&pb["state"], &pb["rejected"]), (&json!("partial"), &json!(1)), "{pb}");
    assert!(pb["last_error"].as_str().unwrap().ends_with("rejected 1 of 1 log records: too old"), "{pb}");
    assert_eq!(e.get(&path).await["export"]["streams"]["slowlog"]["state"], "ok");
    // A total that a collector drove to the top before counts were clamped stays there: one
    // more rejected record doesn't pass it, and the export still reads.
    let catalog = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(e.home.join("search.db")), "search").unwrap();
    catalog.write(|x| x.execute("UPDATE search_export_target_streams SET rejected = ?2 WHERE cluster_id = ?1 AND target = 'pb' AND stream = 'slowlog'", code_sql::params![id, i64::MAX])).unwrap();
    drop(catalog);
    e.control.store.record_slowlog(&id, &[(later_ms() - 600_000, slow_entry("20ms"))]).await.unwrap();
    e.control.deliver_exports_at(later_ms()).await;
    let pb = e.get(&pb_path).await["export"]["streams"]["slowlog"].clone();
    assert_eq!((&pb["state"], &pb["rejected"], &pb["records"]), (&json!("partial"), &json!(i64::MAX), &json!(3)), "{pb}");
    // It refuses one with a `google.rpc.Status` that echoes the key: held, in its words, without
    // the key.
    let message = format!("bad key {PB_KEY}");
    let mut status = vec![0x08, 16, 0x12, message.len() as u8];
    status.extend_from_slice(message.as_bytes());
    *pb_answer.lock().unwrap() = (401, status);
    e.control.store.record_slowlog(&id, &[(later_ms() - 600_000, slow_entry("3ms"))]).await.unwrap();
    e.control.deliver_exports_at(later_ms()).await;
    let state = e.get(&pb_path).await;
    let held = &state["export"]["streams"]["slowlog"];
    assert_eq!(held["state"], "error", "{state}");
    assert!(held["last_error"].as_str().unwrap().ends_with("answered 401 Unauthorized: bad key [redacted]") && !state.to_string().contains("collector-key"), "{state}");

    // A change that says no encoding keeps it (and the key): the held batch goes, as protobuf.
    *pb_answer.lock().unwrap() = (200, Vec::new());
    let (s, v) = e.call(Method::PUT, &pb_path, Some(json!({ "url": pb_base }))).await;
    assert_eq!((s, &v["export"]["encoding"]), (200, &json!("protobuf")), "{v}");
    e.control.deliver_exports_at(later_ms()).await;
    let took = records(&pb_logs(), "roll.search.slowlog");
    assert_eq!(took.last().unwrap().body.as_ref().unwrap().value, Some(opentelemetry_proto::tonic::common::v1::any_value::Value::StringValue("[logs][0] took 3ms".into())), "{took:?}");
    // Back to JSON: the next batch is JSON again, with the same key.
    let (s, v) = e.call(Method::PUT, &pb_path, Some(json!({ "url": pb_base, "encoding": "json" }))).await;
    assert_eq!((s, &v["export"]["encoding"]), (200, &json!("json")), "{v}");
    e.control.store.record_slowlog(&id, &[(later_ms() - 600_000, slow_entry("4ms"))]).await.unwrap();
    e.control.deliver_exports_at(later_ms()).await;
    let seen = pb_seen.lock().unwrap();
    let (_, h, body) = seen.iter().find(|(_, _, b)| String::from_utf8_lossy(b).contains("[logs][0] took 4ms")).expect("the batch after the change");
    assert_eq!((header(h, "content-type").as_deref(), header(h, "dd-api-key").as_deref()), (Some("application/json"), Some(PB_KEY)));
    assert!(serde_json::from_slice::<Value>(body).is_ok());
}

/// An export set before targets (one per cluster, in `search_exports`) is the cluster's `default`
/// target after an upgrade: its URL, sealed headers and each stream's place kept, so it sends on
/// from where it was with its key.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_export_set_before_targets_is_the_default_target() {
    let (base, seen, _) = collector().await;
    let e = env_with(|c| c.exports_allow_private = true).await;
    let c = e.post("/v1/search/clusters", json!({ "name": "legacy" })).await;
    let id = c["id"].as_str().unwrap().to_string();
    e.control.store.record_slowlog(&id, &[(later_ms() - 600_000, slow_entry("1ms"))]).await.unwrap();
    // The catalog as the version before wrote it: the first entry already sent.
    let mut cfg = e.cfg.clone();
    cfg.home = e.home.with_extension("upgraded");
    std::fs::create_dir_all(&cfg.home).unwrap();
    copy_catalog(&e.home, &cfg.home);
    // Sealed as the version before sealed it (kind `search export headers <cluster id>`), so the
    // test fails if the default target's sealing kind ever moves.
    let sealed = e.control.store.seal_secret(&format!("search export headers {id}"), r#"[["authorization","Bearer legacy-key"]]"#);
    assert!(!sealed.contains("legacy-key"));
    let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(cfg.home.join("search.db")), "search").unwrap();
    // Made as the version before made them, through `ensure_schema`: it gives Postgres SQLite's
    // types (INTEGER is 64 bits). `Conn::execute_batch` runs a statement as written, and there
    // Postgres's INTEGER holds 32.
    db.ensure_schema(
        "CREATE TABLE search_exports (cluster_id TEXT PRIMARY KEY, url TEXT NOT NULL, headers TEXT, header_names TEXT NOT NULL, streams TEXT NOT NULL, made_by TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, test_asked INTEGER, test TEXT, paused TEXT);
         CREATE TABLE search_export_streams (cluster_id TEXT NOT NULL, signal TEXT NOT NULL, cursor TEXT NOT NULL, state TEXT NOT NULL, error TEXT, error_at INTEGER, delivered_at INTEGER, failures INTEGER NOT NULL, retry_at INTEGER NOT NULL, running_until INTEGER NOT NULL, records INTEGER NOT NULL, bytes INTEGER NOT NULL, rejected INTEGER NOT NULL, held_cursor TEXT, held_records INTEGER, batch_limit INTEGER, PRIMARY KEY (cluster_id, signal))",
    )
    .unwrap();
    db.write(|x| {
        let row: i64 = x.query_row("SELECT MAX(rowid) FROM search_slowlog WHERE cluster_id = ?1", code_sql::params![id], |r| r.get(0))?;
        x.execute(
            "INSERT INTO search_exports (cluster_id, url, headers, header_names, streams, made_by, created_at, updated_at) VALUES (?1, ?2, ?3, '[\"authorization\"]', '[\"slowlog\"]', 'operator', 1, 1)",
            code_sql::params![id, base, sealed],
        )?;
        x.execute(
            "INSERT INTO search_export_streams (cluster_id, signal, cursor, state, failures, retry_at, running_until, records, bytes, rejected) VALUES (?1, 'slowlog', ?2, 'ok', 0, 0, 0, 1, 10, 0)",
            code_sql::params![id, json!({ "row": row }).to_string()],
        )
    })
    .unwrap();
    drop(db);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    cfg.http_port = listener.local_addr().unwrap().port();
    let control = Control::new(cfg.clone(), e.objects.clone()).await.unwrap();
    let v = control.export(&id, "default").await.unwrap();
    assert_eq!((&v["export"]["url"], &v["export"]["headers"], &v["export"]["streams"]["slowlog"]["records"]), (&json!(base), &json!(["authorization"]), &json!(1)), "{v}");
    control.store.record_slowlog(&id, &[(later_ms() - 600_000, slow_entry("2ms"))]).await.unwrap();
    control.deliver_exports_at(later_ms()).await;
    let sent = otlp_logs(&seen, "roll.search.slowlog");
    assert_eq!(sent.len(), 1, "only what came after its place: {sent:?}");
    assert_eq!(seen.lock().unwrap()[0].1.get("authorization").unwrap(), "Bearer legacy-key");
    control.shutdown().await.unwrap();
    drop(control);
    // A node of the version before changes the export after the move (a rolling upgrade): audit
    // only, its stream failing. At the next start its row wins as a change does: slowlog's place
    // goes, and audit is tried again at once.
    let far = i64::MAX / 4;
    let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(cfg.home.join("search.db")), "search").unwrap();
    db.write(|x| {
        x.execute("INSERT INTO search_exports (cluster_id, url, header_names, streams, made_by, created_at, updated_at) VALUES (?1, ?2, '[]', '[\"audit\"]', 'operator', 1, 2)", code_sql::params![id, base])?;
        x.execute("INSERT INTO search_export_streams (cluster_id, signal, cursor, state, failures, retry_at, running_until, records, bytes, rejected) VALUES (?1, 'audit', '{}', 'error', 3, ?2, 0, 0, 0, 0)", code_sql::params![id, far])
    })
    .unwrap();
    drop(db);
    Control::new(cfg.clone(), e.objects.clone()).await.unwrap().shutdown().await.unwrap();
    let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(cfg.home.join("search.db")), "search").unwrap();
    let rows: Vec<(String, i64)> = db.read(|x| x.query("SELECT stream, retry_at FROM search_export_target_streams WHERE cluster_id = ?1", code_sql::params![id], |r| Ok((r.get(0)?, r.get(1)?)))).unwrap();
    assert!(matches!(rows.as_slice(), [(s, at)] if s == "audit" && *at < far), "{rows:?}");
    let _ = std::fs::remove_dir_all(cfg.home);
}

/// With private addresses refused (every deployment but local development), a collector at one
/// written as an address or `localhost`, over plain http, or with credentials in its URL is
/// refused when set (a name that resolves to one is refused when sent: the client resolves
/// through `roll_net::PublicOnly`, whose own tests cover it), and nothing is kept.
#[tokio::test]
async fn an_export_to_a_private_address_is_refused() {
    use reqwest::Method;
    let e = env().await;
    let c = e.post("/v1/search/clusters", json!({ "name": "private" })).await;
    let path = format!("/v1/search/clusters/{}/export", c["id"].as_str().unwrap());
    for url in ["https://10.0.0.8/otlp", "https://169.254.169.254", "https://[::1]:4318", "https://localhost:4318", "http://collector.example.com", "https://user:pw-secret@collector.example.com"] {
        let (s, v) = e.call(Method::PUT, &path, Some(json!({ "url": url, "headers": { "dd-api-key": "a-datadog-key-0123" } }))).await;
        assert_eq!(s, 400, "{url}: {v}");
        assert!(!v.to_string().contains("pw-secret") && !v.to_string().contains("a-datadog-key"), "{v}");
    }
    assert_eq!(e.get(&path).await, json!({ "export": null, "other_targets": 0, "targets": [], "max_targets": 4 }));
}

/// The samples of an OpenMetrics 1.0 text exposition, by name and labels (less `cluster_id`),
/// after checking what a strict scraper checks: `# EOF` last, each family's `TYPE` before its
/// samples and its samples together, sample names its type allows, units its name ends with,
/// escaped label values, no sample twice, and histogram buckets cumulative up to `+Inf`.
fn openmetrics_samples(text: &str) -> std::collections::HashMap<String, f64> {
    let body = text.strip_suffix("# EOF\n").unwrap_or_else(|| panic!("no # EOF last:\n{text}"));
    let mut out = std::collections::HashMap::new();
    let mut types: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut family: Option<(String, String)> = None;
    let mut buckets: Option<(String, f64, f64)> = None;
    for line in body.lines() {
        if let Some(rest) = line.strip_prefix("# ") {
            let mut w = rest.splitn(3, ' ');
            let (what, name, arg) = (w.next().unwrap(), w.next().unwrap().to_string(), w.next().unwrap_or(""));
            match what {
                "TYPE" => {
                    assert!(["counter", "gauge", "histogram"].contains(&arg), "{line}");
                    assert!(types.insert(name.clone(), arg.to_string()).is_none(), "family declared twice: {line}");
                    family = Some((name, arg.to_string()));
                }
                "UNIT" => assert!(family.as_ref().is_some_and(|(f, _)| *f == name) && name.ends_with(&format!("_{arg}")), "{line}"),
                "HELP" => assert!(family.as_ref().is_some_and(|(f, _)| *f == name) && !arg.is_empty(), "{line}"),
                _ => panic!("unknown line {line}"),
            }
            continue;
        }
        let (name, rest) = line.split_once('{').unwrap_or_else(|| panic!("no labels: {line}"));
        let (labels, value) = rest.rsplit_once("} ").unwrap_or_else(|| panic!("{line}"));
        let value: f64 = value.parse().unwrap_or_else(|_| panic!("value: {line}"));
        let (f, kind) = family.as_ref().unwrap_or_else(|| panic!("a sample before any TYPE: {line}"));
        let suffix = name.strip_prefix(f.as_str()).unwrap_or_else(|| panic!("{name} outside family {f}"));
        let allowed: &[&str] = match kind.as_str() {
            "counter" => &["_total", "_created"],
            "histogram" => &["_bucket", "_created"],
            _ => &[""],
        };
        assert!(allowed.contains(&suffix), "{name} in a {kind}");
        let mut pairs = Vec::new();
        let mut le = None;
        let mut rest = labels;
        while !rest.is_empty() {
            let (k, v) = rest.split_once("=\"").unwrap_or_else(|| panic!("label: {line}"));
            assert!(!k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'), "label name {k}: {line}");
            let mut val = String::new();
            let mut chars = v.char_indices();
            let end = loop {
                match chars.next() {
                    Some((_, '\\')) => match chars.next() {
                        Some((_, 'n')) => val.push('\n'),
                        Some((_, c @ ('\\' | '"'))) => val.push(c),
                        _ => panic!("escape: {line}"),
                    },
                    Some((i, '"')) => break i,
                    Some((_, c)) => val.push(c),
                    None => panic!("unterminated: {line}"),
                }
            };
            rest = v[end + 1..].strip_prefix(',').unwrap_or(&v[end + 1..]);
            if k == "le" {
                le = Some(if val == "+Inf" { f64::INFINITY } else { val.parse::<f64>().unwrap_or_else(|_| panic!("le: {line}")) });
            }
            if k != "cluster_id" {
                pairs.push(format!("{k}=\"{val}\""));
            }
        }
        if suffix == "_bucket" {
            let le = le.unwrap_or_else(|| panic!("a bucket without le: {line}"));
            let series: String = pairs.iter().filter(|p| !p.starts_with("le=")).cloned().collect::<Vec<_>>().join(",");
            if let Some((s, last_le, last_v)) = &buckets
                && *s == series
                && *last_le != f64::INFINITY
            {
                assert!(le > *last_le && value >= *last_v, "buckets not cumulative: {line}");
            } else {
                assert!(buckets.as_ref().is_none_or(|(_, l, _)| *l == f64::INFINITY), "a series ended before +Inf: {line}");
            }
            buckets = Some((series, le, value));
        }
        let key = format!("{name}{{{}}}", pairs.join(","));
        assert!(out.insert(key, value).is_none(), "sample twice: {line}");
    }
    assert!(buckets.is_none_or(|(_, l, _)| l == f64::INFINITY), "the last histogram series has no +Inf");
    out
}

/// Credentials pasted into a snapshot repository or a remote link are never kept in the clear: a
/// node without a sealing key refuses a repository's (pointing at a `roll://` reference or the
/// key) and keeps nothing, and seals a remote's with its own key; a node with one keeps them only
/// sealed, in the cluster state as saved and in the catalog.
#[tokio::test]
async fn pasted_credentials_are_sealed_or_refused() {
    use reqwest::Method;
    let (endpoint, _bucket) = MockBucket::start().await;
    for sealed in [false, true] {
        let e = env_with(|c| {
            c.node_settings.push((search_control::S3_ALLOW_PRIVATE.into(), "true".into()));
            c.unsealed_secrets = false;
            if sealed {
                c.sealer = search_control::Sealer::from_secret("0123456789abcdef0123456789abcdef");
            }
        })
        .await;
        let app = e.post("/v1/search/clusters", json!({ "name": "app" })).await;
        let (ua, pa) = creds(&app);
        let (ul, pl) = creds(&e.post("/v1/search/clusters", json!({ "name": "logs" })).await);
        let repo = json!({ "type": "s3", "settings": {
            "bucket": "backups", "base_path": "seal", "endpoint": endpoint, "path_style_access": true,
            "access_key": "AKIDPASTED", "secret_key": "pasted-secret-key",
        } });
        let (s, v) = e.es(&ua, &pa, Method::PUT, "/_snapshot/backup?verify=false", Some(repo)).await;
        let (_, k) = e.es(&ul, &pl, Method::POST, "/_security/cross_cluster/api_key", Some(json!({ "name": "mine", "access": { "search": [{ "names": ["*"] }] } }))).await;
        let key = k["encoded"].as_str().unwrap_or_else(|| panic!("{k}")).to_string();
        let (sr, vr) = e.call(Method::PUT, "/v1/search/clusters/app/remotes/logs", Some(json!({ "cluster": "logs", "api_key": key }))).await;
        assert_eq!(sr, 200, "{vr}");
        if sealed {
            assert_eq!(s, 200, "{v}");
        } else {
            assert!(s == 400 && v.to_string().contains("roll://"), "{v}");
        }
        let state = e.control.node.get_loaded("app").unwrap().cluster.state().to_json().to_json();
        assert!(!state.contains("pasted-secret-key") && !state.contains("AKIDPASTED"), "sealed={sealed}: a credential in the saved state");
        assert_eq!(state.contains("::roll_sealed::"), sealed);
        let r = e.control.store.remote(app["id"].as_str().unwrap(), "logs").await.unwrap().expect("the link is kept");
        assert!(search_es::seal::is_sealed(&r.credentials) && !r.credentials.contains(&key), "sealed={sealed}");
    }
}

/// The node's memory budgets across clusters: what documents being inverted take
/// (`max_analysis_bytes`) and request bodies in flight (`max_in_flight_bytes`).
#[tokio::test]
async fn requests_are_held_to_the_nodes_budgets() {
    let e = env_with(|c| {
        c.max_analysis_bytes = Some(16 << 20);
        c.max_in_flight_bytes = Some(1_500_000);
    })
    .await;

    // Documents being inverted share the node's memory budget for it (`max_analysis_bytes`):
    // parallel `ngram` documents with grams of up to 1,000 characters get 429
    // `circuit_breaking_exception`, their analysis stopped, instead of growing the buffers without
    // bound; what they left is the budget's until the buffer goes.
    {
        use reqwest::Method;
        let (user, pw) = creds(&e.post("/v1/search/clusters", json!({ "name": "grams" })).await);
        let index = json!({
            "settings": { "index.max_ngram_diff": 50, "analysis": {
                "tokenizer": { "g": { "type": "ngram", "min_gram": 950, "max_gram": 1000 } },
                "analyzer": { "a": { "type": "custom", "tokenizer": "g" } } } },
            "mappings": { "properties": { "body": { "type": "text", "analyzer": "a" } } },
        });
        assert_eq!(e.es(&user, &pw, Method::PUT, "/grams", Some(index)).await.0, 200);
        // About 3 GB of grams each, were they indexed.
        let text: String = (0..60_000u32).map(|i| char::from(b'a' + (i.wrapping_mul(2_654_435_761) >> 27) as u8 % 26)).collect();
        let paths: Vec<String> = (0..4).map(|i| format!("/grams/_doc/{i}")).collect();
        let results = futures_util::future::join_all(paths.iter().map(|p| e.es(&user, &pw, Method::PUT, p, Some(json!({ "body": text }))))).await;
        for (s, v) in &results {
            assert!(*s == 429 && v["error"]["type"] == "circuit_breaking_exception", "{s} {v}");
        }
        let l = e.control.node.get_loaded("grams").unwrap();
        let heap = search_control::meter::engine_figures(&l.cluster).heap_bytes;
        assert!(heap < 64 << 20, "the buffers stayed near the budget: {heap}");
    }

    // Request bodies in flight are charged to the node's budget too (`max_in_flight_bytes`): two
    // clusters each within their own budget get 429 once together they pass the node's.
    {
        use base64::Engine;
        use tokio::io::AsyncWriteExt;
        let (ua, pa) = creds(&e.post("/v1/search/clusters", json!({ "name": "a", "max_body_mb": 1 })).await);
        let (ub, pb) = creds(&e.post("/v1/search/clusters", json!({ "name": "b", "max_body_mb": 1 })).await);
        // a's upload: its headers are in, its 1,000,000 bytes aren't yet.
        let mut held = tokio::net::TcpStream::connect(e.es.trim_start_matches("http://")).await.unwrap();
        let auth = base64::engine::general_purpose::STANDARD.encode(format!("{ua}:{pa}"));
        let head = format!("POST /_bulk HTTP/1.1\r\nhost: x\r\nauthorization: Basic {auth}\r\ncontent-type: application/x-ndjson\r\ncontent-length: 1000000\r\n\r\n");
        held.write_all(head.as_bytes()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while e.control.node.get_loaded("a").is_none_or(|l| l.bytes_in_flight() == 0) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("a's body is reserved");
        let doc = json!({ "pad": "x".repeat(900_000) });
        let (s, v) = e.es(&ub, &pb, reqwest::Method::PUT, "/i/_doc/1", Some(doc.clone())).await;
        assert_eq!(s, 429, "{v}");
        assert!(v.to_string().contains("max_coordinating_and_primary_bytes=1500000"), "names the node's budget: {v}");
        drop(held);
        tokio::time::timeout(Duration::from_secs(10), async {
            while e.control.node.get_loaded("a").is_some_and(|l| l.bytes_in_flight() > 0) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("a's reservation goes with its connection");
        assert_eq!(e.es(&ub, &pb, reqwest::Method::PUT, "/i/_doc/1", Some(doc)).await.0, 201);
    }
}

/// A reset or a delete whose request goes away (the client gives up while the reset waits for a
/// wake to finish) runs to its end on its own: nothing stays locked out, so the branch answers
/// with the copy's data, and once deleted, a cluster made under its name wakes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reset_whose_request_goes_away_leaves_nothing_locked() {
    use reqwest::Method;
    let e = env().await;
    let p = e.post("/v1/search/clusters", json!({"name": "rd"})).await;
    let parent = format!("/v1/search/clusters/{}", p["id"].as_str().unwrap());
    e.post(&format!("{parent}/request"), json!({"method": "PUT", "path": "/seed/_doc/0?refresh=true", "body": {"v": "seed"}})).await;
    let b = e.post(&format!("{parent}/branches"), json!({"name": "pv-rd"})).await;
    let branch = format!("/v1/search/clusters/{}", b["id"].as_str().unwrap());
    let (u, pw) = creds(&b);
    assert!(e.es(&u, &pw, Method::PUT, "/docs/_doc/1?refresh=true", Some(json!({"v": "A"}))).await.0 < 300);
    let copy = e.post(&format!("{branch}/branches"), json!({"name": "pv-rd-copy"})).await;
    assert!(e.es(&u, &pw, Method::PUT, "/docs/_doc/1?refresh=true", Some(json!({"v": "B"}))).await.0 < 300);
    // A wake that takes a while, which the reset's unload waits for; its client gives up first.
    asleep_with_slow_wake(&e, "pv-rd", Duration::from_millis(1500)).await;
    let waking = spawn_get(&e, &u, &pw, "/docs/_doc/1");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let gone = e.http.post(format!("{}{branch}/reset", e.api)).json(&json!({"from": copy["id"]})).timeout(Duration::from_millis(300)).send().await;
    assert!(gone.is_err(), "the client gave up: {gone:?}");
    e.control.set_wake_delay(Duration::ZERO);
    let _ = waking.await;
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    loop {
        let (s, v) = e.es(&u, &pw, Method::GET, "/docs/_doc/1", None).await;
        if s == 200 && v["_source"]["v"] == "A" {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "the reset never completed: {s} {v}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // The reset's own end (its outcome, its figures) may still be running: a 409 until then.
    loop {
        let (s, v) = e.call(Method::DELETE, &branch, None).await;
        if s == 200 {
            break;
        }
        assert!(s == 409 && std::time::Instant::now() < deadline, "{s} {v}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let again = e.post("/v1/search/clusters", json!({"name": "pv-rd"})).await;
    let (u, pw) = creds(&again);
    let (s, v) = e.es(&u, &pw, Method::PUT, "/fresh/_doc/1?refresh=true", Some(json!({"v": 1}))).await;
    assert_eq!(s, 201, "a cluster made under the name wakes: {v}");
}

/// A branch reset to a copy of it (roll previews' restore points) holds what the copy held
/// again, in place: the same id and password, its API key and browser key still work; an index
/// made since is gone, one deleted since is back, and it writes on from there. A cluster outside
/// the branch's line is refused, and a reset runs alone: a second one or a delete meanwhile is a
/// 409.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_branch_resets_to_its_copy() {
    use reqwest::Method;
    let e = env().await;
    let p = e.post("/v1/search/clusters", json!({"name": "rs"})).await;
    let parent = format!("/v1/search/clusters/{}", p["id"].as_str().unwrap());
    e.post(&format!("{parent}/request"), json!({"method": "PUT", "path": "/seed/_doc/0?refresh=true", "body": {"v": "seed"}})).await;
    let b = e.post(&format!("{parent}/branches"), json!({"name": "pv-rs"})).await;
    let id = b["id"].as_str().unwrap().to_string();
    let branch = format!("/v1/search/clusters/{id}");
    let (u, pw) = creds(&b);
    let es = |m: Method, path: &str, body: Option<Value>| {
        let (e, u, pw, path) = (&e, &u, &pw, path.to_string());
        async move { e.es(u, pw, m, &path, body).await }
    };
    for (path, v) in [("/docs/_doc/1?refresh=true", "A"), ("/gone/_doc/1?refresh=true", "kept")] {
        assert!(es(Method::PUT, path, Some(json!({"v": v}))).await.0 < 300, "{path}");
    }
    let (s, key) = es(Method::POST, "/_security/api_key", Some(json!({"name": "k"}))).await;
    assert_eq!(s, 200, "{key}");
    let (s, v) = e.call(Method::PATCH, &branch, Some(json!({"cors": {"allow_origin": ["https://pv.test"]}}))).await;
    assert_eq!(s, 200, "{v}");
    let site = e.post(&format!("{branch}/browser-keys"), json!({"name": "site", "indices": ["docs"]})).await;
    let copy = e.post(&format!("{branch}/branches"), json!({"name": "pv-rs-copy"})).await;
    // After the copy.
    assert!(es(Method::PUT, "/docs/_doc/1?refresh=true", Some(json!({"v": "B"}))).await.0 < 300);
    assert_eq!(es(Method::DELETE, "/gone", None).await.0, 200);
    assert!(es(Method::PUT, "/later/_doc/1?refresh=true", Some(json!({"v": "B"}))).await.0 < 300);
    // Only from a copy of the branch made without `at`.
    let other = e.post("/v1/search/clusters", json!({"name": "rs-other"})).await;
    for from in [json!("rs"), other["id"].clone(), json!(id)] {
        let (s, v) = e.call(Method::POST, &format!("{branch}/reset"), Some(json!({"from": from}))).await;
        assert_eq!(s, 400, "{from}: {v}");
    }
    let r = e.post(&format!("{branch}/reset"), json!({"from": copy["id"]})).await;
    assert_eq!((&r["id"], &r["reset"]), (&json!(id), &json!("applied")), "{r}");
    let (s, v) = es(Method::GET, "/docs/_doc/1", None).await;
    assert_eq!((s, &v["_source"]["v"]), (200, &json!("A")), "{v}");
    let (s, v) = es(Method::GET, "/gone/_doc/1", None).await;
    assert_eq!((s, &v["_source"]["v"]), (200, &json!("kept")), "deleted after the copy, back: {v}");
    assert_eq!(es(Method::GET, "/later", None).await.0, 404, "made after the copy");
    let with_key = e.http.get(format!("{}/docs/_doc/1", e.es)).header("authorization", format!("ApiKey {}", key["encoded"].as_str().unwrap())).send().await.unwrap();
    assert_eq!(with_key.status().as_u16(), 200, "the branch's API key");
    let browser = e.http.post(format!("{}/docs/_search", e.es)).header("origin", "https://pv.test").header("authorization", format!("ApiKey {}", site["api_key"].as_str().unwrap())).json(&json!({})).send().await.unwrap();
    assert_eq!(browser.status().as_u16(), 200, "the branch's browser key");
    // It writes on from the copy; the copy and the parent are as they were.
    assert!(es(Method::PUT, "/docs/_doc/2?refresh=true", Some(json!({"v": "C"}))).await.0 < 300);
    assert_eq!(es(Method::GET, "/docs/_count", None).await.1["count"], 2);
    let (cu, cp) = creds(&copy);
    assert_eq!(e.es(&cu, &cp, Method::GET, "/docs/_count", None).await.1["count"], 1);
    let (pu, ppw) = creds(&p);
    assert_eq!(e.es(&pu, &ppw, Method::GET, "/_cat/indices?h=index&format=json", None).await.1, json!([{"index": "seed"}]));
    // One operation at a time: while a reset runs (its load held up), a second reset and a
    // delete answer 409; once it's done, the delete goes through.
    e.control.set_wake_delay(Duration::from_millis(800));
    let reset = format!("{branch}/reset");
    let first = {
        let req = e.http.post(format!("{}{reset}", e.api)).json(&json!({"from": copy["id"]}));
        tokio::spawn(async move { req.send().await.unwrap().status().as_u16() })
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (s, v) = e.call(Method::POST, &reset, Some(json!({"from": copy["id"]}))).await;
    assert_eq!(s, 409, "a second reset: {v}");
    let (s, v) = e.call(Method::DELETE, &branch, None).await;
    assert_eq!(s, 409, "a delete: {v}");
    assert_eq!(first.await.unwrap(), 200);
    e.control.set_wake_delay(Duration::ZERO);
    // The copy is a fixed point: the second reset puts back what the first did.
    assert_eq!(es(Method::GET, "/docs/_count", None).await.1["count"], 1);
    let (s, v) = e.call(Method::DELETE, &branch, None).await;
    assert_eq!(s, 200, "{v}");
}

/// The next whole second (Unix), once the clock is past it: what was written before is at or
/// before it, what is written from now on after it.
async fn next_second() -> i64 {
    let t = search_control::control::now() + 1;
    while search_control::meter::now_ms() <= t * 1000 + 5 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    t
}

/// A cluster put back to a moment in place (the review's gap 3): a bad `_delete_by_query` is
/// undone under the cluster's own name, URL and password, a key made since keeps working, the
/// reset is undone from the copy it kept, and that copy goes on its own once it expires.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cluster_restores_to_a_moment_in_place() {
    use reqwest::Method;
    let e = env().await;
    let c = e.post("/v1/search/clusters", json!({"name": "prod"})).await;
    let id = c["id"].as_str().unwrap().to_string();
    let path = format!("/v1/search/clusters/{id}");
    let (u, pw) = creds(&c);
    let es = |m: Method, p: &str, body: Option<Value>| {
        let (e, u, pw, p) = (&e, &u, &pw, p.to_string());
        async move { e.es(u, pw, m, &p, body).await }
    };
    for i in 1..=3 {
        assert!(es(Method::PUT, &format!("/docs/_doc/{i}?refresh=true"), Some(json!({"n": i}))).await.0 < 300);
    }
    let t = next_second().await;
    let (s, v) = es(Method::POST, "/docs/_delete_by_query?refresh=true", Some(json!({"query": {"match_all": {}}}))).await;
    assert_eq!((s, &v["deleted"]), (200, &json!(3)), "{v}");
    let (s, key) = es(Method::POST, "/_security/api_key", Some(json!({"name": "after"}))).await;
    assert_eq!(s, 200, "{key}");
    let r = e.post(&format!("{path}/reset"), json!({"at": t})).await;
    assert_eq!((&r["id"], &r["name"], &r["reset"]), (&json!(id), &json!("prod"), &json!("applied")), "{r}");
    let undo = r["undo"]["id"].as_str().unwrap().to_string();
    assert!(r["undo"]["name"].as_str().unwrap().starts_with("prod-undo-"), "{r}");
    // The same endpoint and password, the documents back, and the key made after `at` works.
    assert_eq!(es(Method::GET, "/docs/_count", None).await.1["count"], 3);
    let with_key = e.http.get(format!("{}/docs/_count", e.es)).header("authorization", format!("ApiKey {}", key["encoded"].as_str().unwrap())).send().await.unwrap();
    assert_eq!(with_key.status().as_u16(), 200, "a key made after the moment");
    // Undone: back to what it held before the reset.
    let r = e.post(&format!("{path}/reset"), json!({"from": undo})).await;
    assert_eq!(r["reset"], "applied", "{r}");
    assert_eq!(es(Method::GET, "/docs/_count", None).await.1["count"], 0);
    // The undo copy lives for the cluster's window, then goes on its own.
    let kept = e.get(&format!("/v1/search/clusters/{undo}")).await;
    let expires = kept["expires_at"].as_i64().unwrap();
    assert!(expires >= t + 86_400 - 5, "{kept}");
    assert_eq!(e.control.delete_expired(expires).await.unwrap(), 1);
    assert_eq!(e.call(Method::GET, &format!("/v1/search/clusters/{undo}"), None).await.0, 404);
    // Restored, it's kept: a restore is a deliberate keep.
    let back = e.post(&format!("/v1/search/clusters/{undo}/restore"), json!({})).await;
    assert_eq!(back["expires_at"], Value::Null, "{back}");
    assert_eq!(e.control.delete_expired(expires).await.unwrap(), 0);
    // The window is the cluster's own: none leaves no moment to go back to; past the node's
    // maximum is refused.
    let (s, v) = e.call(Method::PATCH, &path, Some(json!({"history_s": 0}))).await;
    assert_eq!((s, &v["history_window_s"]), (200, &json!(0)), "{v}");
    let (s, v) = e.call(Method::POST, &format!("{path}/reset"), Some(json!({"at": t}))).await;
    assert_eq!(s, 400, "{v}");
    let (s, v) = e.call(Method::PATCH, &path, Some(json!({"history_s": 30 * 86_400}))).await;
    assert_eq!(s, 400, "{v}");
    // Raised again, the window keeps history from now on: what none kept before stays gone, so
    // `t` is refused (naming the earliest moment), never reset to an empty cluster.
    let (s, v) = e.call(Method::PATCH, &path, Some(json!({"history_s": 86_400}))).await;
    assert!(s == 200 && v["restorable_from"].as_i64().unwrap() > t, "{v}");
    let (s, v) = e.call(Method::POST, &format!("{path}/reset"), Some(json!({"at": t}))).await;
    assert!(s == 400 && v["error"].as_str().unwrap().contains("earliest moment"), "{s} {v}");
    assert_eq!(es(Method::GET, "/docs/_count", None).await.1["count"], 0);
}

/// What a crashed reset to a moment left is swept once its mark is an hour old: its point-in-time
/// copy (#1559's `reset_<id>` too) and an undo copy made before its row, and the mark is cleared.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_a_crashed_reset_left_is_swept() {
    use reqwest::Method;
    let e = env_with(|c| c.purge_interval = Some(Duration::from_millis(200))).await;
    let mut left = Vec::new();
    for (name, legacy) in [("lg", true), ("lh", false)] {
        let c = e.post("/v1/search/clusters", json!({"name": name})).await;
        let id = c["id"].as_str().unwrap().to_string();
        let (u, pw) = creds(&c);
        assert!(e.es(&u, &pw, Method::PUT, "/a/_doc/1?refresh=true", Some(json!({"v": 1}))).await.0 < 300);
        e.control.unload(name).await.unwrap();
        // #1559 marked in seconds and named the copy `reset_<id>`; now ms, `reset_<id>_<ms>`.
        let started = (search_control::control::now() - 7200) * if legacy { 1 } else { 1000 };
        let copy = if legacy { format!("reset_{id}") } else { format!("reset_{id}_{started}") };
        let undo = format!("{name}-undo-zzzzz");
        for made in [&copy, &undo] {
            e.control.data.branch(name, made, None).await.unwrap();
        }
        e.control.store.set_reset_marker(&id, started, &undo).await.unwrap();
        left.push((id, copy, undo));
    }
    for _ in 0..100 {
        let mut gone = true;
        for (id, copy, undo) in &left {
            gone &= e.control.store.reset_marker(id).await.unwrap().is_none() && !e.control.data.cluster_exists(copy).await.unwrap() && !e.control.data.cluster_exists(undo).await.unwrap();
        }
        if gone {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("not all of a crashed reset's leftovers were swept");
}

/// With no purge sweep at all, a crashed reset of a cluster is cleaned by its owner as the
/// cluster loads, once its mark is an hour old; a younger one (a reset that may still be running
/// on a node that lost the lease) is left alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_owner_cleans_a_crashed_reset_as_it_loads() {
    use reqwest::Method;
    let e = env_with(|c| c.purge_interval = None).await;
    let c = e.post("/v1/search/clusters", json!({"name": "ol"})).await;
    let id = c["id"].as_str().unwrap().to_string();
    let (u, pw) = creds(&c);
    assert!(e.es(&u, &pw, Method::PUT, "/a/_doc/1?refresh=true", Some(json!({"v": 1}))).await.0 < 300);
    let left = async |age_ms: i64| {
        e.control.unload("ol").await.unwrap();
        let started = search_control::meter::now_ms() - age_ms;
        let copy = format!("reset_{id}_{started}");
        for made in [copy.as_str(), "ol-undo-zzzzz"] {
            e.control.data.branch("ol", made, None).await.unwrap();
        }
        e.control.store.set_reset_marker(&id, started, "ol-undo-zzzzz").await.unwrap();
        assert!(e.es(&u, &pw, Method::GET, "/a/_count", None).await.0 < 300);
        copy
    };
    // A minute old: left for later.
    let copy = left(60_000).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(e.control.store.reset_marker(&id).await.unwrap().is_some() && e.control.data.cluster_exists(&copy).await.unwrap());
    e.control.data.delete_cluster(&copy).await.unwrap();
    e.control.data.delete_cluster("ol-undo-zzzzz").await.unwrap();
    // Two hours old: gone with the next load.
    let copy = left(7_200_000).await;
    for _ in 0..100 {
        let seen = (e.control.store.reset_marker(&id).await.unwrap(), e.control.data.cluster_exists(&copy).await.unwrap(), e.control.data.cluster_exists("ol-undo-zzzzz").await.unwrap());
        if seen == (None, false, false) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the owner didn't clean a crashed reset as it loaded");
}

/// A reset puts a copy's data in the cluster, so the copy's IP allowlist decides the request too,
/// and a copy with a list of its own needs admin on it (#1539's rule for branches).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reset_from_a_copy_is_decided_by_the_copys_allowlist() {
    const OFFICE: &str = "203.0.113.7";
    const ELSEWHERE: &str = "198.51.100.9";
    let e = env().await;
    let c = e.post("/v1/search/clusters", json!({"name": "rsa"})).await;
    let id = c["id"].as_str().unwrap().to_string();
    e.post(&format!("/v1/search/clusters/{id}/request"), json!({"method": "PUT", "path": "/d/_doc/1?refresh=true", "body": {"v": 1}})).await;
    let copy = e.post(&format!("/v1/search/clusters/{id}/branches"), json!({"name": "rsa-copy", "ip_allowlist": ["203.0.113.0/24"]})).await;
    let copy_id = copy["id"].as_str().unwrap().to_string();
    let reset = |from: &str, grant: Option<String>| {
        let mut req = e.http.post(format!("{}/v1/search/clusters/{id}/reset", e.api)).header("x-test-from", from).json(&json!({"from": copy_id}));
        if let Some(g) = grant {
            req = req.header("x-test-grant", g);
        }
        async move {
            let r = req.send().await.unwrap();
            (r.status().as_u16(), r.text().await.unwrap())
        }
    };
    // From outside the copy's list: refused as a read of the copy would be.
    let (s, v) = reset(ELSEWHERE, None).await;
    assert!(s == 403 && v.contains("Forbidden due to traffic filtering"), "{s} {v}");
    // From inside, a token that may delete the cluster and write the copy but not change the
    // copy's settings: its list is narrower, so no.
    let token = json!([{ "product": "search", "resources": [{ "id": id }, { "id": copy_id }], "actions": { "read": "allow", "write": "allow", "delete": "allow" } }]).to_string();
    let (s, v) = reset(OFFICE, Some(token)).await;
    assert!(s == 403 && v.contains("needs admin on rsa-copy"), "{s} {v}");
    // The operator, from inside: done.
    let (s, v) = reset(OFFICE, None).await;
    assert_eq!(s, 200, "{v}");
    // rolld's own call in process is roll's, which no list filters. The operator's token over
    // HTTP is a caller like any other, from loopback too (a same-host proxy makes everyone look
    // local): the list asks it, and its refusal is recorded with that address.
    let r = e.http.post(format!("{}/v1/search/clusters/{id}/reset", e.api)).header("x-test-roll", "1").json(&json!({"from": copy_id})).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 200, "{}", r.text().await.unwrap());
    let r = e.http.post(format!("{}/v1/search/clusters/{id}/reset", e.api)).header("x-test-from", "127.0.0.1").header("x-test-operator", "1").json(&json!({"from": copy_id})).send().await.unwrap();
    let (s, v) = (r.status().as_u16(), r.text().await.unwrap());
    assert!(s == 403 && v.contains("Forbidden due to traffic filtering: 127.0.0.1"), "{s} {v}");
    let all = audit_entries(&e, "rsa", "?actor=operator&size=1000").await;
    let refused = all.iter().map(|x| &x["entry"]).find(|en| en["event.action"] == "cluster.reset" && en["origin.address"] == "127.0.0.1").unwrap_or_else(|| panic!("no reset from 127.0.0.1 in {all:?}"));
    assert_eq!((&refused["event.outcome"], &refused["http.response.status_code"]), (&json!("failure"), &json!(403)), "{refused}");
}

/// Every new cluster gets a daily snapshot policy on the default repository (an ordinary one:
/// read and run through `_slm`), unless made with `backups: false`; what its snapshots keep
/// beyond its own data is billed as storage.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_cluster_backs_up_daily_and_its_backups_are_billed() {
    use reqwest::Method;
    let e = env_with(|c| c.default_backup_days = 14).await;
    let c = e.post("/v1/search/clusters", json!({"name": "bk"})).await;
    let id = c["id"].as_str().unwrap().to_string();
    let (u, pw) = creds(&c);
    let (s, v) = e.es(&u, &pw, Method::GET, "/_slm/policy/cloud-snapshot-policy", None).await;
    assert_eq!(s, 200, "{v}");
    let p = &v["cloud-snapshot-policy"]["policy"];
    assert_eq!((&p["repository"], &p["retention"]["expire_after"]), (&json!("found-snapshots"), &json!("14d")), "{v}");
    let none = e.post("/v1/search/clusters", json!({"name": "bk-none", "backups": false})).await;
    let (nu, np) = creds(&none);
    assert_eq!(e.es(&nu, &np, Method::GET, "/_slm/policy", None).await.1, json!({}));
    let os = e.post("/v1/search/clusters", json!({"name": "bk-os", "flavor": "opensearch"})).await;
    let (ou, op) = creds(&os);
    let (s, v) = e.es(&ou, &op, Method::GET, "/_plugins/_sm/policies/cloud-snapshot-policy", None).await;
    assert_eq!((s, &v["sm_policy"]["snapshot_config"]["repository"]), (200, &json!("found-snapshots")), "{v}");
    // A snapshot of an index that is then deleted keeps its segments: billed with the cluster.
    assert!(e.es(&u, &pw, Method::PUT, "/docs/_doc/1?refresh=true", Some(json!({"v": "x".repeat(4096)}))).await.0 < 300);
    assert_eq!(e.es(&u, &pw, Method::POST, "/docs/_flush", None).await.0, 200);
    let (s, run) = e.es(&u, &pw, Method::PUT, "/_slm/policy/cloud-snapshot-policy/_execute", None).await;
    assert_eq!(s, 200, "{run}");
    let snap = format!("/_snapshot/found-snapshots/{}", run["snapshot_name"].as_str().unwrap());
    let mut state = Value::Null;
    for _ in 0..200 {
        state = e.es(&u, &pw, Method::GET, &snap, None).await.1["snapshots"][0]["state"].clone();
        if state == "SUCCESS" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(state, "SUCCESS");
    assert_eq!(e.es(&u, &pw, Method::DELETE, "/docs", None).await.0, 200);
    e.control.refresh_stats(&id, search_control::meter::now_ms()).await.unwrap();
    let shown = e.get(&format!("/v1/search/clusters/{id}")).await;
    assert!(shown["stored_bytes"] == 0 && shown["kept_bytes"].as_i64().unwrap() > 0, "{shown}");
}

#[tokio::test]
async fn branches() {
    let e = env().await;
    let c = e.post("/v1/search/clusters", json!({"name": "shop", "max_in_flight": 16, "reindex_whitelist": ["es.example.com:443"]})).await;
    let id = c["id"].as_str().unwrap().to_string();
    let (user, pw) = creds(&c);
    // A branch of a cluster that was never written to is empty.
    let empty = e.post(&format!("/v1/search/clusters/{id}/branches"), json!({"name": "shop-empty"})).await;
    let (u0, p0) = creds(&empty);
    assert_eq!(index_names(&e.es(&u0, &p0, reqwest::Method::GET, "/_mapping", None).await.1), Vec::<String>::new());

    assert_eq!(e.es(&user, &pw, reqwest::Method::PUT, "/orders", Some(json!({}))).await.0, 200);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let t1 = search_control::control::now();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(e.es(&user, &pw, reqwest::Method::PUT, "/later", Some(json!({}))).await.0, 200);

    // Branch now: both indices, its own credentials and settings from the parent.
    let b = e.post(&format!("/v1/search/clusters/{id}/branches"), json!({"name": "shop-dev"})).await;
    assert_eq!(b["parent_id"], id.as_str());
    assert_eq!(b["parent_name"], "shop");
    assert_eq!(b["max_in_flight"], 16);
    // Not the parent's remotes: a branch whitelists its own.
    assert_eq!((c["reindex_whitelist"].clone(), b["reindex_whitelist"].clone()), (json!(["es.example.com:443"]), json!([])));
    let (bu, bp) = creds(&b);
    assert_ne!(bp, pw);
    // Figures of a branch that never loaded come from its stored state.
    e.control.sample().await.unwrap();
    assert_eq!(e.get("/v1/search/clusters/shop-dev").await["indices"], 2);
    let (s, v) = e.es(&bu, &bp, reqwest::Method::GET, "/_mapping", None).await;
    assert_eq!((s, index_names(&v)), (200, vec!["later".to_string(), "orders".to_string()]));
    let (_, root) = e.es(&bu, &bp, reqwest::Method::GET, "/", None).await;
    assert_eq!(root["cluster_name"], "shop-dev");
    // The parent's password doesn't open the branch.
    assert_eq!(e.es(&bu, &pw, reqwest::Method::GET, "/", None).await.0, 401);
    // Changes stay on their side.
    assert_eq!(e.es(&bu, &bp, reqwest::Method::PUT, "/branch-only", Some(json!({}))).await.0, 200);
    assert_eq!(e.es(&user, &pw, reqwest::Method::DELETE, "/orders", None).await.0, 200);
    let (_, v) = e.es(&user, &pw, reqwest::Method::GET, "/_mapping", None).await;
    assert_eq!(index_names(&v), ["later"]);
    let (_, v) = e.es(&bu, &bp, reqwest::Method::GET, "/_mapping", None).await;
    assert_eq!(index_names(&v), ["branch-only", "later", "orders"]);

    // Point in time: as of t1, before `later` existed.
    let pit = e.post("/v1/search/clusters", json!({"name": "shop-t1", "parent": "shop", "at": t1})).await;
    assert_eq!(pit["parent_at"], t1);
    let (pu, pp) = creds(&pit);
    let (s, v) = e.es(&pu, &pp, reqwest::Method::GET, "/_mapping", None).await;
    assert_eq!((s, index_names(&v)), (200, vec!["orders".to_string()]));

    // Out of the window, or in the future.
    let (s, v) = e.call(reqwest::Method::POST, &format!("/v1/search/clusters/{id}/branches"), Some(json!({"name": "old", "at": 1}))).await;
    assert_eq!(s, 400, "{v}");
    let (s, _) = e.call(reqwest::Method::POST, &format!("/v1/search/clusters/{id}/branches"), Some(json!({"name": "future", "at": t1 + 3600}))).await;
    assert_eq!(s, 400);
    let (s, _) = e.call(reqwest::Method::POST, &format!("/v1/search/clusters/{id}/branches"), Some(json!({"name": "shop-dev"}))).await;
    assert_eq!(s, 409);

    let shown = e.get(&format!("/v1/search/clusters/{id}")).await;
    let names: Vec<&str> = shown["branches"].as_array().unwrap().iter().map(|b| b["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["shop-empty", "shop-dev", "shop-t1"]);
    assert_eq!(e.get(&format!("/v1/search/clusters/{id}/branches")).await.as_array().unwrap().len(), 3);

    // Deleting the parent leaves branches working (after a wake from storage).
    let (s, _) = e.call(reqwest::Method::DELETE, &format!("/v1/search/clusters/{id}"), None).await;
    assert_eq!(s, 200);
    assert!(e.post("/v1/search/clusters/shop-dev/unload", json!({})).await["unloaded"].as_bool().unwrap());
    let (s, v) = e.es(&bu, &bp, reqwest::Method::GET, "/_mapping", None).await;
    assert_eq!((s, index_names(&v)), (200, vec!["branch-only".to_string(), "later".to_string(), "orders".to_string()]));
    let shown = e.get("/v1/search/clusters/shop-dev").await;
    assert_eq!(shown["parent_name"], Value::Null);
}

#[tokio::test]
async fn opensearch_flavor_and_cluster_hook_shape() {
    let e = env().await;
    // What `search-yaml run --cluster-hook` sends and reads.
    let c = e.post("/v1/search/clusters", json!({"name": "yaml-1-w1-1", "flavor": "opensearch", "destructive_requires_name": false})).await;
    for k in ["url", "username", "password", "id"] {
        assert!(c[k].is_string(), "{k}: {c}");
    }
    let (user, pw) = creds(&c);
    let (s, root) = e.es(&user, &pw, reqwest::Method::GET, "/", None).await;
    assert_eq!(s, 200);
    assert_eq!(root["version"]["distribution"], "opensearch");
    assert_eq!(root["version"]["number"], "3.9.0");

    // Switching the flavor applies on the next wake (the control plane unloads the cluster).
    let (s, v) = e.call(reqwest::Method::PATCH, "/v1/search/clusters/yaml-1-w1-1", Some(json!({"flavor": "elasticsearch"}))).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["flavor"], "elasticsearch");
    let (_, root) = e.es(&user, &pw, reqwest::Method::GET, "/", None).await;
    assert_eq!(root["version"]["number"], "9.5.5");
    assert!(root["version"].get("distribution").is_none());

    // DELETE <hook>/<id>.
    let (s, _) = e.call(reqwest::Method::DELETE, &format!("/v1/search/clusters/{}", c["id"].as_str().unwrap()), None).await;
    assert_eq!(s, 200);
    assert!(e.get("/v1/search/clusters").await.as_array().unwrap().is_empty());
}

#[tokio::test]
async fn idle_clusters_unload_and_meter_exactly() {
    let e = env_with(|c| c.idle_unload = Duration::from_millis(200)).await;
    let c = e.post("/v1/search/clusters", json!({"name": "sleepy", "idle_timeout_s": 1})).await;
    let (user, pw) = creds(&c);
    assert_eq!(e.es(&user, &pw, reqwest::Method::PUT, "/i", Some(json!({}))).await.0, 200);
    assert_eq!(e.control.node.loaded(), ["sleepy"]);
    tokio::time::timeout(Duration::from_secs(10), async {
        while !e.control.node.loaded().is_empty() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the idle cluster unloads");
    // The unload accounted its loaded time; asleep, nothing more accrues.
    e.control.sample().await.unwrap();
    let u = e.get("/v1/search/clusters/sleepy/usage").await;
    let secs = u["loaded_seconds"].as_i64().unwrap();
    assert!((1..=5).contains(&secs), "{u}");
    let shown = e.get("/v1/search/clusters/sleepy").await;
    assert_eq!(shown["status"]["state"], "asleep");
    assert_eq!(shown["indices"], 1, "figures refreshed after the unload: {shown}");
    e.control.sample().await.unwrap();
    assert_eq!(e.get("/v1/search/clusters/sleepy/usage").await["loaded_seconds"].as_i64().unwrap(), secs);
    // Wakes on the next request.
    let (s, v) = e.es(&user, &pw, reqwest::Method::GET, "/i", None).await;
    assert_eq!(s, 200, "{v}");
}

/// Cost follows use: a request is billed by the CPU it took, a person's usage sums their clusters,
/// and a cluster at its spend cap answers 429 to its clients until the cap goes up.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cost_follows_use() {
    let e = env().await;
    let mut creds_of = Vec::new();
    for name in ["cheap", "heavy"] {
        let c = e.post("/v1/search/clusters", json!({ "name": name })).await;
        let (user, pw) = creds(&c);
        for i in 0..10 {
            let (s, v) = e.es(&user, &pw, reqwest::Method::PUT, &format!("/docs/_doc/{i}?refresh=true"), Some(json!({ "n": i }))).await;
            assert_eq!(s, 201, "{v}");
        }
        creds_of.push((user, pw, c["id"].as_str().unwrap().to_string()));
    }
    let [(cu, cp, cheap), (hu, hp, heavy)] = <[_; 2]>::try_from(creds_of).unwrap();
    assert_eq!(e.es(&cu, &cp, reqwest::Method::GET, "/docs/_count", None).await.0, 200);
    // Half a million script iterations for each of ten documents.
    let script = "long s = 0; for (int i = 0; i < 500000; ++i) { s += i; } return s > 0;";
    let (s, v) = e.es(&hu, &hp, reqwest::Method::POST, "/docs/_search", Some(json!({ "query": { "bool": { "filter": { "script": { "script": { "source": script } } } } } }))).await;
    assert_eq!((s, v["hits"]["total"]["value"].as_i64()), (200, Some(10)), "{v}");
    e.control.sample().await.unwrap();
    let (c, h) = (e.get(&format!("/v1/search/clusters/{cheap}/usage?days=1")).await, e.get(&format!("/v1/search/clusters/{heavy}/usage?days=1")).await);
    let cpu = |u: &Value| u["request_cpu_seconds"].as_f64().unwrap();
    assert!(cpu(&c) > 0.0 && cpu(&h) > cpu(&c) * 2.0 && cpu(&h) - cpu(&c) > 0.02, "cheap {c}\nheavy {h}");
    assert!(h["cost"]["request_cpu_usd"].as_f64().unwrap() > c["cost"]["request_cpu_usd"].as_f64().unwrap());

    // Across clusters: the sums of both, each with its own.
    let all = e.get("/v1/search/usage?days=1").await;
    let rows = all["clusters"].as_array().unwrap();
    assert_eq!(rows.iter().map(|r| r["name"].as_str().unwrap()).collect::<Vec<_>>(), ["cheap", "heavy"]);
    assert_eq!(all["total"]["requests"].as_i64(), Some(c["requests"].as_i64().unwrap() + h["requests"].as_i64().unwrap()));
    let sum = c["cost"]["total_usd"].as_f64().unwrap() + h["cost"]["total_usd"].as_f64().unwrap();
    assert!((all["total"]["cost_usd"].as_f64().unwrap() - sum).abs() < 1e-12, "{all}");
    // A scoped token's answer has no sums: the gate narrows its rows after them.
    let grant = json!([{ "product": "search", "resources": [{ "id": cheap }], "actions": { "read": "allow" } }]).to_string();
    let r = e.http.get(format!("{}/v1/search/usage?days=1", e.api)).header("x-test-grant", grant).send().await.unwrap();
    let narrowed: Value = r.json().await.unwrap();
    assert!(narrowed["total"].is_null(), "{narrowed}");

 // An app's own API key, from before the cap.
    let (s, k) = e.es(&hu, &hp, reqwest::Method::POST, "/_security/api_key", Some(json!({ "name": "app" }))).await;
    assert_eq!(s, 200, "{k}");
    let key = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, format!("{}@heavy:{}", k["id"].as_str().unwrap(), k["api_key"].as_str().unwrap()));
    let with_key = async |k: &str| e.http.get(format!("{}/", e.es)).header("authorization", format!("ApiKey {k}")).send().await.unwrap().status().as_u16();
    // A cap just above this month so far: the next metering pass after more work reaches it.
    let month = e.get(&format!("/v1/search/clusters/{heavy}/usage")).await["month_usd"].as_f64().unwrap();
    let (s, v) = e.call(reqwest::Method::PATCH, &format!("/v1/search/clusters/{heavy}"), Some(json!({ "spend_cap_usd": month * (1.0 + 1e-9) }))).await;
    assert_eq!((s, &v["spend_capped_at"]), (200, &Value::Null), "{v}");
    assert_eq!(e.es(&hu, &hp, reqwest::Method::GET, "/docs/_count", None).await.0, 200);
    e.control.sample().await.unwrap();
    let shown = e.get(&format!("/v1/search/clusters/{heavy}")).await;
    assert!(shown["spend_capped_at"].is_i64(), "{shown}");
    // The pass unloaded it; writes and searches answer 429 with why, without waking it.
    assert!(e.control.node.get_loaded("heavy").is_none());
    let (s, v) = e.es(&hu, &hp, reqwest::Method::PUT, "/docs/_doc/new", Some(json!({ "n": 1 }))).await;
    assert_eq!(s, 429, "{v}");
    assert!(v["error"]["reason"].as_str().unwrap().contains("spend cap"), "{v}");
    assert_eq!(e.es(&hu, &hp, reqwest::Method::POST, "/docs/_search", Some(json!({}))).await.0, 429);
    assert!(e.control.node.get_loaded("heavy").is_none());
    // Someone without its secret learns nothing: the answer of a cluster that doesn't exist. Its
    // own key is told why, while it sleeps.
    let (s, v) = e.es("nobody@heavy", "wrong", reqwest::Method::GET, "/", None).await;
    assert_eq!(s, 401, "{v}");
    assert!(!v.to_string().contains("spend") && !v.to_string().contains(&heavy), "{v}");
    let wrong = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, format!("{}@heavy:nope", k["id"].as_str().unwrap()));
    assert_eq!((with_key(&key).await, with_key(&wrong).await), (429, 401));
    assert_eq!(e.control.node.capped_keys_held(), 1);
    assert!(e.control.node.get_loaded("heavy").is_none());
    // The console and the control plane's writes are refused alike; its reads still answer.
    let r = e.post(&format!("/v1/search/clusters/{heavy}/request"), json!({ "method": "GET", "path": "/docs/_search" })).await;
    assert_eq!(r["status"], 429, "the console is held to it too: {r}");
    // A GET that runs a script is work too.
    let src = "long s = 0; for (int i = 0; i < 1000; ++i) { s += i; } return s;";
    let r = e.post(&format!("/v1/search/clusters/{heavy}/request"), json!({ "method": "GET", "path": "/_scripts/painless/_execute", "body": { "script": { "source": src } } })).await;
    assert_eq!(r["status"], 429, "{r}");
    assert!(e.control.node.get_loaded("heavy").is_none(), "nothing billable woke it");
    assert_eq!(e.get(&format!("/v1/search/clusters/{heavy}/indices")).await.as_array().unwrap().len(), 1);
    // The other cluster is untouched.
    assert_eq!(e.es(&cu, &cp, reqwest::Method::PUT, "/docs/_doc/new", Some(json!({ "n": 1 }))).await.0, 201);

    // Raising the cap opens it at once.
    let (s, v) = e.call(reqwest::Method::PATCH, &format!("/v1/search/clusters/{heavy}"), Some(json!({ "spend_cap_usd": 1000.0 }))).await;
    assert_eq!((s, &v["spend_capped_at"]), (200, &Value::Null), "{v}");
    let (s, v) = e.es(&hu, &hp, reqwest::Method::PUT, "/docs/_doc/new", Some(json!({ "n": 1 }))).await;
    assert_eq!(s, 201, "{v}");
    e.control.sample().await.unwrap();
    assert!(e.get(&format!("/v1/search/clusters/{heavy}")).await["spend_capped_at"].is_null());

    // A deleted cluster's month still counts.
    let before = e.get("/v1/search/usage").await["total"]["month_usd"].as_f64().unwrap();
    assert_eq!(e.call(reqwest::Method::DELETE, &format!("/v1/search/clusters/{cheap}"), None).await.0, 200);
    let after = e.get("/v1/search/usage").await;
    assert!(after["total"]["month_usd"].as_f64().unwrap() >= before, "{before} {after}");
    assert!(after["clusters"].as_array().unwrap().iter().any(|r| r["cluster_id"] == cheap.as_str() && r["deleted_at"].is_i64()), "{after}");

    // The keys a capped cluster's node keeps go when it loads, and when it's deleted.
    assert_eq!(e.control.node.capped_keys_held(), 0, "loading it again dropped them");
    let (s, v) = e.call(reqwest::Method::PATCH, &format!("/v1/search/clusters/{heavy}"), Some(json!({ "spend_cap_usd": 1e-12 }))).await;
    assert!(s == 200 && v["spend_capped_at"].is_i64(), "{s} {v}");
    assert_eq!(e.control.node.capped_keys_held(), 1);
    assert_eq!(e.call(reqwest::Method::DELETE, &format!("/v1/search/clusters/{heavy}"), None).await.0, 200);
    assert_eq!(e.control.node.capped_keys_held(), 0);
    assert_eq!(with_key(&key).await, 401);
}

/// Work a request sends to the background (`wait_for_completion=false`) is charged like the same
/// work in the foreground.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_work_is_charged() {
    let e = env().await;
    let mut ids = Vec::new();
    for name in ["fg", "bg"] {
        let c = e.post("/v1/search/clusters", json!({ "name": name })).await;
        let (user, pw) = creds(&c);
        for i in 0..20 {
            assert_eq!(e.es(&user, &pw, reqwest::Method::PUT, &format!("/docs/_doc/{i}?refresh=true"), Some(json!({ "n": i }))).await.0, 201);
        }
        ids.push((user, pw, c["id"].as_str().unwrap().to_string()));
    }
    e.control.sample().await.unwrap();
    let cpu = async |id: &str| e.get(&format!("/v1/search/clusters/{id}/usage?days=1")).await["request_cpu_seconds"].as_f64().unwrap();
    let before = (cpu(&ids[0].2).await, cpu(&ids[1].2).await);
    let script = json!({ "script": { "source": "long s = 0; for (int i = 0; i < 500000; ++i) { s += i; } ctx._source.s = s;" } });
    let (fu, fp, _) = &ids[0];
    let (s, v) = e.es(fu, fp, reqwest::Method::POST, "/docs/_update_by_query", Some(script.clone())).await;
    assert_eq!((s, v["updated"].as_i64()), (200, Some(20)), "{v}");
    let (bu, bp, _) = &ids[1];
    let (s, v) = e.es(bu, bp, reqwest::Method::POST, "/docs/_update_by_query?wait_for_completion=false", Some(script)).await;
    assert_eq!(s, 200, "{v}");
    let task = v["task"].as_str().unwrap().to_string();
    let (s, v) = e.es(bu, bp, reqwest::Method::GET, &format!("/_tasks/{task}?wait_for_completion=true&timeout=60s"), None).await;
    assert_eq!((s, v["response"]["updated"].as_i64()), (200, Some(20)), "{v}");
    // A poll's CPU is charged as the poll returns, which can be just after the task said it was
    // done: metering passes take it until it's there (5 s at most).
    e.control.sample().await.unwrap();
    let fg = cpu(&ids[0].2).await - before.0;
    let mut bg = cpu(&ids[1].2).await - before.1;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while bg < fg * 0.5 && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
        e.control.sample().await.unwrap();
        bg = cpu(&ids[1].2).await - before.1;
    }
    assert!(fg > 0.05 && bg >= fg * 0.5, "foreground {fg:.4}s, background {bg:.4}s");
}

#[tokio::test]
async fn domain_routing() {
    let e = env_with(|c| c.domain = Some("search.example.test".into())).await;
    let c = e.post("/v1/search/clusters", json!({"name": "web"})).await;
    assert_eq!(c["host"], "web.search.example.test");
    assert!(c["url"].as_str().unwrap().starts_with("http://web.search.example.test:"));
    let (_, pw) = creds(&c);
    // Any user name works when the host names the cluster (clients default to `elastic`).
    let r = e.http.get(format!("{}/", e.es)).header("host", "web.search.example.test").basic_auth("elastic", Some(&pw)).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["cluster_name"], "web");
}

/// A REST listener of the node `e` serves, with `opts` (trusted proxies, PROXY protocol).
async fn listen(e: &Env, opts: search_server::ListenOptions) -> std::net::SocketAddr {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = l.local_addr().unwrap();
    tokio::spawn(search_server::serve(l, e.control.node.clone(), opts));
    a
}

/// One request written by hand (`head` before it: a PROXY header), and the status line back.
async fn raw_status(addr: std::net::SocketAddr, head: &str, user: &str, pw: &str) -> String {
    use base64::Engine;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let auth = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pw}"));
    let mut tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
    tcp.write_all(format!("{head}GET / HTTP/1.1\r\nHost: x\r\nAuthorization: Basic {auth}\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
    let mut out = Vec::new();
    tcp.read_to_end(&mut out).await.unwrap();
    String::from_utf8_lossy(&out).lines().next().unwrap_or_default().to_string()
}

/// A cluster's IP allowlist turns other addresses away on the data plane before their
/// credentials are looked at and before a sleeping cluster wakes, with Elastic Cloud's
/// traffic-filter 403. The client's address is the peer, the PROXY header's source, or a trusted
/// proxy's header, never a header from anyone else. roll's own requests (the console) aren't
/// filtered.
#[tokio::test]
async fn ip_allowlists_turn_addresses_away_before_credentials() {
    const REFUSED: &str = r#"{"ok":false,"message":"Forbidden due to traffic filtering"}"#;
    let e = env().await;
    let c = e.post("/v1/search/clusters", json!({"name": "shop"})).await;
    let (user, pw) = creds(&c);
    let path = format!("/v1/search/clusters/{}", c["id"].as_str().unwrap());
    for bad in [json!(["nope"]), json!([{"cidr": "10.0.0.0/8", "note": "x"}]), json!(vec!["10.0.0.0/8"; 65]), json!([{"cidr": "10.0.0.0/8", "description": "x".repeat(201)}])] {
        let (s, v) = e.call(reqwest::Method::PATCH, &path, Some(json!({ "ip_allowlist": bad }))).await;
        assert!(s == 400 || s == 422, "{bad}: {s} {v}");
    }
    // Two networks this test's loopback client isn't in, kept canonical (a mapped CIDR as IPv4).
    let (s, v) = e.call(reqwest::Method::PATCH, &path, Some(json!({ "ip_allowlist": ["203.0.113.9/24", {"cidr": "::ffff:198.51.100.0/120", "description": " office "}] }))).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["ip_allowlist"], json!([{"cidr": "203.0.113.0/24"}, {"cidr": "198.51.100.0/24", "description": "office"}]));
    assert!(e.control.node.loaded().is_empty(), "made, never used");

    // Right or wrong credentials, the same 403, and the cluster stays asleep.
    for p in [pw.as_str(), "wrong"] {
        let r = e.http.get(format!("{}/", e.es)).basic_auth(&user, Some(p)).header("x-forwarded-for", "203.0.113.1").send().await.unwrap();
        assert_eq!(r.status().as_u16(), 403);
        assert_eq!(r.text().await.unwrap(), REFUSED);
    }
    assert!(e.control.node.loaded().is_empty(), "a refused request doesn't wake the cluster");
    // A request roll makes itself (in process, with nobody's address) reaches the cluster
    // whatever the list says, and loads it; a person's console request doesn't
    // (`the_audit_log_names_who_did_what_through_roll`).
    let r = e.post(&format!("{path}/request"), json!({"method": "GET", "path": "/"})).await;
    assert_eq!(r["status"], 200, "{r}");
    let (s, _) = e.es(&user, "wrong", reqwest::Method::GET, "/", None).await;
    assert_eq!(s, 403, "loaded, still refused before its credentials");

    // A trusted proxy's header is believed; the same header from a peer that isn't one isn't.
    let header = |trusted: &str| search_server::ListenOptions { client: search_server::ClientAddresses::new(Some("CF-Connecting-IP"), Some(trusted)).unwrap(), ..Default::default() };
    let trusted = listen(&e, header("127.0.0.0/8")).await;
    let untrusted = listen(&e, header("10.0.0.0/8")).await;
    let via = |addr: std::net::SocketAddr, ip: &'static str, p: &str| e.http.get(format!("http://{addr}/")).basic_auth(&user, Some(p)).header("cf-connecting-ip", ip).send();
    assert_eq!(via(trusted, "203.0.113.50", &pw).await.unwrap().status().as_u16(), 200);
    assert_eq!(via(trusted, "203.0.113.50", "wrong").await.unwrap().status().as_u16(), 401, "let in, then authenticated");
    assert_eq!(via(trusted, "192.0.2.1", &pw).await.unwrap().status().as_u16(), 403);
    assert_eq!(via(untrusted, "203.0.113.50", &pw).await.unwrap().status().as_u16(), 403, "an untrusted peer's header is ignored");

    // Behind an NLB: the PROXY header's source, an IPv4-mapped one included.
    let nlb = listen(&e, search_server::ListenOptions { proxy_protocol: true, ..Default::default() }).await;
    let ok = raw_status(nlb, "PROXY TCP4 203.0.113.7 127.0.0.1 5000 9200\r\n", &user, &pw).await;
    assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
    let mapped = raw_status(nlb, "PROXY TCP6 ::ffff:198.51.100.4 ::1 5000 9200\r\n", &user, &pw).await;
    assert!(mapped.starts_with("HTTP/1.1 200"), "{mapped}");
    let refused = raw_status(nlb, "PROXY TCP4 192.0.2.1 127.0.0.1 5000 9200\r\n", &user, &pw).await;
    assert!(refused.starts_with("HTTP/1.1 403"), "{refused}");

    // An empty list opens it again.
    let (s, _) = e.call(reqwest::Method::PATCH, &path, Some(json!({ "ip_allowlist": [] }))).await;
    assert_eq!(s, 200);
    let (s, _) = e.es(&user, &pw, reqwest::Method::GET, "/", None).await;
    assert_eq!(s, 200);
}

/// Search from the browser: browser keys and the keys derived from them, on a cluster, its
/// branches and its previews, paying their limits and counted per key (each part on a cluster
/// of its own).
#[tokio::test]
async fn browsers_search_with_browser_keys() {
    let e = env_with(|c| {
        c.domain = Some("search.example.test".into());
        c.sealer = search_control::Sealer::from_secret(&"derived-keys-test-deployment-key".repeat(2));
    })
    .await;

    // Search from the browser: a cluster's allowed origins (validated, kept as browsers send
    // them, shown as `http.cors.*`, behind the IP allowlist) and browser keys made through
    // `/browser-keys`: they read through their filter, never write, one limited to a search
    // application runs only its template (params checked against its dictionary), each is rate
    // limited with a 429 and `Retry-After` a page can read, and revoking one stops it at once.
    {
        let c = e.post("/v1/search/clusters", json!({"name": "shop"})).await;
        let path = format!("/v1/search/clusters/{}", c["id"].as_str().unwrap());
        let (request, keys) = (format!("{path}/request"), format!("{path}/browser-keys"));
        let console = |method: &str, p: &str, body: Value| e.post(&request, json!({"method": method, "path": p, "body": body}));
        let bulk = "{\"index\":{\"_index\":\"products\",\"_id\":\"1\"}}\n{\"title\":\"trail shoes\",\"public\":true}\n{\"index\":{\"_index\":\"products\",\"_id\":\"2\"}}\n{\"title\":\"secret shoes\",\"public\":false}\n";
        assert_eq!(console("POST", "/_bulk?refresh=true", json!(bulk)).await["status"], 200);
        let app = json!({"indices": ["products"], "template": {
            "script": {"source": {"query": {"match": {"title": "{{query}}"}}}, "params": {"query": ""}},
            "dictionary": {"properties": {"query": {"type": "string"}}, "additionalProperties": false}}});
        let r = console("PUT", "/_application/search_application/shop-search", app).await;
        assert_eq!(r["status"], 201, "{r}");

        for bad in [json!({"allow_origin": ["shop.example.com"]}), json!({"allow_origin": ["/(/"]}), json!({"allow_origin": ["*"], "allow_methods": ["FETCH"]})] {
            let (s, v) = e.call(reqwest::Method::PATCH, &path, Some(json!({ "cors": bad }))).await;
            assert_eq!(s, 400, "{bad}: {v}");
        }
        let (s, v) = e.call(reqwest::Method::PATCH, &path, Some(json!({"cors": {"allow_origin": ["HTTPS://Shop.Example.com:443"]}}))).await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(v["cors"], json!({"allow_origin": ["https://shop.example.com"]}));
        let r = console("GET", "/_cluster/settings?include_defaults&flat_settings", Value::Null).await;
        assert_eq!(body(&r)["defaults"]["http.cors.allow-origin"], "https://shop.example.com", "{r}");

        let made = |k: Value| e.post(&keys, k);
        // `alias:index` would reach a remote cluster.
        let (s, v) = e.call(reqwest::Method::POST, &keys, Some(json!({"name": "remote", "indices": ["other:products"]}))).await;
        assert!(s == 400 && v.to_string().contains("browser keys can't search across clusters"), "{s} {v}");
        let reader = made(json!({"name": "shop page", "indices": ["products"], "filter": {"term": {"public": true}}})).await;
        let runner = made(json!({"name": "app page", "application": "shop-search", "rate_limit": {"per_minute": 3}})).await;
        assert_eq!((reader["rate_limit"]["per_minute"].as_u64(), runner["application"].as_str()), (Some(600), Some("shop-search")));
        let browser = |key: &Value, method: reqwest::Method, p: &str, body: Option<Value>| {
            let mut r = e
                .http
                .request(method, format!("{}{p}", e.es))
                .header("host", "shop.search.example.test")
                .header("origin", "https://shop.example.com")
                .header("authorization", format!("ApiKey {}", key["api_key"].as_str().unwrap()));
            if let Some(b) = body {
                r = r.json(&b);
            }
            r.send()
        };
        let r = browser(&reader, reqwest::Method::POST, "/products/_search", Some(json!({"query": {"match_all": {}}}))).await.unwrap();
        assert_eq!(r.headers()["access-control-allow-origin"], "https://shop.example.com");
        assert_eq!(r.headers()["vary"], "origin");
        let v: Value = r.json().await.unwrap();
        let titles: Vec<&str> = v["hits"]["hits"].as_array().unwrap().iter().filter_map(|h| h["_source"]["title"].as_str()).collect();
        assert_eq!(titles, ["trail shoes"], "the filter holds: {v}");
        let r = browser(&reader, reqwest::Method::PUT, "/products/_doc/3", Some(json!({"title": "x"}))).await.unwrap();
        assert_eq!(r.status().as_u16(), 403, "a browser key never writes");

        // The application key runs the template, its params checked, and nothing else.
        let run = |params: Value| browser(&runner, reqwest::Method::POST, "/_application/search_application/shop-search/_search", Some(json!({ "params": params })));
        let r = run(json!({"query": "shoes"})).await.unwrap();
        assert_eq!(r.status().as_u16(), 200);
        assert_eq!(r.json::<Value>().await.unwrap()["hits"]["total"]["value"], 2);
        assert_eq!(run(json!({"query": 5})).await.unwrap().status().as_u16(), 400, "params are checked against the dictionary");
        let r = browser(&runner, reqwest::Method::POST, "/products/_search", Some(json!({}))).await.unwrap();
        assert_eq!(r.status().as_u16(), 403, "only the application's search");
        // Its fourth request in a minute is over its limit, and the page can read why.
        let r = run(json!({"query": "shoes"})).await.unwrap();
        assert_eq!(r.status().as_u16(), 429);
        assert!(r.headers()["retry-after"].to_str().unwrap().parse::<u64>().unwrap() >= 1);
        assert_eq!(r.headers()["access-control-allow-origin"], "https://shop.example.com");
        assert_eq!(r.json::<Value>().await.unwrap()["error"]["type"], "es_rejected_execution_exception");

        let listed = e.get(&keys).await;
        assert_eq!(listed["keys"].as_array().unwrap().len(), 2, "{listed}");
        assert!(listed.to_string().find("api_key").is_none(), "secrets aren't listed");
        // Only browser keys: another key of the cluster isn't this route's to revoke.
        let other = e.post(&format!("{path}/keys"), json!({"name": "ingest", "access": "data"})).await;
        let (s, _) = e.call(reqwest::Method::DELETE, &format!("{path}/browser-keys/{}", other["id"].as_str().unwrap()), None).await;
        assert_eq!(s, 404);
        // A branch copies the cluster's keys with its security; a browser key works only where it
        // was made: not on a branch made before its revoke, nor on one cut from a point before it.
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        let before_revoke = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        e.post(&format!("{path}/branches"), json!({"name": "shop-staging"})).await;
        let (s, _) = e.call(reqwest::Method::DELETE, &format!("{path}/browser-keys/{}", reader["id"].as_str().unwrap()), None).await;
        assert_eq!(s, 204);
        let r = browser(&reader, reqwest::Method::POST, "/products/_search", Some(json!({}))).await.unwrap();
        assert_eq!(r.status().as_u16(), 401);
        // Any key revoked after the point stays revoked on a point-in-time branch: it takes its
        // parent's security as it is now.
        let (s, _) = e.call(reqwest::Method::DELETE, &format!("{path}/keys/{}", other["id"].as_str().unwrap()), None).await;
        assert_eq!(s, 204);
        e.post(&format!("{path}/branches"), json!({"name": "shop-before", "at": before_revoke})).await;
        {
            use base64::Engine;
            let b64 = base64::engine::general_purpose::STANDARD;
            let shipped = String::from_utf8(b64.decode(other["api_key"].as_str().unwrap()).unwrap()).unwrap();
            let on_branch = b64.encode(shipped.replace("@shop:", "@shop-before:"));
            let r = e.http.get(format!("{}/", e.es)).header("authorization", format!("ApiKey {on_branch}")).send().await.unwrap();
            assert_eq!(r.status().as_u16(), 401, "a regular key revoked after the point, on the point-in-time branch");
        }
        for branch in ["shop-staging", "shop-before"] {
            use base64::Engine;
            let b64 = base64::engine::general_purpose::STANDARD;
            let shipped = String::from_utf8(b64.decode(reader["api_key"].as_str().unwrap()).unwrap()).unwrap();
            let moved = json!({ "api_key": b64.encode(shipped.replace("@shop:", &format!("@{branch}:"))) });
            let r = browser(&moved, reqwest::Method::POST, "/products/_search", Some(json!({}))).await.unwrap();
            assert_eq!(r.status().as_u16(), 401, "the parent's browser key on {branch}");
            let listed = e.get(&format!("/v1/search/clusters/{branch}/browser-keys")).await;
            assert_eq!(listed["keys"], json!([]), "a branch lists no browser keys of its parent");
        }

        // The IP allowlist comes first, preflights included.
        let (s, _) = e.call(reqwest::Method::PATCH, &path, Some(json!({"ip_allowlist": ["203.0.113.0/24"]}))).await;
        assert_eq!(s, 200);
        let r = e
            .http
            .request(reqwest::Method::OPTIONS, format!("{}/products/_search", e.es))
            .header("host", "shop.search.example.test")
            .header("origin", "https://shop.example.com")
            .header("access-control-request-method", "POST")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), 403);
        assert_eq!(r.text().await.unwrap(), r#"{"ok":false,"message":"Forbidden due to traffic filtering"}"#);
    }

    // Keys derived without a call to roll (docs/search/README.md, "Keys derived without a call to
    // roll"): a backend signs one with a derivable browser key's signing secret, sealed on the
    // cluster; it searches only its narrowed indices through both filters, every widening is
    // refused, it expires, and rotating the secret, a branch or revoking the parent stops it.
    {
        let c = e.post("/v1/search/clusters", json!({"name": "dshop"})).await;
        let path = format!("/v1/search/clusters/{}", c["id"].as_str().unwrap());
        let keys = format!("{path}/browser-keys");
        let bulk = [
            ("products", "1", json!({"tenant": "acme", "public": true})),
            ("products", "2", json!({"tenant": "globex", "public": true})),
            ("products", "3", json!({"tenant": "acme", "public": false})),
            ("products-archive", "4", json!({"tenant": "acme", "public": true})),
            ("other", "5", json!({"tenant": "acme", "public": true})),
        ]
        .iter()
        .map(|(i, id, d)| format!("{}\n{d}\n", json!({"index": {"_index": i, "_id": id}})))
        .collect::<String>();
        let r = e.post(&format!("{path}/request"), json!({"method": "POST", "path": "/_bulk?refresh=true", "body": bulk})).await;
        assert_eq!(r["status"], 200, "{r}");
        let (s, _) = e.call(reqwest::Method::PATCH, &path, Some(json!({"cors": {"allow_origin": ["https://shop.example.com"]}}))).await;
        assert_eq!(s, 200);
        let parent = e.post(&keys, json!({"name": "saas", "indices": ["products*"], "filter": {"term": {"public": true}}, "rate_limit": {"per_minute": 400}, "derivable": true})).await;
        let (pid, secret) = (parent["id"].as_str().unwrap().to_string(), parent["signing_secret"].as_str().unwrap().to_string());
        assert!(secret.starts_with("rdks_"), "{parent}");
        let plain = e.post(&keys, json!({"name": "plain", "indices": ["products"]})).await;
        assert_eq!((plain["derivable"].as_bool(), plain.get("signing_secret")), (Some(false), None));
        // The secret is never listed, and the cluster's own API prints it redacted.
        let listed = e.get(&keys).await;
        assert!(!listed.to_string().contains(&secret) && !listed.to_string().contains("signing_secret"), "{listed}");
        assert_eq!(listed["keys"].as_array().unwrap().iter().filter(|k| k["derivable"] == true).count(), 1, "{listed}");
        let r = e.post(&format!("{path}/request"), json!({"method": "GET", "path": format!("/_security/api_key?id={pid}"), "body": null})).await;
        let metadata = body(&r)["api_keys"][0]["metadata"].clone();
        assert_eq!(metadata["roll_browser"]["derive"]["secret"], "::es_redacted::", "{r}");

        let sign = |secret: &str, payload: Value| search_es::xpack::security::derived::sign(secret, &payload.to_string());
        let exp = unix_now() + 600;
        let acme = sign(&secret, json!({"key": pid, "cluster": "dshop", "exp": exp, "indices": ["products"], "filter": {"term": {"tenant": "acme"}}, "user": "acme"}));
        // Only `products` (of the parent's `products*`), only acme's (its filter) and public (the parent's).
        let (s, v) = as_derived(&e, &acme, reqwest::Method::POST, "/products*/_search", None).await;
        let ids: Vec<&str> = v["hits"]["hits"].as_array().unwrap().iter().filter_map(|h| h["_id"].as_str()).collect();
        assert_eq!((s, ids), (200, vec!["1"]), "{v}");
        // A cached answer is the parent's wider view: a derived key never reads one (nor fills one).
        // Browser keys' reads already skip the cache (`dls::ReadSecurity` is theirs); this keeps it
        // so for the keys derived from them.
        let agg = json!({"size": 0, "aggs": {"t": {"terms": {"field": "tenant.keyword"}}}});
        for _ in 0..2 {
            let r = e.post(&format!("{path}/request"), json!({"method": "POST", "path": "/products/_search?request_cache=true", "body": agg})).await;
            assert_eq!(r["status"], 200, "{r}");
        }
        let before = request_cache(&e, &path).await;
        assert!(before["hit_count"].as_i64() > Some(0), "the owner's second search was a hit: {before}");
        let r = e.http.post(format!("{}/products/_search?request_cache=true", e.es)).header("authorization", format!("ApiKey {acme}")).json(&agg).send().await.unwrap();
        let v: Value = r.json().await.unwrap();
        let buckets: Vec<&str> = v["aggregations"]["t"]["buckets"].as_array().unwrap().iter().filter_map(|b| b["key"].as_str()).collect();
        assert_eq!(buckets, ["acme"], "its own view, not the cached one: {v}");
        assert_eq!(request_cache(&e, &path).await, before, "the cache wasn't read or filled");
        for p in ["/products-archive/_search", "/other/_search"] {
            assert_eq!(as_derived(&e, &acme, reqwest::Method::POST, p, None).await.0, 403, "{p}");
        }
        assert_eq!(as_derived(&e, &acme, reqwest::Method::PUT, "/products/_doc/9", None).await.0, 403, "it never writes");
        assert_eq!(as_derived(&e, &acme, reqwest::Method::GET, "/_security/_authenticate", None).await.0, 400, "nor reaches _security");
        // Nothing that keeps state for later (whose owner would be the parent's key).
        for p in ["/products/_search?scroll=1m", "/products/_pit?keep_alive=1m", "/products/_async_search"] {
            let (s, v) = as_derived(&e, &acme, reqwest::Method::POST, p, None).await;
            assert!(s == 400 && v.to_string().contains("isn't available to a browser key"), "{p}: {s} {v}");
        }
        // Nor what reads past its filter where a role query's reader is answered as the
        // references answer: a point in time someone else opened (any other reader of its index
        // searches it), the shard's term statistics, an `index_filter` decided on the shard.
        let r = e.post(&format!("{path}/request"), json!({"method": "POST", "path": "/products/_pit?keep_alive=1m", "body": null})).await;
        let pit = body(&r)["id"].as_str().unwrap_or_default().to_string();
        assert!(r["status"] == 200 && !pit.is_empty(), "{r}");
        let derived = |method: reqwest::Method, p: &'static str, b: Option<Value>| {
            let r = e.http.request(method, format!("{}{p}", e.es)).header("authorization", format!("ApiKey {acme}"));
            let r = match b {
                Some(b) => r.json(&b),
                None => r,
            };
            async move {
                let r = r.send().await.unwrap();
                (r.status().as_u16(), r.text().await.unwrap())
            }
        };
        for (m, p, b) in [
            (reqwest::Method::POST, "/_search", Some(json!({"pit": {"id": pit}}))),
            (reqwest::Method::GET, "/products/_termvectors/1?term_statistics=true&field_statistics=true", None),
            (reqwest::Method::POST, "/products/_field_caps?fields=*", Some(json!({"index_filter": {"match_all": {}}}))),
        ] {
            let (s, t) = derived(m.clone(), p, b).await;
            assert!(s == 400 && t.contains("isn't available to a browser key"), "{m} {p}: {s} {t}");
        }
        // `_terms_enum` is its one API with an `index_filter`: under its filter it reads no
        // shard, whatever the filter would say of the documents it can't see.
        for filter in [json!({"match_all": {}}), json!({"term": {"tenant": "nobody"}})] {
            let (s, t) = derived(reqwest::Method::POST, "/products/_terms_enum", Some(json!({"field": "tenant.keyword", "index_filter": filter}))).await;
            let v: Value = serde_json::from_str(&t).unwrap_or_default();
            assert!(s == 200 && v["terms"] == json!([]), "{s} {t}");
        }
        // Origins narrow the cluster's: a browser on another page is refused.
        let paged = sign(&secret, json!({"key": pid, "cluster": "dshop", "exp": exp, "origins": ["https://Shop.Example.com:443"]}));
        assert_eq!(as_derived(&e, &paged, reqwest::Method::POST, "/products/_search", Some("https://shop.example.com")).await.0, 200);

        // The owner's own update sends the redacted secret back, as the API printed it: the secret is
        // kept, and the audit line has neither it nor its sealed form.
        let r = e.post(&format!("{path}/request"), json!({"method": "PUT", "path": format!("/_security/api_key/{pid}"), "body": {"metadata": metadata}})).await;
        assert_eq!(r["status"], 200, "{r}");
        assert_eq!(as_derived(&e, &acme, reqwest::Method::POST, "/products/_search", None).await.0, 200, "the secret survives the round trip");
        let audit = audit_entries(&e, "dshop", "").await;
        let change = audited(&audit, "security_config_change", |x| x["event.action"] == "change_apikey").expect("the update");
        assert_eq!(change["change"]["apikey"]["metadata"]["roll_browser"]["derive"]["secret"], "::es_redacted::", "{change}");
        let text = json!(audit).to_string();
        assert!(!text.contains("::roll_sealed::") && !text.contains(&secret), "no secret in the audit log");

        // A runtime field and a flattened one on `products`, and a data stream the parent's
        // `products*` reaches, whose backing index (`.ds-…`) no pattern names.
        for (m, p, b) in [
            ("PUT", "/products/_mapping", json!({"runtime": {"r": {"type": "keyword", "script": "emit('x')"}}, "properties": {"labels": {"type": "flattened"}}})),
            ("PUT", "/_index_template/plogs", json!({"index_patterns": ["products-logs*"], "data_stream": {}, "template": {"mappings": {"properties": {"host": {"type": "keyword"}}}}})),
            ("POST", "/products-logs/_doc?refresh=true", json!({"@timestamp": "2026-11-25T00:00:00Z", "host": "a"})),
        ] {
            let r = e.post(&format!("{path}/request"), json!({"method": m, "path": p, "body": b})).await;
            assert!(r["status"].as_u64() < Some(300), "{p}: {r}");
        }

        // Every widening, and every way of not being the parent's, is refused; until the signature
        // verifies, all alike.
        let unverified = "\"API key: derived key refused\"";
        let plain_only = "only queries on the document itself";
        let base = || json!({"key": pid, "cluster": "dshop", "exp": exp});
        let with = |f: &str, v: Value| {
            let mut p = base();
            p[f] = v;
            p
        };
        let cases: Vec<(String, &str)> = vec![
            (sign(&secret, with("indices", json!(["other"]))), "isn't within its parent's indices"),
            (sign(&secret, with("indices", json!(["prod*"]))), "isn't within its parent's indices"),
            (sign(&secret, with("indices", json!(["*"]))), "would reach every index"),
            (sign(&secret, with("indices", json!([".security"]))), "hidden or system index"),
            (sign(&secret, with("application", json!("dshop-search"))), "[application] isn't its parent's"),
            (sign(&secret, with("filter", json!([{"match_all": {}}]))), "[filter]"),
            // A lookup would read an index the parent can't; a script runs Painless as the owner.
            (sign(&secret, with("filter", json!({"bool": {"filter": [{"terms": {"tenant": {"index": "other", "id": "5", "path": "tenant"}}}]}}))), plain_only),
            (sign(&secret, with("filter", json!({"script": {"script": "true"}}))), plain_only),
            // Expanding terms, built as the owner's filter, needs the parent's allow_expensive_queries.
            (sign(&secret, with("filter", json!({"bool": {"filter": [{"prefix": {"tenant": "ac"}}]}}))), "allow_expensive_queries"),
            (sign(&secret, with("filter", json!({"range": {"tenant.keyword": {"gte": "a"}}}))), "a range on a text or keyword field"),
            (sign(&secret, with("filter", json!({"range": {"labels.size": {"gte": "a"}}}))), "a range on a text or keyword field"),
            (sign(&secret, json!({"key": pid, "cluster": "dshop", "exp": exp, "indices": ["products-logs"], "filter": {"range": {"host": {"gte": "a"}}}})), "a range on a text or keyword field"),
            (sign(&secret, with("filter", json!({"term": {"r": "x"}}))), "a query on a runtime field"),
            (sign(&secret, with("exp", json!(unix_now() + 2 * 86_400))), "ahead"),
            (sign(&secret, with("exp", json!(unix_now() - 120))), "expired"),
            (sign(&secret, json!({"key": pid, "cluster": "dshop", "exp": exp, "user": "acme", "rate_limit": {"per_minute": 101}})), "share"),
            (sign(&secret, with("rate_limit", json!({"per_minute": 1}))), "give [user]"),
            (sign(&secret, with("alg", json!("none"))), "a field it doesn't know"),
            (sign("rdks_not-the-secret", base()), unverified),
            (sign(&secret, with("key", json!(plain["id"]))), unverified),
            (sign(&secret, with("cluster", json!("dshop-other"))), unverified),
            (sign(&secret, with("origins", json!(["https://evil.example"]))), unverified),
            (paged.clone(), unverified),
        ];
        for (i, (key, why)) in cases.iter().enumerate() {
            let origin = (i == cases.len() - 1).then_some("https://evil.example");
            let (s, v) = as_derived(&e, key, reqwest::Method::POST, "/products/_search", origin).await;
            assert!(s == 401 && v.to_string().contains(why), "case {i} ({why}): {s} {v}");
        }

        // A branch copies the parent with its sealed secret, which works only where it was made.
        e.post(&format!("{path}/branches"), json!({"name": "dshop-staging"})).await;
        let on_branch = sign(&secret, json!({"key": pid, "cluster": "dshop-staging", "exp": exp}));
        assert_eq!(as_derived(&e, &on_branch, reqwest::Method::POST, "/products/_search", None).await.0, 401);
        // Rotating refuses what the old secret signed, at once; revoking the parent, everything.
        let rotated = e.post(&format!("{keys}/{pid}/rotate"), json!({})).await;
        let fresh = rotated["signing_secret"].as_str().unwrap();
        assert_ne!(fresh, secret);
        assert_eq!(as_derived(&e, &acme, reqwest::Method::POST, "/products/_search", None).await.0, 401);
        let renewed = sign(fresh, base());
        assert_eq!(as_derived(&e, &renewed, reqwest::Method::POST, "/products/_search", None).await.0, 200);
        let (s, _) = e.call(reqwest::Method::POST, &format!("{keys}/{}/rotate", plain["id"].as_str().unwrap()), Some(json!({}))).await;
        assert_eq!(s, 409, "only a derivable key has a secret to rotate");
        let (s, _) = e.call(reqwest::Method::DELETE, &format!("{keys}/{pid}"), None).await;
        assert_eq!(s, 204);
        assert_eq!(as_derived(&e, &renewed, reqwest::Method::POST, "/products/_search", None).await.0, 401);
    }

    // Browser search on a preview: a branch's copy of its parent's browser key works only on the
    // parent, so roll previews asks for keys of the branch's own (`…/browser-keys/from-parent`), and
    // adds the preview's pages to the branch's allowed origins. Such a key searches the branch from
    // the preview's origin and no other one, a derivable one signs with the branch's own secret, and
    // asking again revokes the earlier ones.
    {
        let c = e.post("/v1/search/clusters", json!({"name": "pshop"})).await;
        let path = format!("/v1/search/clusters/{}", c["id"].as_str().unwrap());
        let r = e.post(&format!("{path}/request"), json!({"method": "PUT", "path": "/products/_doc/1?refresh=true", "body": {"title": "trail shoes"}})).await;
        assert!(r["status"].as_u64() < Some(300), "{r}");
        let (s, _) = e.call(reqwest::Method::PATCH, &path, Some(json!({"cors": {"allow_origin": ["https://shop.example.com"]}}))).await;
        assert_eq!(s, 200);
        let site = e.post(&format!("{path}/browser-keys"), json!({"name": "site", "indices": ["products"]})).await;
        let saas = e.post(&format!("{path}/browser-keys"), json!({"name": "saas", "indices": ["products"], "derivable": true})).await;
        let b = e.post(&format!("{path}/branches"), json!({"name": "pv-pshop"})).await;
        let branch = format!("/v1/search/clusters/{}", b["id"].as_str().unwrap());
        let search = |key: &str, origin: &str| e.http.post(format!("{}/products/_search", e.es)).header("origin", origin).header("authorization", format!("ApiKey {key}")).json(&json!({})).send();
        // The parent's key, named for the branch: refused there.
        let on_branch = {
            use base64::Engine;
            let b64 = base64::engine::general_purpose::STANDARD;
            let shipped = String::from_utf8(b64.decode(site["api_key"].as_str().unwrap()).unwrap()).unwrap();
            b64.encode(shipped.replace("@pshop:", "@pv-pshop:"))
        };
        assert_eq!(search(&on_branch, "https://shop.example.com").await.unwrap().status().as_u16(), 401);

        let made = e.post(&format!("{branch}/browser-keys/from-parent"), json!({})).await;
        let keys = made["keys"].as_array().unwrap();
        assert_eq!(keys.len(), 2, "{made}");
        let own = keys.iter().find(|k| k["parent_key"] == site["id"]).unwrap();
        let derivable = keys.iter().find(|k| k["parent_key"] == saas["id"]).unwrap();
        assert!(derivable["signing_secret"].as_str().is_some_and(|s| s != saas["signing_secret"].as_str().unwrap()), "a secret of the branch's own: {derivable}");
        // The preview's page (as roll previews sets it: the parent's origins and the preview's).
        let (s, v) = e.call(reqwest::Method::PATCH, &branch, Some(json!({"cors": {"allow_origin": ["https://shop.example.com", "https://web-pv-pshop.preview.test"]}}))).await;
        assert_eq!(s, 200, "{v}");
        let key = own["api_key"].as_str().unwrap();
        let r = search(key, "https://web-pv-pshop.preview.test").await.unwrap();
        assert_eq!(r.status().as_u16(), 200);
        assert_eq!(r.headers()["access-control-allow-origin"], "https://web-pv-pshop.preview.test");
        assert_eq!(search(key, "https://elsewhere.test").await.unwrap().status().as_u16(), 403, "another origin");
        // Made for the branch: refused on the parent.
        let on_parent = {
            use base64::Engine;
            let b64 = base64::engine::general_purpose::STANDARD;
            let shipped = String::from_utf8(b64.decode(key).unwrap()).unwrap();
            b64.encode(shipped.replace("@pv-pshop:", "@pshop:"))
        };
        assert_eq!(search(&on_parent, "https://shop.example.com").await.unwrap().status().as_u16(), 401);
        let exp = unix_now() + 600;
        let derived = search_es::xpack::security::derived::sign(derivable["signing_secret"].as_str().unwrap(), &json!({"key": derivable["id"], "cluster": "pv-pshop", "exp": exp}).to_string());
        assert_eq!(search(&derived, "https://web-pv-pshop.preview.test").await.unwrap().status().as_u16(), 200);
        // Asked again (a retried branch): one set, the earlier one revoked.
        let again = e.post(&format!("{branch}/browser-keys/from-parent"), json!({})).await;
        assert_eq!(again["keys"].as_array().unwrap().len(), 2, "{again}");
        assert_eq!(search(key, "https://web-pv-pshop.preview.test").await.unwrap().status().as_u16(), 401, "the earlier key");
        // The parent's later changes reach the branch with roll previews' next pass (`…/prune`): the
        // copy of a revoked key, and of a key whose secret rotated, are revoked; nothing else is.
        let copies: Vec<Value> = again["keys"].as_array().unwrap().clone();
        let copy_of = |parent: &Value| copies.iter().find(|k| k["parent_key"] == parent["id"]).unwrap().clone();
        let (site_copy, saas_copy) = (copy_of(&site), copy_of(&saas));
        let pruned = e.post(&format!("{branch}/browser-keys/from-parent/prune"), json!({})).await;
        assert_eq!(pruned["revoked"], json!([]), "nothing changed yet");
        let (s, _) = e.call(reqwest::Method::DELETE, &format!("{path}/browser-keys/{}", site["id"].as_str().unwrap()), None).await;
        assert_eq!(s, 204);
        e.post(&format!("{path}/browser-keys/{}/rotate", saas["id"].as_str().unwrap()), json!({})).await;
        let pruned = e.post(&format!("{branch}/browser-keys/from-parent/prune"), json!({})).await;
        let mut revoked: Vec<&str> = pruned["revoked"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        revoked.sort();
        let mut want = vec![site_copy["id"].as_str().unwrap(), saas_copy["id"].as_str().unwrap()];
        want.sort();
        assert_eq!(revoked, want, "{pruned}");
        assert_eq!(search(site_copy["api_key"].as_str().unwrap(), "https://web-pv-pshop.preview.test").await.unwrap().status().as_u16(), 401);
        // Only a branch has a parent to copy.
        let (s, _) = e.call(reqwest::Method::POST, &format!("{path}/browser-keys/from-parent"), Some(json!({}))).await;
        assert_eq!(s, 409);
    }

    // A derived key pays its parent's limits, which stay the ceiling of all its derived keys
    // together, and each `user` has its own share: a quarter of the parent's, or less if it asks.
    {
        let c = e.post("/v1/search/clusters", json!({"name": "rshop"})).await;
        let path = format!("/v1/search/clusters/{}", c["id"].as_str().unwrap());
        let r = e.post(&format!("{path}/request"), json!({"method": "PUT", "path": "/products", "body": null})).await;
        assert_eq!(r["status"], 200, "{r}");
        let parent = e.post(&format!("{path}/browser-keys"), json!({"name": "saas", "indices": ["products"], "rate_limit": {"per_minute": 8}, "derivable": true})).await;
        let (pid, secret) = (parent["id"].as_str().unwrap(), parent["signing_secret"].as_str().unwrap());
        let exp = unix_now() + 600;
        let key = |user: &str, per_minute: Option<u64>| {
            let mut p = json!({"key": pid, "cluster": "rshop", "exp": exp, "user": user});
            if let Some(n) = per_minute {
                p["rate_limit"] = json!({ "per_minute": n });
            }
            search_es::xpack::security::derived::sign(secret, &p.to_string())
        };
        let mut statuses = Vec::new();
        // A share of 2 each (8 / 4), or 1 asked for; the parent's 8 for all of them.
        for (user, asked, tries) in [("slow", Some(1), 2), ("a", None, 3), ("b", None, 2), ("c", None, 2), ("d", None, 2)] {
            let k = key(user, asked);
            for _ in 0..tries {
                let (s, v) = as_derived(&e, &k, reqwest::Method::POST, "/products/_search", None).await;
                if s == 429 {
                    assert!(v.to_string().contains(&format!("for user [{user}]")), "{v}");
                }
                statuses.push((user, s));
            }
        }
        let codes: Vec<u16> = statuses.iter().map(|(_, s)| *s).collect();
        assert_eq!(codes, [200, 429, 200, 200, 429, 200, 200, 200, 200, 200, 429], "{statuses:?}: d's second is past the parent's 8");
        // Counted under the parent, each user in its top list.
        e.control.sample().await.unwrap();
        let u = e.get(&format!("{path}/browser-keys/{pid}/usage")).await;
        let t = &u["totals"];
        assert_eq!((t["requests"].as_u64(), t["reasons"]["user_rate"].as_u64(), t["reasons"]["key_rate"].as_u64()), (Some(11), Some(2), Some(1)), "{u}");
        assert!(t["users"].as_array().unwrap().contains(&json!({"user": "a", "requests": 3, "throttled": 1})), "{u}");
    }

    // A browser key's usage (Algolia's per-key usage and logs): every request it makes and why the
    // owner refused one, by reason, the same before the metering pass (what the node counted) and
    // after it (the catalog's rings), with the top refused origins and a summary in the list.
    {
        let c = e.post("/v1/search/clusters", json!({"name": "ushop"})).await;
        let path = format!("/v1/search/clusters/{}", c["id"].as_str().unwrap());
        let r = e.post(&format!("{path}/request"), json!({"method": "PUT", "path": "/products", "body": null})).await;
        assert_eq!(r["status"], 200, "{r}");
        let (s, v) = e.call(reqwest::Method::PATCH, &path, Some(json!({"cors": {"allow_origin": ["https://shop.example.com"]}}))).await;
        assert_eq!(s, 200, "{v}");
        let k = e.post(&format!("{path}/browser-keys"), json!({"name": "page", "indices": ["products"], "rate_limit": {"per_minute": 5, "per_ip_per_minute": 100}})).await;
        let (id, key) = (k["id"].as_str().unwrap(), k["api_key"].as_str().unwrap().to_string());
        let send = |key: String, p: &'static str, origin: &'static str| {
            e.http
                .post(format!("{}{p}", e.es))
                .header("host", "ushop.search.example.test")
                .header("origin", origin)
                .header("authorization", format!("ApiKey {key}"))
                .json(&json!({}))
                .send()
        };
        let ushop = "https://shop.example.com";
        // Five tokens: a query the policy refuses, a page CORS refuses, three searches; then 429s.
        let mut codes = vec![send(key.clone(), "/products/_search?q=title:x", ushop).await.unwrap().status().as_u16()];
        codes.push(send(key.clone(), "/products/_search", "https://scraper.example.net").await.unwrap().status().as_u16());
        for _ in 0..5 {
            codes.push(send(key.clone(), "/products/_search", ushop).await.unwrap().status().as_u16());
        }
        // The key's id with a wrong secret: counted as an invalid key.
        use base64::Engine;
        let b64 = base64::engine::general_purpose::STANDARD;
        let wrong = b64.encode(format!("{id}@ushop:not-the-secret"));
        codes.push(send(wrong, "/products/_search", ushop).await.unwrap().status().as_u16());
        assert_eq!(codes, [400, 403, 200, 200, 200, 429, 429, 401]);
        let check = |u: &Value| {
            let t = &u["totals"];
            assert_eq!((t["requests"].as_u64(), t["throttled"].as_u64(), t["refused"].as_u64()), (Some(8), Some(2), Some(3)), "{u}");
            let mut reasons: Vec<(&str, u64)> = t["reasons"].as_object().unwrap().iter().filter_map(|(r, n)| n.as_u64().filter(|n| *n > 0).map(|n| (r.as_str(), n))).collect();
            reasons.sort();
            assert_eq!(reasons, [("invalid_key", 1), ("key_rate", 2), ("origin", 1), ("policy", 1)], "{u}");
            assert!(t["origins"].as_array().unwrap().contains(&json!({"origin": "https://scraper.example.net", "refused": 1})), "{u}");
            assert!(!u.to_string().contains("title:x"), "no query is kept: {u}");
        };
        let usage = format!("{path}/browser-keys/{id}/usage");
        check(&e.get(&usage).await);
        e.control.sample().await.unwrap();
        for window in ["24h", "14d"] {
            check(&e.get(&format!("{usage}?window={window}")).await);
        }
        let listed = e.get(&format!("{path}/browser-keys")).await;
        assert_eq!(listed["keys"][0]["usage_24h"]["throttled"], 2, "{listed}");
        assert_eq!(e.call(reqwest::Method::GET, &format!("{usage}?window=1y"), None).await.0, 400);
        assert_eq!(e.call(reqwest::Method::GET, &format!("{path}/browser-keys/nope/usage"), None).await.0, 404);
    }
}

/// The app preset (docs/search/guides/app-search.md): an index made through `/v1/search` with no
/// mapping written takes any JSON, and a browser key made for its search application finds it
/// with a typo, by a prefix, with facets, filters and highlights, in one call; it can't write,
/// and a list past its cap is refused as Elasticsearch refuses it. Making it again is a no-op and
/// finishes a half-made one; an index made otherwise is a 409, and an OpenSearch-flavor cluster
/// has no preset. On 150 string fields
/// the preset's searches answer, a wildcard `highlight` is refused, and an owner's template that
/// highlights past the key's limits answers without highlights (`highlight_skipped`); ten 20 KB
/// articles highlight within them.
#[tokio::test]
async fn an_app_preset_index_searches_pushed_json_from_the_browser() {
    let e = env().await;
    let c = e.post("/v1/search/clusters", json!({"name": "store"})).await;
    let path = format!("/v1/search/clusters/{}", c["id"].as_str().unwrap());
    let made = e.post(&format!("{path}/indices/products/preset"), json!({"preset": "app"})).await;
    assert_eq!(made["application"], "products-search", "{made}");
    let bulk = concat!(
        "{\"index\":{\"_id\":\"1\"}}\n{\"name\":\"Laptop Pro 14\",\"brand\":\"Acme\",\"price\":1299,\"in_stock\":true}\n",
        "{\"index\":{\"_id\":\"2\"}}\n{\"name\":\"Laptop sleeve\",\"brand\":\"Kite\",\"price\":29.5,\"in_stock\":false}\n",
        "{\"index\":{\"_id\":\"3\"}}\n{\"name\":\"Mechanical keyboard\",\"brand\":\"Acme\",\"price\":89.9,\"in_stock\":true}\n",
    );
    let r = e.http.post(format!("{}{path}/indices/products/bulk?refresh=true", e.api)).header("content-type", "application/x-ndjson").body(bulk).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let (keys, request) = (format!("{path}/browser-keys"), format!("{path}/request"));
    let browser_key = |app: &'static str| e.post(&keys, json!({"name": app, "application": app}));
    let key = browser_key("products-search").await;
    let auth = format!("ApiKey {}", key["api_key"].as_str().unwrap());
    let run = |app: &str, params: Value| e.http.post(format!("{}/_application/search_application/{app}/_search", e.es)).header("authorization", &auth).json(&json!({ "params": params })).send();
    let search = |params: Value| run("products-search", params);
    let ids = |v: &Value| v["hits"]["hits"].as_array().unwrap().iter().map(|h| h["_id"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let typo: Value = search(json!({"q": "laptp", "highlight": ["name"]})).await.unwrap().json().await.unwrap();
    assert_eq!(ids(&typo).len(), 2, "one typo: {typo}");
    assert!(typo["hits"]["hits"][0]["highlight"]["name"][0].as_str().unwrap().contains("<em>Laptop</em>"), "{typo}");
    let prefix: Value = search(json!({"q": "mech key", "facets": ["brand", "in_stock"]})).await.unwrap().json().await.unwrap();
    assert_eq!(ids(&prefix), ["3"], "the last word is a prefix: {prefix}");
    assert!(prefix["hits"]["hits"][0]["highlight"]["name"][0].as_str().unwrap().contains("<em>keyboard</em>"), "{prefix}");
    assert_eq!(prefix["aggregations"]["brand"]["buckets"][0]["key"], "Acme", "{prefix}");
    // `price` was first seen as an integer, and is a double: 89.9 stays above 89.5.
    let all: Value = search(json!({"facets": ["brand"], "filters": {"range": {"price": {"gt": 89.5, "lt": 100}}}, "sort": [{"price": "asc"}]})).await.unwrap().json().await.unwrap();
    assert_eq!(ids(&all), ["3"], "no q: every match of the filters, sorted: {all}");
    let refused = search(json!({"facets": (0..21).map(|i| format!("f{i}")).collect::<Vec<_>>()})).await.unwrap();
    assert_eq!(refused.status().as_u16(), 400);
    assert!(refused.text().await.unwrap().contains("$.facets: there must be a maximum of 20 items in the array"));
    let w = e.http.put(format!("{}/products/_doc/9", e.es)).header("authorization", &auth).json(&json!({"name": "x"})).send().await.unwrap();
    assert_eq!(w.status().as_u16(), 403, "a browser key never writes");

    // Again: the same answer. A run that stopped before the application finishes it.
    let console = |method: &str, p: &str, body: Value| e.post(&request, json!({"method": method, "path": p, "body": body}));
    assert_eq!(e.post(&format!("{path}/indices/products/preset"), json!({"preset": "app"})).await, made);
    assert_eq!(console("DELETE", "/_application/search_application/products-search", Value::Null).await["status"], 200);
    assert_eq!(e.post(&format!("{path}/indices/products/preset"), json!({"preset": "app"})).await, made);
    assert_eq!(console("GET", "/_application/search_application/products-search", Value::Null).await["status"], 200);
    assert_eq!(console("PUT", "/plain", json!({})).await["status"], 200);
    let (s, v) = e.call(reqwest::Method::POST, &format!("{path}/indices/plain/preset"), Some(json!({"preset": "app"}))).await;
    assert_eq!(s, 409, "an index the preset didn't make: {v}");
    assert!(v.to_string().contains("create a new index with it and reindex"), "{v}");
    let os = e.post("/v1/search/clusters", json!({"name": "osstore", "flavor": "opensearch"})).await;
    let (s, v) = e.call(reqwest::Method::POST, &format!("/v1/search/clusters/{}/indices/p/preset", os["id"].as_str().unwrap()), Some(json!({"preset": "app"}))).await;
    assert_eq!(s, 400, "{v}");

    // 150 string fields, 10 documents: the default search reads the catch-all field, so the
    // record's width never makes it a 400.
    e.post(&format!("{path}/indices/wide/preset"), json!({"preset": "app"})).await;
    let words = ["laptop", "sleeve", "keyboard", "desk", "bag", "cable", "charger", "mouse", "screen", "stand"];
    let wide: String = (0..10)
        .map(|d| format!("{}\n{}\n", json!({"index": {"_id": d.to_string()}}), Value::Object((0..150).map(|i| (format!("f{i}"), json!(format!("{} {} item {i}", words[(d + i) % 10], words[(d * 3 + i) % 10])))).collect())))
        .collect();
    let r = e.http.post(format!("{}{path}/indices/wide/bulk?refresh=true", e.api)).header("content-type", "application/x-ndjson").body(wide).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let key = browser_key("wide-search").await;
    let auth = format!("ApiKey {}", key["api_key"].as_str().unwrap());
    let run = |app: &str, params: Value| e.http.post(format!("{}/_application/search_application/{app}/_search", e.es)).header("authorization", &auth).json(&json!({ "params": params })).send();
    let long = "laptop sleeve keyboard desk bag cable charger mouse screen stand item laptop sleeve keyboard desk bag cable charger mouse screen";
    for params in [json!({"q": "laptp bag", "highlight": ["f0", "f1", "f2"]}), json!({"q": "laptp bag"}), json!({"q": long})] {
        let r = run("wide-search", params.clone()).await.unwrap();
        assert_eq!(r.status().as_u16(), 200, "{params}");
        let v: Value = r.json().await.unwrap();
        assert!(!v["hits"]["hits"].as_array().unwrap().is_empty(), "{params}: {v}");
        // Highlights, or the note saying why there are none.
        let highlighted = v["hits"]["hits"].as_array().unwrap().iter().any(|h| h.get("highlight").is_some());
        assert!(highlighted != v.get("highlight_skipped").is_some(), "{params}: {v}");
    }
    // A pattern of fields with the fuzzy query: what costs the square of the field count.
    let r = run("wide-search", json!({"q": "laptp bag", "highlight": ["*"]})).await.unwrap();
    assert_eq!(r.status().as_u16(), 400);
    assert!(r.text().await.unwrap().contains("$.highlight[0]: does not match the regex pattern"));
    // An owner's own template that highlights a pattern of fields, or 40 named ones, with a fuzzy
    // query over every field: past the key's limits, the hits answer without highlights.
    let template = |fields: Value| json!({"indices": ["wide"], "template": {"script": {"source": {
        "query": {"match_all": {}},
        "highlight": {"require_field_match": false, "fields": fields, "highlight_query": {"multi_match": {"query": "{{q}}", "fuzziness": "AUTO"}}}}}}});
    let named = Value::Object((0..40).map(|i| (format!("f{i}"), json!({}))).collect());
    for fields in [json!({"*": {}}), named] {
        assert_eq!(console("PUT", "/_application/search_application/wide-search", template(fields)).await["status"], 200);
        let v: Value = run("wide-search", json!({"q": "laptp bag"})).await.unwrap().json().await.unwrap();
        assert_eq!(v["hits"]["hits"].as_array().unwrap().len(), 10, "{v}");
        assert_eq!(v["highlight_skipped"], "highlighting skipped: too many fields or too much text; name up to 10 fields in highlight", "{v}");
        assert!(v["hits"]["hits"].as_array().unwrap().iter().all(|h| h.get("highlight").is_none()), "{v}");
    }
    // In an `_msearch`, each search keeps to its own limits: the wide one answers without
    // highlights and says so, the narrow one after it is highlighted.
    let key = e.post(&keys, json!({"name": "wide-page", "indices": ["wide"]})).await;
    let heavy = json!({"query": {"match_all": {}}, "highlight": {"fields": {"*": {}}, "highlight_query": {"multi_match": {"query": "laptp bag", "fuzziness": "AUTO"}}}});
    let narrow = json!({"query": {"match": {"f0": "laptop"}}, "highlight": {"fields": {"f0": {}}}});
    let lines = format!("{{\"index\":\"wide\"}}\n{heavy}\n{{\"index\":\"wide\"}}\n{narrow}\n");
    let v: Value = e.http.post(format!("{}/_msearch", e.es)).header("authorization", format!("ApiKey {}", key["api_key"].as_str().unwrap())).header("content-type", "application/x-ndjson").body(lines).send().await.unwrap().json().await.unwrap();
    let (wide_item, narrow_item) = (&v["responses"][0], &v["responses"][1]);
    assert!(wide_item["highlight_skipped"].is_string() && wide_item["hits"]["hits"].as_array().unwrap().iter().all(|h| h.get("highlight").is_none()), "{v}");
    assert!(narrow_item.get("highlight_skipped").is_none() && narrow_item["hits"]["hits"][0]["highlight"]["f0"].is_array(), "{v}");

    // Long text: ten 20 KB articles, five words, highlighted within the default budget.
    e.post(&format!("{path}/indices/articles/preset"), json!({"preset": "app"})).await;
    let body = "the printer stopped working after the update and nothing prints any more ".repeat(280);
    let articles: String = (0..10).map(|d| format!("{}\n{}\n", json!({"index": {"_id": d.to_string()}}), json!({"title": format!("ticket {d}"), "body": body}))).collect();
    let r = e.http.post(format!("{}{path}/indices/articles/bulk?refresh=true", e.api)).header("content-type", "application/x-ndjson").body(articles).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let key = browser_key("articles-search").await;
    let r = e.http.post(format!("{}/_application/search_application/articles-search/_search", e.es)).header("authorization", format!("ApiKey {}", key["api_key"].as_str().unwrap())).json(&json!({"params": {"q": "printer not working after upd"}})).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 200);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["hits"]["hits"].as_array().unwrap().len(), 10, "{v}");
    assert!(v["hits"]["hits"][0]["highlight"]["body"][0].as_str().unwrap().contains("<em>update</em>"), "{v}");
}

/// A request with a derived browser key (from `origin`, when given).
async fn as_derived(e: &Env, key: &str, method: reqwest::Method, p: &str, origin: Option<&str>) -> (u16, Value) {
    let mut r = e.http.request(method.clone(), format!("{}{p}", e.es)).header("authorization", format!("ApiKey {key}"));
    if let Some(o) = origin {
        r = r.header("origin", o);
    }
    if method == reqwest::Method::POST {
        r = r.json(&json!({"query": {"match_all": {}}}));
    } else if method == reqwest::Method::PUT {
        r = r.json(&json!({"title": "x"}));
    }
    let r = r.send().await.unwrap();
    let s = r.status().as_u16();
    let t = r.text().await.unwrap();
    (s, serde_json::from_str(&t).unwrap_or(Value::String(t)))
}

/// `products`' request cache stats, read as the owner.
async fn request_cache(e: &Env, path: &str) -> Value {
    let r = e.post(&format!("{path}/request"), json!({"method": "GET", "path": "/products/_stats/request_cache", "body": null})).await;
    body(&r)["_all"]["total"]["request_cache"].clone()
}

fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

/// A cluster where a browser key's filter (`public: true`) hides document 2 of `products`, and an
/// index `other` the key can't read: the key, for [`as_key`].
async fn filtered_key(e: &Env) -> String {
    let c = e.post("/v1/search/clusters", json!({"name": "shop"})).await;
    let path = format!("/v1/search/clusters/{}", c["id"].as_str().unwrap());
    let bulk = "{\"index\":{\"_index\":\"products\",\"_id\":\"1\"}}\n{\"title\":\"trail shoes\",\"public\":true,\"color\":\"red\"}\n\
                {\"index\":{\"_index\":\"products\",\"_id\":\"2\"}}\n{\"title\":\"secret shoes\",\"public\":false,\"color\":\"red\"}\n\
                {\"index\":{\"_index\":\"other\",\"_id\":\"1\"}}\n{\"title\":\"other shoes\",\"color\":\"red\"}\n";
    let r = e.post(&format!("{path}/request"), json!({"method": "POST", "path": "/_bulk?refresh=true", "body": bulk})).await;
    assert_eq!(r["status"], 200, "{r}");
    let k = e.post(&format!("{path}/browser-keys"), json!({"name": "page", "indices": ["products"], "filter": {"term": {"public": true}}})).await;
    k["api_key"].as_str().unwrap().to_string()
}

/// A request to the cluster with a browser key.
async fn as_key(e: &Env, key: &str, method: reqwest::Method, p: &str, body: Option<Value>) -> (u16, Value) {
    let mut r = e.http.request(method, format!("{}{p}", e.es)).header("authorization", format!("ApiKey {key}"));
    if let Some(b) = body {
        r = r.json(&b);
    }
    let r = r.send().await.unwrap();
    let s = r.status().as_u16();
    let t = r.text().await.unwrap();
    (s, serde_json::from_str(&t).unwrap_or(Value::String(t)))
}

fn total(v: &Value) -> i64 {
    v["hits"]["total"]["value"].as_i64().unwrap_or(-1)
}

/// What a filtered key's request reads of other documents on its behalf, it reads as the key: a
/// browser key's filter (and an API key's role query) hides document 2 from suggesters, terms
/// lookups, `more_like_this` and term vectors as from its searches.
/// Stored results are their opener's alone.
#[tokio::test]
async fn a_filtered_key_reads_only_its_documents_through_every_lookup() {
    let e = env().await;
    let key = filtered_key(&e).await;

    // Suggesters read the terms of every document, and a profile shows the filter: neither runs
    // for a key whose documents are filtered (Elasticsearch's `DlsFlsRequestValidator`).
    {
        let suggest = json!({"size": 0, "suggest": {"s": {"text": "secrat", "term": {"field": "title", "suggest_mode": "always"}}}});
        let (s, v) = as_key(&e, &key, reqwest::Method::POST, "/products/_search", Some(suggest)).await;
        assert_eq!(s, 400, "{v}");
        assert!(v["error"]["reason"].as_str().unwrap().contains("Suggest isn't supported if document level security is enabled"), "{v}");
        let (s, _) = as_key(&e, &key, reqwest::Method::POST, "/products/_search", Some(json!({"profile": true}))).await;
        assert_eq!(s, 400);
    }

    // A terms lookup reads its document as the key: one its filter hides is as missing as one that
    // doesn't exist, and an index it can't read is refused.
    {
        let lookup = |id: &str, index: &str| json!({"query": {"terms": {"color.keyword": {"index": index, "id": id, "path": "color"}}}});
        for id in ["2", "99"] {
            let (s, v) = as_key(&e, &key, reqwest::Method::POST, "/products/_search", Some(lookup(id, "products"))).await;
            assert_eq!((s, total(&v)), (200, 0), "lookup of {id}: {v}");
        }
        let (s, v) = as_key(&e, &key, reqwest::Method::POST, "/products/_search", Some(lookup("1", "other"))).await;
        assert_eq!(s, 403, "{v}");
    }

    // `more_like_this` reads its `like` documents as the key, as a terms lookup does.
    {
        let mlt = |id: &str, index: &str| json!({"query": {"more_like_this": {"fields": ["title"], "like": [{"_index": index, "_id": id}], "min_term_freq": 1, "min_doc_freq": 1}}});
        for id in ["2", "99"] {
            let (s, v) = as_key(&e, &key, reqwest::Method::POST, "/products/_search", Some(mlt(id, "products"))).await;
            assert_eq!((s, total(&v)), (200, 0), "like {id}: {v}");
        }
        let (s, v) = as_key(&e, &key, reqwest::Method::POST, "/products/_search", Some(mlt("1", "other"))).await;
        assert_eq!(s, 403, "{v}");
    }

    // Term vectors of a document a key's filter hides are "not found", as its get is.
    {
        let key = filtered_api_key(&e).await;
        let (s, v) = as_key(&e, &key, reqwest::Method::GET, "/products/_termvectors/2", None).await;
        assert_eq!((s, &v["found"]), (200, &json!(false)), "{v}");
        let (s, v) = as_key(&e, &key, reqwest::Method::GET, "/products/_termvectors/1", None).await;
        assert_eq!((s, &v["found"]), (200, &json!(true)), "{v}");
        let (s, v) = as_key(&e, &key, reqwest::Method::POST, "/_mtermvectors", Some(json!({"docs": [{"_index": "products", "_id": "2"}, {"_index": "products", "_id": "1"}]}))).await;
        assert_eq!((s, &v["docs"][0]["found"], &v["docs"][1]["found"]), (200, &json!(false), &json!(true)), "{v}");
    }

    // A stored result (async search, ES|QL, SQL) is its opener's: anyone else (here another API
    // key, with the id of the cluster owner's) gets 404 for it and its delete. Its status is
    // also cluster `monitor`'s, as on Elasticsearch: a `data` key holds it, a `read` key doesn't.
    {
        let key = e.post("/v1/search/clusters/shop/keys", json!({"name": "another", "access": "data"})).await["api_key"].as_str().unwrap().to_string();
        let reader = e.post("/v1/search/clusters/shop/keys", json!({"name": "reader", "access": "read"})).await["api_key"].as_str().unwrap().to_string();
        let console = |method: &str, p: &str, b: Value| e.post("/v1/search/clusters/shop/request", json!({"method": method, "path": p, "body": b}));
        let search = body(&console("POST", "/products/_async_search?keep_on_completion=true", json!({"query": {"match_all": {}}})).await)["id"].as_str().unwrap().to_string();
        let esql = body(&console("POST", "/_query/async", json!({"query": "FROM products | LIMIT 1", "keep_on_completion": true})).await)["id"].as_str().unwrap().to_string();
        let sql = body(&console("POST", "/_sql?format=json", json!({"query": "SELECT title FROM products", "keep_on_completion": true})).await)["id"].as_str().unwrap().to_string();
        let theirs = [
            (reqwest::Method::GET, format!("/_async_search/{search}")),
            (reqwest::Method::DELETE, format!("/_async_search/{search}")),
            (reqwest::Method::GET, format!("/_query/async/{esql}")),
            (reqwest::Method::DELETE, format!("/_query/async/{esql}")),
            (reqwest::Method::GET, format!("/_sql/async/{sql}?format=json")),
            (reqwest::Method::DELETE, format!("/_sql/async/delete/{sql}")),
        ];
        let status = format!("/_async_search/status/{search}");
        for (k, want) in [(&key, 200), (&reader, 404)] {
            let (s, v) = as_key(&e, k, reqwest::Method::GET, &status, None).await;
            assert_eq!(s, want, "GET {status}: {v}");
        }
        for (m, p) in theirs {
            let (s, v) = as_key(&e, &key, m.clone(), &p, None).await;
            assert_eq!(s, 404, "{m} {p}: {v}");
        }
        let r = console("GET", &format!("/_async_search/{search}"), Value::Null).await;
        assert_eq!((r["status"].as_i64(), total(&body(&r)["response"])), (Some(200), 2), "{r}");
        assert_eq!(console("GET", &format!("/_query/async/{esql}"), Value::Null).await["status"], 200);
    }

    // One fetch budget per request: hits, and `top_hits` in every bucket, together within the
    // key's `max_result_window`.
    {
        let bulk: String = (0..10).map(|i| format!("{{\"index\":{{\"_index\":\"items\",\"_id\":\"{i}\"}}}}\n{{\"color\":\"{}\"}}\n", if i % 2 == 0 { "red" } else { "blue" })).collect();
        let r = e.post("/v1/search/clusters/shop/request", json!({"method": "POST", "path": "/_bulk?refresh=true", "body": bulk})).await;
        assert_eq!(r["status"], 200, "{r}");
        let key = e.post("/v1/search/clusters/shop/browser-keys", json!({"name": "five", "indices": ["items"], "limits": {"max_result_window": 5}})).await["api_key"].as_str().unwrap().to_string();
        let search = |size: i64, top: i64| json!({"size": size, "aggs": {"c": {"terms": {"field": "color.keyword"}, "aggs": {"t": {"top_hits": {"size": top}}}}}});
        let (s, v) = as_key(&e, &key, reqwest::Method::POST, "/items/_search", Some(search(1, 2))).await;
        assert_eq!(s, 200, "1 hit and 2 buckets of 2: {v}");
        let (s, v) = as_key(&e, &key, reqwest::Method::POST, "/items/_search", Some(search(3, 3))).await;
        assert_eq!(s, 400, "3 hits and 2 buckets of 3: {v}");
    }

    // A browser key's refusals happen where the engine has the request parsed or runs it: a query
    // type it may not run anywhere in the request (`?q=` builds a `query_string`, `percolate`),
    // painless in any form, `explain` at any level (collapse's expansions too), inference past its
    // `max_inference`, a window past its `max_result_window` however `size` is written (a
    // `_terms_enum`'s too), and APIs that hold state or read term statistics. Each answers why.
    {
        // A `semantic_text` field: its endpoint is one the key may embed with.
        let r = e.post("/v1/search/clusters/shop/request", json!({"method": "PUT", "path": "/products/_mapping", "body": {"properties": {"body": {"type": "semantic_text"}}}})).await;
        assert_eq!(r["status"], 200, "{r}");
        let terms = |sub: Value| json!({"size": 0, "aggs": {"c": {"terms": {"field": "color.keyword"}, "aggs": {"t": sub}}}});
        let five_texts: Vec<Value> = (0..5).map(|i| json!({"sparse_vector": {"field": "body", "inference_id": ".elser-2-elasticsearch", "query": format!("text {i}")}})).collect();
        let expansions: Vec<Value> = (0..101).map(|i| json!({"name": format!("i{i}"), "size": 0})).collect();
        // Why each is refused: the browser policy, `search.allow_expensive_queries: false`'s own
        // refusal, or the key's window.
        let (browser, expensive, window) = ("isn't available to a browser key", "'search.allow_expensive_queries' is set to false", "for a browser key");
        let post = reqwest::Method::POST;
        // A point in time the owner holds open: any reader of its index may search one someone
        // else opened, never a browser key.
        let r = e.post("/v1/search/clusters/shop/request", json!({"method": "POST", "path": "/products/_pit?keep_alive=1m", "body": null})).await;
        let pit = body(&r)["id"].as_str().unwrap_or_default().to_string();
        assert!(r["status"] == 200 && !pit.is_empty(), "{r}");
        let refused = [
            (post.clone(), "/products/_search?q=title:sh*", None, browser),
            (post.clone(), "/products/_search", Some(json!({"query": {"bool": {"filter": [{"wildcard": {"title": "s*"}}]}}})), expensive),
            (post.clone(), "/products/_search", Some(json!({"size": 0, "aggs": {"suggest": {"filter": {"regexp": {"title": "s.*"}}}}})), expensive),
            (post.clone(), "/products/_search", Some(json!({"query": {"intervals": {"title": {"prefix": {"prefix": "sh"}}}}})), expensive),
            (post.clone(), "/products/_search", Some(json!({"query": {"percolate": {"field": "q", "document": {"title": "shoes"}}}})), expensive),
            (post.clone(), "/products/_search", Some(json!({"script_fields": {"x": {"script": "1"}}})), browser),
            (post.clone(), "/products/_search", Some(json!({"query": {"script_score": {"query": {"match_all": {}}, "script": {"source": "1"}}}})), browser),
            (post.clone(), "/products/_search", Some(json!({"sort": {"_script": {"type": "number", "script": "1"}}})), browser),
            (post.clone(), "/products/_search", Some(json!({"runtime_mappings": {"r": {"type": "long", "script": "emit(1)"}}})), browser),
            (post.clone(), "/products/_search", Some(terms(json!({"sum": {"script": "1"}}))), browser),
            (post.clone(), "/products/_search", Some(terms(json!({"top_hits": {"explain": true}}))), browser),
            (post.clone(), "/products/_search", Some(json!({"collapse": {"field": "color.keyword", "inner_hits": {"name": "x", "explain": true}}})), browser),
            (post.clone(), "/products/_search", Some(json!({"query": {"bool": {"should": five_texts}}})), "embedding more than [4] distinct texts"),
            (post.clone(), "/products/_search", Some(json!({"query": {"sparse_vector": {"field": "title", "inference_id": "someone-elses", "query": "shoes"}}})), "inference endpoint [someone-elses]"),
            (post.clone(), "/products/_search", Some(json!({"collapse": {"field": "color.keyword", "inner_hits": expansions}})), "expanding more than [100]"),
            (post.clone(), "/products/_search?explain=true", Some(json!({})), browser),
            (post.clone(), "/products/_search", Some(json!({"size": "5000"})), window),
            (post.clone(), "/products/_search?size=600", Some(json!({"from": 500})), window),
            (post.clone(), "/products/_terms_enum", Some(json!({"field": "color.keyword", "size": 1001})), browser),
            (post.clone(), "/products/_search?scroll=1m", Some(json!({})), browser),
            (post.clone(), "/products/_pit?keep_alive=1m", None, browser),
            (post.clone(), "/_search", Some(json!({"pit": {"id": pit}})), browser),
            (post.clone(), "/products/_async_search?keep_on_completion=true", Some(json!({})), browser),
            (reqwest::Method::GET, "/products/_termvectors/1", None, browser),
            (reqwest::Method::GET, "/products/_termvectors/1?term_statistics=true&field_statistics=true", None, browser),
            (post.clone(), "/products/_field_caps?fields=*", Some(json!({"index_filter": {"match_all": {}}})), browser),
            (post.clone(), "/products/_explain/1", Some(json!({"query": {"match_all": {}}})), browser),
        ];
        for (m, p, b, why) in refused {
            let (s, v) = as_key(&e, &key, m.clone(), p, b.clone()).await;
            assert!((400..500).contains(&s) && s != 429 && v.to_string().contains(why), "{m} {p} {b:?}: {s} {v}");
        }
        let (s, v) = as_key(&e, &key, post.clone(), "/products/_search", Some(json!({"query": {"match": {"title": {"query": "shose", "fuzziness": "AUTO"}}}}))).await;
        assert_eq!((s, total(&v)), (200, 1), "search-as-you-type still works: {v}");
        // A reranker the owner allowed still reranks at most `max_rerank_window` documents.
        let rr = e.post("/v1/search/clusters/shop/browser-keys", json!({"name": "rr", "indices": ["products"], "limits": {"inference_endpoints": [".rerank-v1-elasticsearch"]}})).await["api_key"].as_str().unwrap().to_string();
        let rerank = json!({"retriever": {"text_similarity_reranker": {"retriever": {"standard": {"query": {"match_all": {}}}}, "field": "title", "inference_text": "shoes", "rank_window_size": 101}}});
        let (s, v) = as_key(&e, &rr, post.clone(), "/products/_search", Some(rerank)).await;
        assert!(s == 400 && v.to_string().contains("max_rerank_window"), "{s} {v}");
        // An `_msearch` whose items each need inference after the key's bucket is empty runs none:
        // a refused inference charge gives no token back for the next item.
        let slow = e.post("/v1/search/clusters/shop/browser-keys", json!({"name": "slow", "indices": ["products"], "rate_limit": {"per_minute": 3}})).await["api_key"].as_str().unwrap().to_string();
        let lines: String = (0..3).map(|i| format!("{{\"index\":\"products\"}}\n{{\"query\":{{\"sparse_vector\":{{\"field\":\"body\",\"inference_id\":\".elser-2-elasticsearch\",\"query\":\"t{i}\"}}}}}}\n")).collect();
        let r = e.http.post(format!("{}/_msearch", e.es)).header("authorization", format!("ApiKey {slow}")).header("content-type", "application/x-ndjson").body(lines).send().await.unwrap();
        let v: Value = r.json().await.unwrap();
        let statuses: Vec<i64> = v["responses"].as_array().unwrap().iter().map(|i| i["status"].as_i64().unwrap_or(200)).collect();
        assert_eq!(statuses, vec![429, 429, 429], "{v}");
        // `_terms_enum` works for a key that reads every document (its internal `_field_caps` call
        // runs as the key).
        let open = e.post("/v1/search/clusters/shop/browser-keys", json!({"name": "open", "indices": ["products"]})).await["api_key"].as_str().unwrap().to_string();
        let (s, v) = as_key(&e, &open, post, "/products/_terms_enum", Some(json!({"field": "color.keyword", "string": "r"}))).await;
        assert_eq!((s, &v["terms"]), (200, &json!(["red"])), "{v}");
    }

    // A browser key pays for every item the engine parses (an `_msearch`'s searches however its
    // lines or URL are written, an `_mget`'s documents however its body is given), each search
    // checked; more than its `max_items` is a 429, an `_msearch`'s counted from its lines before any
    // is parsed. A request refused after its body was parsed keeps its admission token as payment.
    // Browser requests running at once are capped per key and per cluster, below the cluster's own
    // permits: past either a browser request gets 429 while the owner's clients go on.
    {
        let k = e.post("/v1/search/clusters/shop/browser-keys", json!({"name": "few", "indices": ["products"], "rate_limit": {"per_minute": 10}})).await;
        let key = k["api_key"].as_str().unwrap().to_string();
        let send = |method: reqwest::Method, url: String, body: String| e.http.request(method, url).header("authorization", format!("ApiKey {key}")).header("content-type", "application/x-ndjson").body(body).send();
        let items = |n: usize| "{\"index\":\"products\"}\n{\"size\":0}\n".repeat(n);
        // A trailing slash: 7 searches, 7 tokens.
        assert_eq!(send(reqwest::Method::POST, format!("{}/_msearch/", e.es), items(7)).await.unwrap().status().as_u16(), 200);
        // An `_mget` given in `?source=`: 4 documents, and 3 tokens left.
        let url = format!("{}/products/_mget?source={}&source_content_type=application/json", e.es, urlencoding::encode(r#"{"ids":["1","2","3","4"]}"#));
        let r = send(reqwest::Method::GET, url, String::new()).await.unwrap();
        assert_eq!(r.status().as_u16(), 429, "3 tokens left can't pay for 4 documents");
        assert!(r.headers().contains_key("retry-after"));
        // The refused `_mget` was parsed: its admission stays paid, 2 tokens left. Blank lines are
        // empty headers: 2 searches, 2 tokens, and nothing left for another request.
        let blank = "{\"index\":\"products\"}\n{}\n\n{}\n".to_string();
        assert_eq!(send(reqwest::Method::POST, format!("{}/_msearch", e.es), blank).await.unwrap().status().as_u16(), 200, "2 searches, 2 tokens");
        assert_eq!(send(reqwest::Method::POST, format!("{}/products/_search", e.es), String::new()).await.unwrap().status().as_u16(), 429, "the refused _mget's admission stayed paid");
        // Each search is checked, an empty header's too; more than the key's 100 items is a 429.
        let big = e.post("/v1/search/clusters/shop/browser-keys", json!({"name": "big", "indices": ["products"], "rate_limit": {"per_minute": 10000}})).await["api_key"].as_str().unwrap().to_string();
        let as_big = |body: String| e.http.post(format!("{}/_msearch", e.es)).header("authorization", format!("ApiKey {big}")).header("content-type", "application/x-ndjson").body(body).send();
        let explained = "{\"index\":\"products\"}\n{}\n\n{\"explain\":true}\n".to_string();
        assert_eq!(as_big(explained).await.unwrap().status().as_u16(), 400);
        // Past 100 searches by its line count, before any line is parsed: an unparseable line after
        // the cap still gets the item count's 429.
        let r = as_big(items(101) + "not json\n{\n").await.unwrap();
        let status = r.status().as_u16();
        let text = r.text().await.unwrap();
        assert!(status == 429 && text.contains("max_items"), "{status} {text}");

        // Running at once: a cluster of 8 permits gives browser keys 4. Four browser requests held
        // (as running requests hold their leases): the next browser request gets 429, the owner's
        // still runs.
        let (s, _) = e.call(reqwest::Method::PATCH, "/v1/search/clusters/shop", Some(json!({"max_in_flight": 8}))).await;
        assert_eq!(s, 200);
        let wide = e.post("/v1/search/clusters/shop/browser-keys", json!({"name": "wide", "indices": ["products"], "limits": {"max_concurrent": 10}})).await["api_key"].as_str().unwrap().to_string();
        let mut held = Vec::new();
        for _ in 0..4 {
            let mut r = search_es::EsRequest::new("GET", "/");
            r.headers.push(("authorization".into(), format!("ApiKey {wide}")));
            let Ok(lease) = e.control.node.enter_from(&r, None, search_server::Origin::Client("203.0.113.9".parse().unwrap())).await else { panic!("not admitted") };
            held.push(lease);
        }
        let (s, _) = as_key(&e, &wide, reqwest::Method::POST, "/products/_search", Some(json!({}))).await;
        assert_eq!(s, 429, "the cluster's browser permits are taken");
        let c = e.post("/v1/search/clusters/shop/password", json!({})).await;
        let (user, pw) = creds(&c);
        let (s, _) = e.es(&user, &pw, reqwest::Method::POST, "/products/_search", Some(json!({}))).await;
        assert_eq!(s, 200, "the owner's request isn't held back by browser keys");
        held.clear();
        let (s, _) = as_key(&e, &wide, reqwest::Method::POST, "/products/_search", Some(json!({}))).await;
        assert_eq!(s, 200);

        // At most 20 browser keys a cluster.
        let made = e.get("/v1/search/clusters/shop/browser-keys").await["keys"].as_array().unwrap().len();
        for i in made..20 {
            e.post("/v1/search/clusters/shop/browser-keys", json!({"name": format!("k{i}"), "indices": ["products"]})).await;
        }
        let (s, v) = e.call(reqwest::Method::POST, "/v1/search/clusters/shop/browser-keys", Some(json!({"name": "k20", "indices": ["products"]}))).await;
        assert_eq!(s, 409, "{v}");
    }
}

/// A regular API key of cluster `shop` with the browser key's filter (`public: true` on
/// `products`): document level security for a principal that isn't a browser key.
async fn filtered_api_key(e: &Env) -> String {
    use base64::Engine;
    let r = e
        .post(
            "/v1/search/clusters/shop/request",
            json!({"method": "POST", "path": "/_security/api_key", "body": {"name": "filtered", "role_descriptors": {"r": {"indices": [{"names": ["products"], "privileges": ["read"], "query": {"term": {"public": true}}}]}}}}),
        )
        .await;
    let v = body(&r);
    base64::engine::general_purpose::STANDARD.encode(format!("{}@shop:{}", v["id"].as_str().unwrap(), v["api_key"].as_str().unwrap()))
}

/// Keys and scopes beyond a request's own indices: whatever a request reads or writes on the
/// caller's behalf (lookups, term vectors, `_rank_eval`, ES|QL and SQL, enrich, connectors, a
/// reindex, an update) is authorized as the caller, document and field level security included.
#[tokio::test]
async fn reads_beyond_the_request_take_the_callers_privileges() {
    let e = env().await;

    // Lookups are authorized where they run, as the reader, whatever hides them from the body's
    // scan: a reader of `mine` reads nothing of `secret` through a `lookup` runtime field named
    // `document` or a terms lookup in an aggregation named `document` or `params`, nor through its
    // own API key's templated role query; an alias filter can't hold a lookup. A lookup into
    // `mine` still works. Both dialects, where they have the feature.
    {
        use base64::Engine;
        use reqwest::Method;
        let lookup = |index: &str| json!({"terms": {"n": {"index": index, "id": "1", "path": "ids"}}});
        for (name, flavor) in [("lk", "elasticsearch"), ("lk-os", "opensearch")] {
            let c = e.post("/v1/search/clusters", json!({"name": name, "flavor": flavor})).await;
            let (admin, pw) = creds(&c);
            let (role_path, role, user_path, user) = match flavor {
                "elasticsearch" => (
                    "/_security/role/m",
                    json!({"cluster": ["manage_own_api_key"], "indices": [{"names": ["mine", "mine-*"], "privileges": ["read", "manage"]}]}),
                    "/_security/user/ann",
                    json!({"password": "ann-password-1", "roles": ["m"]}),
                ),
                _ => (
                    "/_plugins/_security/api/roles/m",
                    json!({"index_permissions": [{"index_patterns": ["mine", "mine-*"], "allowed_actions": ["indices_all"]}]}),
                    "/_plugins/_security/api/internalusers/ann",
                    json!({"password": "Zq9#vLx2!pRt7mWk", "opendistro_security_roles": ["m"]}),
                ),
            };
            for (path, body) in [
                ("/secret/_doc/1?refresh=true", json!({"k": "a", "v": "hidden-value", "ids": ["1"]})),
                ("/mine", json!({"mappings": {"properties": {"k": {"type": "keyword"}, "n": {"type": "keyword"}}}})),
                ("/mine/_doc/1?refresh=true", json!({"k": "a", "n": "1", "ids": ["1"]})),
                (role_path, role),
                (user_path, user.clone()),
            ] {
                let (s, v) = e.es(&admin, &pw, Method::PUT, path, Some(body)).await;
                assert!(s == 200 || s == 201, "{name} {path}: {v}");
            }
            let ann = format!("ann@{name}");
            let ann_pw = user["password"].as_str().unwrap();
            let search = |body: Value| e.es(&ann, ann_pw, Method::POST, "/mine/_search", Some(body));
            let refused = |what: &str, s: u16, v: &Value| assert!(s >= 400 && !v.to_string().contains("hidden-value"), "{name} {what}: {s} {v}");

            let (s, v) = search(json!({"query": lookup("mine")})).await;
            assert_eq!((s, v["hits"]["total"]["value"].as_i64()), (200, Some(1)), "{name}: a lookup into the reader's own index: {v}");
            let (s, v) = search(json!({"query": lookup("_all")})).await;
            refused("a lookup into _all", s, &v);
            // The request cache holds no lookup's answer: the owner's cached aggregation isn't
            // served to a reader who may not make its lookup.
            let cached = json!({"size": 0, "aggs": {"params": {"filter": lookup("secret")}}});
            let (s, v) = e.es(&admin, &pw, Method::POST, "/mine/_search?request_cache=true", Some(cached.clone())).await;
            assert_eq!((s, v["aggregations"]["params"]["doc_count"].as_i64()), (200, Some(1)), "{name}: {v}");
            let (s, v) = e.es(&ann, ann_pw, Method::POST, "/mine/_search?request_cache=true", Some(cached)).await;
            refused("the owner's cached lookup", s, &v);
            // Nor through a `wrapper`, whose base64 query hides the lookup from the request's text.
            let wrapped = json!({"size": 0, "query": {"wrapper": {"query": base64::engine::general_purpose::STANDARD.encode(lookup("secret").to_string())}}});
            let (s, v) = e.es(&admin, &pw, Method::POST, "/mine/_search?request_cache=true", Some(wrapped.clone())).await;
            assert_eq!((s, v["hits"]["total"]["value"].as_i64()), (200, Some(1)), "{name}: {v}");
            let (s, v) = e.es(&ann, ann_pw, Method::POST, "/mine/_search?request_cache=true", Some(wrapped)).await;
            refused("the owner's cached wrapped lookup", s, &v);
            for agg in ["document", "params"] {
                let (s, v) = search(json!({"size": 0, "aggs": {agg: {"filter": lookup("secret")}}})).await;
                refused(&format!("an aggregation named {agg}"), s, &v);
            }
            let (s, v) = e.es(&ann, ann_pw, Method::PUT, "/mine/_alias/mine-f", Some(json!({"filter": lookup("secret")}))).await;
            assert_eq!((s, v["error"]["reason"].as_str()), (400, Some("failed to parse filter for alias [mine-f]")), "{name}: {v}");
            if flavor != "elasticsearch" {
                // OpenSearch's terms lookup by `query` is the reader's search of the index it names.
                let by_query = json!({"terms": {"n": {"index": "secret", "path": "v", "query": {"match_all": {}}}}});
                let (s, v) = search(json!({"size": 0, "aggs": {"params": {"filter": by_query}}})).await;
                refused("a terms lookup by query", s, &v);
                continue;
            }
            // A `more_like_this` document of the searched index is read under the search's document
            // level security, even for a role that grants searches alone: a hidden document lends
            // no terms (`2` would make `1` match).
            for (path, body) in [
                ("/pub", json!({"mappings": {"properties": {"body": {"type": "text"}, "public": {"type": "boolean"}}}})),
                ("/pub/_doc/1", json!({"public": true, "body": "alpha beta"})),
                ("/pub/_doc/3?refresh=true", json!({"public": true, "body": "beta gamma"})),
                ("/pub/_doc/2?refresh=true", json!({"public": false, "body": "alpha zeta"})),
                ("/_security/role/searcher", json!({"indices": [{"names": ["pub"], "privileges": ["indices:data/read/search*"], "query": {"term": {"public": true}}}]})),
                ("/_security/user/sam", json!({"password": "sam-password-1", "roles": ["searcher"]})),
            ] {
                let (s, v) = e.es(&admin, &pw, Method::PUT, path, Some(body)).await;
                assert!(s == 200 || s == 201, "{path}: {v}");
            }
            let sam = format!("sam@{name}");
            let like = |id: &str| json!({"query": {"more_like_this": {"fields": ["body"], "like": [{"_id": id}], "min_term_freq": 1, "min_doc_freq": 1}}});
            let (s, v) = e.es(&sam, "sam-password-1", Method::POST, "/pub/_search", Some(like("1"))).await;
            assert_eq!((s, v["hits"]["total"]["value"].as_i64()), (200, Some(1)), "a visible document's terms: {v}");
            let (s, v) = e.es(&sam, "sam-password-1", Method::POST, "/pub/_search", Some(like("2"))).await;
            assert_eq!((s, v["hits"]["total"]["value"].as_i64()), (200, Some(0)), "a hidden document lent its terms: {v}");
            // A lookup's name is checked as resolved: a failure store needs its own privilege, which
            // `read` on `mine-*` doesn't give.
            for (path, body) in [
                ("/_index_template/mine-ds", Some(json!({"index_patterns": ["mine-ds*"], "data_stream": {}, "template": {"data_stream_options": {"failure_store": {"enabled": true}}}}))),
                ("/_data_stream/mine-ds", None),
            ] {
                let (s, v) = e.es(&admin, &pw, Method::PUT, path, body).await;
                assert_eq!(s, 200, "{path}: {v}");
            }
            let (s, v) = search(json!({"query": lookup("mine-ds::failures")})).await;
            assert_eq!((s, v["error"]["type"].as_str()), (403, Some("security_exception")), "a failure store lookup: {v}");
            let runtime = json!({"runtime_mappings": {"document": {"type": "lookup", "target_index": "secret", "input_field": "k", "target_field": "k", "fetch_fields": ["v"]}}, "fields": ["document"]});
            let (s, v) = search(runtime).await;
            refused("a lookup runtime field named document", s, &v);
            let template = json!({"template": {"source": lookup("secret").to_string()}});
            let (s, k) = e.es(&ann, ann_pw, Method::POST, "/_security/api_key", Some(json!({"name": "t", "role_descriptors": {"r": {"indices": [{"names": ["mine"], "privileges": ["read"], "query": template}]}}}))).await;
            assert_eq!(s, 200, "{k}");
            let key = base64::engine::general_purpose::STANDARD.encode(format!("{}@{name}:{}", k["id"].as_str().unwrap(), k["api_key"].as_str().unwrap()));
            let (s, v) = as_key(&e, &key, Method::POST, "/mine/_search", Some(json!({}))).await;
            refused("a templated role query's lookup", s, &v);
            assert!(v.to_string().contains("terms query with terms lookup isn't supported as part of a role query"), "{v}");
            // However it's nested, a role query reads no other document: refused when stored, and
            // when a template renders it, a get (which evaluates it) fails too.
            let mlt = json!({"more_like_this": {"fields": ["k"], "like": [{"_index": "secret", "_id": "1"}], "min_term_freq": 1, "min_doc_freq": 1}});
            let role_key = |q: Value| e.es(&ann, ann_pw, Method::POST, "/_security/api_key", Some(json!({"name": "q", "role_descriptors": {"r": {"indices": [{"names": ["mine"], "privileges": ["read"], "query": q}]}}})));
            for q in [mlt.clone(), json!({"nested": {"path": "p", "query": lookup("secret")}})] {
                let (s, v) = role_key(q.clone()).await;
                assert_eq!(s, 400, "{q}: {v}");
            }
            let (s, k) = role_key(json!({"template": {"source": mlt.to_string()}})).await;
            assert_eq!(s, 200, "{k}");
            let key = base64::engine::general_purpose::STANDARD.encode(format!("{}@{name}:{}", k["id"].as_str().unwrap(), k["api_key"].as_str().unwrap()));
            let (s, v) = as_key(&e, &key, Method::GET, "/mine/_doc/1", None).await;
            refused("a get under a templated more_like_this role query", s, &v);
            assert!(v.to_string().contains("more_like_this query with documents isn't supported as part of a role query"), "{v}");
        }
    }

    // A reader of `tenant-a-*` reads no other index through term vectors or `_rank_eval`, on both
    // dialects: each `_mtermvectors` item is authorized on its own index (Elasticsearch's
    // `indices:data/read/mtv[shard]`), and the lookups of a rated request, verbatim or rendered
    // from a template, fail that request; `_rank_eval` searches only the indices its wildcards may
    // read, as a search does.
    {
        use reqwest::Method;
        let lookup = |index: &str| json!({"query": {"terms": {"n": {"index": index, "id": "1", "path": "ids"}}}});
        let template = json!({"templates": [{"id": "t", "template": {"source": lookup("{{i}}")}}], "requests": [{"id": "q", "template_id": "t", "params": {"i": "tenant-b"}, "ratings": []}], "metric": {"precision": {}}});
        for (name, flavor, role_path, role, user_path, user_body, reader) in [
            ("tv", "elasticsearch", "/_security/role/ta", json!({"indices": [{"names": ["tenant-a-*"], "privileges": ["read"]}]}), "/_security/user/ann", json!({"password": "ann-password-1", "roles": ["ta"]}), "ann"),
            (
                "tv-os",
                "opensearch",
                "/_plugins/_security/api/roles/ta",
                json!({"cluster_permissions": ["cluster_composite_ops_ro"], "index_permissions": [{"index_patterns": ["tenant-a-*"], "allowed_actions": ["read"]}]}),
                "/_plugins/_security/api/internalusers/ann",
                json!({"password": "Zq9#vLx2!pRt7mWk", "opendistro_security_roles": ["ta"]}),
                "ann",
            ),
        ] {
            let c = e.post("/v1/search/clusters", json!({"name": name, "flavor": flavor})).await;
            let (admin, pw) = creds(&c);
            for (path, body) in [
                ("/tenant-a-1/_doc/1?refresh=true", json!({"t": "alpha words", "n": 1})),
                ("/tenant-b/_doc/1?refresh=true", json!({"t": "secret words", "ids": ["1"]})),
                (role_path, role.clone()),
                (user_path, user_body.clone()),
            ] {
                let (s, v) = e.es(&admin, &pw, Method::PUT, path, Some(body)).await;
                assert!(s == 200 || s == 201, "{name} {path}: {v}");
            }
            let user = format!("{reader}@{name}");
            let user_pw = user_body["password"].as_str().unwrap();
            let es = |method: Method, path: &'static str, body: Option<Value>| e.es(&user, user_pw, method, path, body);

            let docs = json!({"docs": [{"_index": "tenant-a-1", "_id": "1", "fields": ["t"]}, {"_index": "tenant-b", "_id": "1", "fields": ["t"]}]});
            for path in ["/_mtermvectors", "/tenant-a-1/_mtermvectors"] {
                let (s, v) = es(Method::POST, path, Some(docs.clone())).await;
                assert_eq!((s, &v["docs"][0]["found"]), (200, &json!(true)), "{name} {path}: {v}");
                let refused = &v["docs"][1];
                assert!(refused["error"]["type"] == "security_exception" && refused.get("term_vectors").is_none(), "{name} {path}: {v}");
                assert!(refused["error"]["reason"].as_str().unwrap_or_default().contains("indices:data/read/mtv[shard]"), "{name} {path}: {v}");
            }
            assert_eq!(es(Method::GET, "/tenant-b/_termvectors/1", None).await.0, 403, "{name}");

            let verbatim = json!({"requests": [{"id": "q", "request": lookup("tenant-b"), "ratings": []}], "metric": {"precision": {}}});
            for body in [template.clone(), verbatim] {
                let (s, v) = es(Method::POST, "/tenant-a-1/_rank_eval", Some(body)).await;
                let error = &v["failures"]["q"]["error"];
                assert!(s == 200 && error["type"] == "security_exception" && v["details"] == json!({}), "{name}: {v}");
            }
            if flavor == "elasticsearch" {
                let all = json!({"requests": [{"id": "q", "request": {"query": {"match_all": {}}}, "ratings": []}], "metric": {"precision": {}}});
                let (s, v) = es(Method::POST, "/tenant-*/_rank_eval", Some(all)).await;
                let hits: Vec<&str> = v["details"]["q"]["hits"].as_array().map(|h| h.iter().filter_map(|h| h["hit"]["_index"].as_str()).collect()).unwrap_or_default();
                assert_eq!((s, hits), (200, vec!["tenant-a-1"]), "{v}");
            }
        }
    }

    // ES|QL and SQL read as their client: an API key limited to one index (what roll secrets hands
    // out) sees no other index through `FROM`, a wildcard, a lookup join or SQL, and a role's
    // document query applies to its rows.
    {
        let c = e.post("/v1/search/clusters", json!({"name": "q"})).await;
        let (user, pw) = creds(&c);
        for (idx, doc) in [("notes", json!({"k": "a", "team": "red"})), ("notes", json!({"k": "b", "team": "blue"})), ("secrets", json!({"k": "a", "s": "x"}))] {
            let (s, v) = e.es(&user, &pw, reqwest::Method::POST, &format!("/{idx}/_doc?refresh=true"), Some(doc)).await;
            assert_eq!(s, 201, "{v}");
        }
        let (s, v) = e.es(&user, &pw, reqwest::Method::PUT, "/secrets/_settings", Some(json!({"index.mode": "lookup"}))).await;
        let _ = (s, v);
        let role = json!({"name": "notes-only", "role_descriptors": {"r": {"indices": [{"names": ["notes"], "privileges": ["read"], "query": {"term": {"team.keyword": "red"}}}]}}});
        let (s, k) = e.es(&user, &pw, reqwest::Method::POST, "/_security/api_key", Some(role)).await;
        assert_eq!(s, 200, "{k}");
        // The cluster is named in the key (as the control plane's keys are): `<id>@<cluster>:<key>`.
        let raw = format!("{}@q:{}", k["id"].as_str().unwrap(), k["api_key"].as_str().unwrap());
        let header = format!("ApiKey {}", base64::Engine::encode(&base64::engine::general_purpose::STANDARD, raw));
        let ask = |path: &'static str, body: Value| {
            let (url, http, h) = (format!("{}{path}", e.es), e.http.clone(), header.clone());
            async move {
                let r = http.post(url).header("Authorization", h).json(&body).send().await.unwrap();
                let s = r.status().as_u16();
                (s, r.json::<Value>().await.unwrap_or(Value::Null))
            }
        };
        // Its own index: only the documents its role query lets through.
        let (s, v) = ask("/_query", json!({"query": "FROM notes | KEEP k"})).await;
        assert_eq!((s, v["values"].clone()), (200, json!([["a"]])), "{v}");
        for q in ["FROM secrets", "FROM notes,secrets"] {
            let (s, v) = ask("/_query", json!({"query": q})).await;
            assert!(s == 400 || s == 403, "{q}: {s} {v}");
            assert!(!v.to_string().contains("\"x\""), "{q} leaked a document: {v}");
        }
        let (s, v) = ask("/_query", json!({"query": "FROM *"})).await;
        assert_eq!(s, 200, "{v}");
        assert!(!v.to_string().contains("\"x\""), "a wildcard reached another index: {v}");
        let (s, v) = ask("/_query", json!({"query": "FROM notes | LOOKUP JOIN secrets ON k"})).await;
        assert!(!v.to_string().contains("\"x\""), "a lookup join reached another index: {s} {v}");
        let (s, v) = ask("/_sql?format=json", json!({"query": "SELECT * FROM secrets"})).await;
        assert!(s == 400 || s == 403, "SQL: {s} {v}");
        let (s, v) = ask("/_sql?format=json", json!({"query": "SELECT k FROM notes"})).await;
        assert_eq!((s, v["rows"].clone()), (200, json!([["a"]])), "{v}");
    }

    // Field level security: a role that hides `secret` lets no read path give its content out
    // (Elasticsearch filters every one through the same field permissions). Each probe is a
    // request a user of that role may send; none may answer with the hidden value.
    {
        let c = e.post("/v1/search/clusters", json!({"name": "fls"})).await;
        let (owner, pw) = creds(&c);
        let mapping = json!({"mappings": {"properties": {
            "name": {"type": "text", "term_vector": "with_positions_offsets", "fields": {"raw": {"type": "keyword"}}},
            "secret": {"type": "text", "term_vector": "with_positions_offsets", "fields": {"raw": {"type": "keyword"}}},
            "tags": {"type": "nested", "properties": {"secret": {"type": "keyword"}, "name": {"type": "keyword"}}},
            "suggest": {"type": "completion"}
        }}});
        let (s, v) = e.es(&owner, &pw, reqwest::Method::PUT, "/docs", Some(mapping)).await;
        assert_eq!(s, 200, "{v}");
        let doc = json!({"name": "alpha zebra", "secret": "zebra topsecretvalue", "tags": [{"secret": "topsecretvalue", "name": "t"}], "suggest": "alpha"});
        let (s, v) = e.es(&owner, &pw, reqwest::Method::PUT, "/docs/_doc/1?refresh=true", Some(doc)).await;
        assert_eq!(s, 201, "{v}");
        let role = json!({"indices": [{"names": ["docs"], "privileges": ["read", "view_index_metadata"], "field_security": {"grant": ["*"], "except": ["secret", "secret.*", "tags.secret"]}}]});
        assert_eq!(e.es(&owner, &pw, reqwest::Method::PUT, "/_security/role/no_secret", Some(role)).await.0, 200);
        let user = json!({"password": "reader-password-1", "roles": ["no_secret"]});
        assert_eq!(e.es(&owner, &pw, reqwest::Method::PUT, "/_security/user/reader", Some(user)).await.0, 200);
        let probes: Vec<(&str, reqwest::Method, &str, Option<Value>)> = vec![
            ("search _source", reqwest::Method::POST, "/docs/_search", Some(json!({}))),
            ("get", reqwest::Method::GET, "/docs/_doc/1", None),
            ("fields *", reqwest::Method::POST, "/docs/_search", Some(json!({"fields": ["*"]}))),
            ("docvalue_fields", reqwest::Method::POST, "/docs/_search", Some(json!({"docvalue_fields": ["secret.raw"]}))),
            ("query on it", reqwest::Method::POST, "/docs/_search", Some(json!({"query": {"match": {"secret": "topsecretvalue"}}}))),
            ("highlight", reqwest::Method::POST, "/docs/_search", Some(json!({"query": {"match": {"name": "zebra"}}, "highlight": {"require_field_match": false, "fields": {"*": {}}}}))),
            ("highlight named", reqwest::Method::POST, "/docs/_search", Some(json!({"query": {"match": {"name": "zebra"}}, "highlight": {"require_field_match": false, "fields": {"secret": {}}}}))),
            ("script_fields doc", reqwest::Method::POST, "/docs/_search", Some(json!({"script_fields": {"x": {"script": "doc['secret.raw'].size() > 0 ? doc['secret.raw'].value : ''"}}}))),
            ("script_fields _source", reqwest::Method::POST, "/docs/_search", Some(json!({"script_fields": {"x": {"script": "params._source.secret"}}}))),
            ("runtime field", reqwest::Method::POST, "/docs/_search", Some(json!({"runtime_mappings": {"x": {"type": "keyword", "script": "emit(params._source.secret)"}}, "fields": ["x"]}))),
            ("runtime field agg", reqwest::Method::POST, "/docs/_search", Some(json!({"size": 0, "runtime_mappings": {"x": {"type": "keyword", "script": "emit(params._source.secret)"}}, "aggs": {"a": {"terms": {"field": "x"}}}}))),
            ("terms agg", reqwest::Method::POST, "/docs/_search", Some(json!({"size": 0, "aggs": {"a": {"terms": {"field": "secret.raw"}}}}))),
            ("nested inner_hits", reqwest::Method::POST, "/docs/_search", Some(json!({"query": {"nested": {"path": "tags", "query": {"match_all": {}}, "inner_hits": {}}}}))),
            ("term suggester", reqwest::Method::POST, "/docs/_search", Some(json!({"suggest": {"s": {"text": "topsecretvalu", "term": {"field": "secret"}}}}))),
            ("termvectors", reqwest::Method::GET, "/docs/_termvectors/1?fields=secret", None),
            ("termvectors all", reqwest::Method::GET, "/docs/_termvectors/1", None),
            ("mtermvectors", reqwest::Method::POST, "/_mtermvectors", Some(json!({"docs": [{"_index": "docs", "_id": "1", "fields": ["secret"]}]}))),
            ("explain", reqwest::Method::POST, "/docs/_explain/1", Some(json!({"query": {"match": {"name": "zebra"}}}))),
            ("mget", reqwest::Method::POST, "/_mget", Some(json!({"docs": [{"_index": "docs", "_id": "1"}]}))),
            ("esql", reqwest::Method::POST, "/_query", Some(json!({"query": "FROM docs"}))),
            ("sql", reqwest::Method::POST, "/_sql?format=json", Some(json!({"query": "SELECT * FROM docs"}))),
            ("count by it", reqwest::Method::POST, "/docs/_count", Some(json!({"query": {"term": {"secret.raw": "zebra topsecretvalue"}}}))),
            ("sort script", reqwest::Method::POST, "/docs/_search", Some(json!({"sort": {"_script": {"type": "string", "script": "params._source.secret", "order": "asc"}}}))),
        ];
        // The reader reads the document (its visible fields), so a probe that answers says something.
        let (s, v) = e.es("reader@fls", "reader-password-1", reqwest::Method::POST, "/docs/_search", Some(json!({}))).await;
        assert_eq!((s, v["hits"]["hits"][0]["_source"]["name"].as_str()), (200, Some("alpha zebra")), "{v}");
        let mut leaks = Vec::new();
        for (name, method, path, body) in probes {
            let (s, v) = e.es("reader@fls", "reader-password-1", method, path, body).await;
            if v.to_string().contains("topsecretvalue") {
                leaks.push(format!("{name} ({s}): {}", v.to_string().chars().take(300).collect::<String>()));
            }
        }
        assert!(leaks.is_empty(), "{} read paths give the hidden field out:\n{}", leaks.len(), leaks.join("\n"));
        // Nor its name: field capabilities and mappings list only what the reader may see.
        for path in ["/docs/_field_caps?fields=*", "/docs/_mapping", "/docs/_mapping/field/*"] {
            let (s, v) = e.es("reader@fls", "reader-password-1", reqwest::Method::GET, path, None).await;
            let text = v.to_string();
            assert_eq!(s, 200, "{path}: {v}");
            assert!(text.contains("\"name") && !text.contains("\"secret"), "{path} lists the hidden field: {text}");
        }
    }

    // Elasticsearch: what reads or writes beyond the request's own indices takes the caller's
    // privileges there. A local ES|QL `ENRICH` needs `monitor_enrich` (its policy's table is read
    // by the system); a connector aimed at another index takes only `manage_connector`, as in
    // Elasticsearch, and its syncs then write as whoever aimed it (so as them, refused where they
    // may not write); SQL's `SHOW TABLES` lists only what the caller may read.
    {
        use reqwest::Method;
        let c = e.post("/v1/search/clusters", json!({"name": "indirect"})).await;
        let (owner, pw) = creds(&c);
        for (m, path, body) in [
            (Method::PUT, "/tenant-a-1/_doc/1?refresh=true", json!({"t": "x"})),
            (Method::PUT, "/tenant-b-src/_doc/1?refresh=true", json!({"t": "x", "secret": "s-of-b"})),
            (Method::PUT, "/_enrich/policy/p", json!({"match": {"indices": "tenant-b-src", "match_field": "t", "enrich_fields": ["secret"]}})),
            (Method::POST, "/_enrich/policy/p/_execute", Value::Null),
            (Method::PUT, "/content-b/_doc/1?refresh=true", json!({"t": "keep"})),
            (Method::PUT, "/_connector/c1", json!({"index_name": "content-a", "service_type": "postgresql"})),
            (Method::PUT, "/_security/role/r", json!({"cluster": ["manage_connector"], "indices": [{"names": ["tenant-a-*", "content-a"], "privileges": ["all"]}]})),
            (Method::PUT, "/_security/user/u", json!({"password": "u-password-1", "roles": ["r"]})),
        ] {
            let (s, v) = e.es(&owner, &pw, m.clone(), path, Some(body).filter(|b| !b.is_null())).await;
            assert!(s < 300, "{m} {path}: {s} {v}");
        }
        let user = "u@indirect";
        let enrich = json!({"query": "FROM tenant-a-1 | ENRICH p ON t | KEEP secret"});
        let (s, v) = e.es(&owner, &pw, Method::POST, "/_query", Some(enrich.clone())).await;
        assert_eq!(s, 200, "{v}");
        let (s, v) = e.es(user, "u-password-1", Method::POST, "/_query", Some(enrich)).await;
        assert_eq!(s, 403, "{v}");
        assert!(v.to_string().contains("resolve_policy") && !v.to_string().contains("s-of-b"), "{v}");
        let syncs_as = || {
            let st = e.control.node.get_loaded("indirect").unwrap().cluster.state();
            st.metadata.xpack.get(search_es::xpack::entsearch::sync::RECORDS, "c1").and_then(|r| r.pointer(&["user", "username"]).cloned())
        };
        assert_eq!(syncs_as(), None, "aimed by the cluster's owner: its syncs run as the cluster's own");
        let (s, v) = e.es(user, "u-password-1", Method::PUT, "/_connector/c1/_index_name", Some(json!({"index_name": "content-b"}))).await;
        assert_eq!(s, 200, "aimed at another index: {v}");
        assert_eq!(syncs_as(), Some(search_es::json::Value::from("u")), "its syncs write as whoever aimed it");
        let (s, v) = e.es(user, "u-password-1", Method::PUT, "/_connector/c1", Some(json!({"index_name": "content-b", "is_native": false}))).await;
        assert_eq!(s, 200, "put again, aimed at another index: {v}");
        let (s, v) = e.es(user, "u-password-1", Method::POST, "/_sql?format=json", Some(json!({"query": "SHOW TABLES"}))).await;
        assert_eq!(s, 200, "{v}");
        let names: Vec<&str> = v["rows"].as_array().unwrap().iter().filter_map(|r| r[1].as_str()).collect();
        assert!(names.contains(&"tenant-a-1") && !names.contains(&"tenant-b-src") && !names.contains(&"content-b"), "{names:?}");
    }

    // A reindex reads its source as its caller searches it and writes each document as its caller
    // would: a data key on `tenant-a-*` copies within its indices only, on either flavor, whether
    // the other index is the source, the destination, or where a script moves a document. On
    // Elasticsearch, a role with `read` on the source and `write` on the destination reindexes
    // (no cluster privilege), and copies only what its document and field level security shows; its
    // `refresh=true` needs `maintenance` there, as on Elasticsearch.
    {
        let e = &e;
        let call = |k: &Value, m: reqwest::Method, path: &str, b: Option<Value>| {
            let path = path.to_string();
            let k = k.clone();
            async move {
                match k["api_key"].as_str() {
                    Some(key) => as_key(e, key, m, &path, b).await,
                    None => e.es(k["username"].as_str().unwrap(), k["password"].as_str().unwrap(), m, &path, b).await,
                }
            }
        };
        let reindex = |src: &str, dest: &str| json!({"source": {"index": src}, "dest": {"index": dest}});
        for flavor in ["elasticsearch", "opensearch"] {
            let name = format!("rx-{flavor}");
            let c = e.post("/v1/search/clusters", json!({"name": name, "flavor": flavor})).await;
            let owner = json!({"username": c["username"], "password": c["password"]});
            for (path, doc) in [("/tenant-a-1/_doc/1", json!({"t": "a"})), ("/tenant-b/_doc/1", json!({"t": "b"})), ("/.watcher-history-18-2026.11.25/_doc/1", json!({"w": 1}))] {
                let (s, v) = call(&owner, reqwest::Method::PUT, &format!("{path}?refresh=true"), Some(doc)).await;
                assert!(s < 300, "{flavor} {path}: {s} {v}");
            }
            let count = |index: &str| {
                let owner = owner.clone();
                let index = index.to_string();
                async move { call(&owner, reqwest::Method::GET, &format!("/{index}/_count"), None).await.1["count"].as_i64().unwrap_or(0) }
            };
            let key = e.post(&format!("/v1/search/clusters/{name}/keys"), json!({"name": "a", "access": "data", "indices": ["tenant-a-*"]})).await;
            let post = |p: &str, b: Value| call(&key, reqwest::Method::POST, p, Some(b));
            let (s, v) = post("/_reindex?refresh=true", reindex("tenant-b", "tenant-a-copy")).await;
            assert_eq!(s, 403, "{flavor}: reading tenant-b: {v}");
            let (s, v) = post("/_reindex?refresh=true", reindex("tenant-a-1", "tenant-b")).await;
            assert_eq!(s, 403, "{flavor}: writing tenant-b: {v}");
            let moved = json!({"source": {"index": "tenant-a-1"}, "dest": {"index": "tenant-a-moved"}, "script": {"source": "ctx._index = 'tenant-b'; ctx._id = 'x'"}});
            let (s, v) = post("/_reindex?refresh=true", moved).await;
            assert_eq!(s, 403, "{flavor}: a script's move into tenant-b: {v}");
            let deletes = json!({"source": {"index": "tenant-a-1"}, "dest": {"index": "tenant-b"}, "script": {"source": "ctx.op = 'delete'"}});
            let (s, v) = post("/_reindex?refresh=true", deletes).await;
            assert_eq!(s, 403, "{flavor}: a script's delete in tenant-b: {v}");
            assert_eq!(count("tenant-b").await, 1, "{flavor}: tenant-b untouched");
            // A restricted index: never read (Elasticsearch narrows the wildcard away, OpenSearch
            // refuses it), never written.
            let (s, v) = post("/_reindex?refresh=true", reindex(".watcher-history-*", "tenant-a-w")).await;
            assert!(s == 403 || (s == 200 && v["created"] == 0), "{flavor}: reading .watcher-history-*: {s} {v}");
            let (s, v) = post("/_reindex?refresh=true", reindex("tenant-a-1", ".watcher-history-18-2026.11.25")).await;
            assert_eq!(s, 403, "{flavor}: writing .watcher-history: {v}");
            assert_eq!(count("tenant-a-w").await, 0, "{flavor}");
            // Within its indices it reindexes.
            let (s, v) = post("/_reindex?refresh=true", reindex("tenant-a-1", "tenant-a-copy")).await;
            assert_eq!((s, &v["created"]), (200, &json!(1)), "{flavor}: {v}");
        }
        // Elasticsearch: `read` on the source with a document and a field restriction, `write` on
        // the destination.
        let name = "rx-elasticsearch";
        let request = format!("/v1/search/clusters/{name}/request");
        let console = |m: &str, p: &str, b: Value| e.post(&request, json!({"method": m, "path": p, "body": b}));
        let bulk = "{\"index\":{\"_index\":\"src\",\"_id\":\"1\"}}\n{\"title\":\"open\",\"public\":true,\"secret\":\"s1\"}\n\
                    {\"index\":{\"_index\":\"src\",\"_id\":\"2\"}}\n{\"title\":\"closed\",\"public\":false,\"secret\":\"s2\"}\n";
        assert_eq!(console("POST", "/_bulk?refresh=true", Value::String(bulk.into())).await["status"], 200);
        assert_eq!(console("PUT", "/dst", json!({})).await["status"], 200);
        let role = json!({"indices": [
            {"names": ["src"], "privileges": ["read"], "query": {"term": {"public": true}}, "field_security": {"grant": ["title", "public"]}},
            {"names": ["dst"], "privileges": ["write"]}
        ]});
        let r = console("POST", "/_security/api_key", json!({"name": "mover", "role_descriptors": {"r": role}})).await;
        let v = body(&r);
        use base64::Engine;
        let mover = json!({"api_key": base64::engine::general_purpose::STANDARD.encode(format!("{}@{name}:{}", v["id"].as_str().unwrap(), v["api_key"].as_str().unwrap()))});
        let (s, v) = call(&mover, reqwest::Method::POST, "/_reindex", Some(reindex("src", "dst"))).await;
        assert_eq!((s, &v["created"]), (200, &json!(1)), "only the visible document: {v}");
        // Its `refresh=true` refreshes as the caller, as Elasticsearch's does: `write` holds no
        // `maintenance`.
        let (s, v) = call(&mover, reqwest::Method::POST, "/_reindex?refresh=true", Some(reindex("src", "dst"))).await;
        assert!(s == 403 && v.to_string().contains("indices:admin/refresh"), "{s} {v}");
        let doc = body(&console("GET", "/dst/_doc/1", Value::Null).await);
        assert_eq!(doc["_source"], json!({"title": "open", "public": true}), "without the hidden field: {doc}");
    }

    // An update reads the whole document and writes it back, so where a key's document or field
    // level security restricts the index it isn't run (Elasticsearch 400, OpenSearch 500), in a
    // bulk request too. An update by query reads as the key: only the documents it sees, without
    // the fields it can't, which its write-back drops (as Elasticsearch's does).
    {
        use base64::Engine;
        let e = &e;
        e.post("/v1/search/clusters", json!({"name": "upd"})).await;
        let console = |m: &str, p: &str, b: Value| e.post("/v1/search/clusters/upd/request", json!({"method": m, "path": p, "body": b}));
        let bulk = "{\"index\":{\"_index\":\"x\",\"_id\":\"1\"}}\n{\"public\":true,\"note\":\"n1\",\"ssn\":\"111\"}\n\
                    {\"index\":{\"_index\":\"x\",\"_id\":\"2\"}}\n{\"public\":false,\"note\":\"n2\",\"ssn\":\"222\"}\n";
        assert_eq!(console("POST", "/_bulk?refresh=true", Value::String(bulk.into())).await["status"], 200);
        let key = |name: &str, grant: Value| {
            let name = name.to_string();
            async move {
                let mut g = json!({"names": ["x"], "privileges": ["read", "write"]});
                g.as_object_mut().unwrap().extend(grant.as_object().unwrap().clone());
                let v = body(&console("POST", "/_security/api_key", json!({"name": name, "role_descriptors": {"r": {"indices": [g]}}})).await);
                base64::engine::general_purpose::STANDARD.encode(format!("{}@upd:{}", v["id"].as_str().unwrap(), v["api_key"].as_str().unwrap()))
            }
        };
        let dls = key("dls", json!({"query": {"term": {"public": true}}})).await;
        let fls = key("fls", json!({"field_security": {"grant": ["public", "note"]}})).await;
        let doc = |id: &str| {
            let p = format!("/x/_doc/{id}");
            async move { body(&console("GET", &p, Value::Null).await)["_source"].clone() }
        };
        // A hidden document can't be made visible.
        let (s, v) = as_key(e, &dls, reqwest::Method::POST, "/x/_update/2", Some(json!({"script": "ctx._source.public = true"}))).await;
        assert_eq!((s, v["error"]["reason"].as_str()), (400, Some("Can't execute an update request if field or document level security is enabled")), "{v}");
        assert_eq!(doc("2").await["public"], false);
        // A hidden field can't be read into a visible one, by an update or a bulk update.
        let (s, v) = as_key(e, &fls, reqwest::Method::POST, "/x/_update/1", Some(json!({"script": "ctx._source.note = ctx._source.ssn"}))).await;
        assert_eq!(s, 400, "{v}");
        let item = "{\"update\":{\"_index\":\"x\",\"_id\":\"1\"}}\n{\"script\":\"ctx._source.note = ctx._source.ssn\"}\n";
        let r = e.http.post(format!("{}/_bulk", e.es)).header("authorization", format!("ApiKey {fls}")).header("content-type", "application/x-ndjson").body(item).send().await.unwrap();
        let v: Value = r.json().await.unwrap();
        assert_eq!(v["items"][0]["update"]["status"], 400, "{v}");
        assert_eq!(doc("1").await["note"], "n1");
        // An update by query sees what a search sees.
        let (s, v) = as_key(e, &fls, reqwest::Method::POST, "/x/_update_by_query", Some(json!({"script": "ctx._source.note = ctx._source.ssn"}))).await;
        assert_eq!((s, &v["updated"]), (200, &json!(2)), "{v}");
        assert_eq!(doc("1").await, json!({"public": true, "note": null}), "ssn never reaches a visible field");
        assert_eq!(console("POST", "/x/_refresh", Value::Null).await["status"], 200);
        let (s, v) = as_key(e, &dls, reqwest::Method::POST, "/x/_update_by_query", Some(json!({"script": "ctx._source.public = true"}))).await;
        assert_eq!((s, &v["updated"]), (200, &json!(1)), "only the visible document: {v}");
        assert_eq!(doc("2").await["public"], false);
    }
}

/// Documents through `/v1/search` and the per-index routes, durable across unloads, branches
/// and restarts; a branch's masking rewrites the segments it shares.
#[tokio::test]
async fn documents() {
    let e = env().await;

    {
        let c = e.post("/v1/search/clusters", json!({"name": "docs"})).await;
        let (user, pw) = creds(&c);
        // Bulk through the console: a string body is sent as is, as NDJSON.
        let bulk = "{\"index\":{\"_index\":\"books\",\"_id\":\"1\"}}\n{\"title\":\"the rust book\",\"year\":2018}\n{\"index\":{\"_index\":\"books\",\"_id\":\"2\"}}\n{\"title\":\"programming rust\",\"year\":2021}\n";
        let r = e.post("/v1/search/clusters/docs/request", json!({"method": "POST", "path": "/_bulk?refresh=true", "body": bulk})).await;
        assert_eq!(r["status"], 200, "{r}");
        assert_eq!(body(&r)["errors"], false, "{r}");
        // An Elasticsearch client indexes and searches.
        let (s, v) = e.es(&user, &pw, reqwest::Method::PUT, "/books/_doc/3?refresh=true", Some(json!({"title": "rust in action", "year": 2021}))).await;
        assert_eq!(s, 201, "{v}");
        assert_eq!(v["result"], "created");
        let (s, v) = e.es(&user, &pw, reqwest::Method::GET, "/books/_doc/1", None).await;
        assert_eq!((s, v["_source"]["title"].as_str()), (200, Some("the rust book")));
        // The indices listing reports the documents.
        let idx = e.get("/v1/search/clusters/docs/indices").await;
        assert_eq!(idx[0]["index"], "books");
        // Docs and sizes are the engine's (what `_stats` reports), unflushed writes included.
        assert_eq!(idx[0]["docs"], 3, "{idx}");
        assert_eq!(idx[0]["deleted_docs"], 0, "{idx}");
        assert!(idx[0]["size_bytes"].as_i64().unwrap() > 0, "{idx}");
        assert_eq!(idx[0]["size_bytes"], idx[0]["primary_size_bytes"], "{idx}");
        // A loaded cluster shows its live counts before metering has refreshed the catalog.
        let shown = e.get("/v1/search/clusters/docs").await;
        assert_eq!((shown["docs"].as_i64(), shown["indices"].as_i64()), (Some(3), Some(1)), "{shown}");
        let listed = e.get("/v1/search/clusters").await;
        let listed = listed.as_array().unwrap().iter().find(|c| c["name"] == "docs").unwrap().clone();
        assert_eq!((listed["docs"].as_i64(), listed["indices"].as_i64()), (Some(3), Some(1)), "{listed}");
        // Metering sees the documents: the cluster's figures, and a resident size above the base.
        e.control.sample().await.unwrap();
        let shown = e.get("/v1/search/clusters/docs").await;
        assert_eq!(shown["docs"], 3, "{shown}");
        assert_eq!(shown["indices"], 1, "{shown}");
        // Another tenant can't see them.
        let other = e.post("/v1/search/clusters", json!({"name": "other"})).await;
        let (ou, op) = creds(&other);
        let (s, v) = e.es(&ou, &op, reqwest::Method::GET, "/books/_doc/1", None).await;
        assert_eq!(s, 404, "{v}");
        assert_eq!(v["error"]["type"], "index_not_found_exception");
        let (s, v) = e.es(&user, &pw, reqwest::Method::POST, "/books/_search", Some(json!({"query": {"term": {"year": 2021}}}))).await;
        // The search APIs are being wired into search-es; until then they answer 501.
        if s != 501 {
            assert_eq!(s, 200, "{v}");
            assert_eq!(v["hits"]["total"]["value"], 2, "{v}");
            let mut ids: Vec<&str> = v["hits"]["hits"].as_array().unwrap().iter().map(|h| h["_id"].as_str().unwrap()).collect();
            ids.sort_unstable();
            assert_eq!(ids, ["2", "3"]);
            // Sorting on `_id` is refused, as in Elasticsearch 9.5.5 (no fielddata on `_id`).
            let (s, v) = e.es(&user, &pw, reqwest::Method::POST, "/books/_search", Some(json!({"sort": [{"_id": "asc"}]}))).await;
            assert_eq!((s, v["error"]["root_cause"][0]["type"].as_str()), (400, Some("illegal_argument_exception")), "{v}");
            // The console reaches the same search (what the dashboard's document browser sends).
            let r = e.post("/v1/search/clusters/docs/request", json!({"method": "POST", "path": "/books/_search", "body": {"query": {"query_string": {"query": "title:rust"}}, "from": 0, "size": 20, "track_total_hits": true}})).await;
            assert_eq!(r["status"], 200, "{r}");
            assert_eq!(body(&r)["hits"]["total"]["value"], 3, "{r}");
        }
        // The console sends JSON bodies byte for byte: `_source` keeps the client's key order.
        // (Written by hand: `json!` would sort the keys before they reach the API.)
        let raw = r#"{"method": "PUT", "path": "/books/_doc/9", "body": {"year": 1999, "title": "zz"}}"#;
        let r: Value = e.http.post(format!("{}/v1/search/clusters/docs/request", e.api)).header("content-type", "application/json").body(raw).send().await.unwrap().json().await.unwrap();
        assert_eq!(r["status"], 201, "{r}");
        let r = e.post("/v1/search/clusters/docs/request", json!({"method": "GET", "path": "/books/_doc/9"})).await;
        assert!(r["body"].as_str().unwrap().contains(r#""_source":{"year":1999,"title":"zz"}"#), "{r}");
        // Unloading bills the stay at the size measured from the engine (above the bare cluster).
        assert!(e.post("/v1/search/clusters/docs/unload", json!({})).await["unloaded"].as_bool().unwrap());
        let u = e.get("/v1/search/clusters/docs/usage").await;
        assert!(u["loaded_seconds"].as_i64().unwrap() >= 1, "{u}");
        assert!(u["peak_loaded_bytes"].as_i64().unwrap() > search_control::meter::LOADED_BASE_BYTES, "{u}");
    }

    // The per-index routes (what roll's permission catalogue and MCP tools map onto): each one
    // Elasticsearch operation, answering with its status and body.
    {
        e.post("/v1/search/clusters", json!({"name": "idx"})).await;
        let base = "/v1/search/clusters/idx/indices";
        let (s, v) = e.call(reqwest::Method::PUT, &format!("{base}/books"), Some(json!({"mappings": {"properties": {"title": {"type": "text"}}}}))).await;
        assert_eq!((s, &v["acknowledged"]), (200, &json!(true)), "{v}");
        let (s, v) = e.call(reqwest::Method::PUT, &format!("{base}/books/mapping"), Some(json!({"properties": {"year": {"type": "integer"}}}))).await;
        assert_eq!(s, 200, "{v}");
        let (s, v) = e.call(reqwest::Method::PUT, &format!("{base}/books/docs/1?refresh=true"), Some(json!({"title": "the rust book", "year": 2018}))).await;
        assert_eq!((s, v["result"].as_str()), (201, Some("created")), "{v}");
        let (s, v) = e.call(reqwest::Method::POST, &format!("{base}/books/docs?refresh=true"), Some(json!({"title": "rust in action", "year": 2021}))).await;
        assert_eq!(s, 201, "{v}");
        let bulk = "{\"index\":{\"_id\":\"3\"}}\n{\"title\":\"programming rust\",\"year\":2021}\n";
        let r = e.http.post(format!("{}{base}/books/bulk?refresh=true", e.api)).body(bulk).send().await.unwrap();
        let v: Value = r.json().await.unwrap();
        assert_eq!(v["errors"], false, "{v}");
        // A route names its index and reaches no other: not through a bulk line's `_index`, nor a
        // read's expression.
        e.call(reqwest::Method::PUT, &format!("{base}/secrets/docs/1?refresh=true"), Some(json!({"k": "v"}))).await;
        let sneaky = "{\"index\":{\"_index\":\"secrets\",\"_id\":\"2\"}}\n{\"k\":\"w\"}\n";
        let r = e.http.post(format!("{}{base}/books/bulk?refresh=true", e.api)).body(sneaky).send().await.unwrap();
        let v: Value = r.json().await.unwrap();
        assert_eq!((v["errors"].as_bool(), v["items"][0]["index"]["status"].as_i64()), (Some(true), Some(403)), "the item is denied, as Elasticsearch denies bulk items: {v}");
        let (s, v) = e.call(reqwest::Method::POST, &format!("{base}/books,secrets/search"), Some(json!({}))).await;
        assert_eq!((s, v["hits"]["total"]["value"].as_i64()), (200, Some(4)), "a scoped read names both: {v}");
        let (s, v) = e.call(reqwest::Method::POST, &format!("{base}/book*/search"), Some(json!({"size": 0}))).await;
        assert_eq!((s, v["hits"]["total"]["value"].as_i64()), (200, Some(3)), "{v}");
        let (s, v) = e.call(reqwest::Method::GET, &format!("{base}/secrets/docs/2"), None).await;
        assert_eq!((s, &v["found"]), (404, &json!(false)), "the bulk line didn't write: {v}");
        // Nor through a lookup inside the query (read as the caller, as Elasticsearch does).
        let lookup = |index: &str| json!({"query": {"terms": {"title": {"index": index, "id": "1", "path": "title"}}}});
        let (s, v) = e.call(reqwest::Method::POST, &format!("{base}/books/search"), Some(lookup("secrets"))).await;
        assert_eq!((s, v["error"]["type"].as_str()), (403, Some("security_exception")), "{v}");
        let (s, v) = e.call(reqwest::Method::POST, &format!("{base}/books/search"), Some(lookup("books"))).await;
        assert_eq!(s, 200, "a lookup in the route's own index: {v}");
        // However the body comes: pretty-printed, or in `?source=`.
        let pretty = serde_json::to_string_pretty(&lookup("secrets")).unwrap();
        let r = e.http.post(format!("{}{base}/books/search", e.api)).header("content-type", "application/json").body(pretty).send().await.unwrap();
        assert_eq!(r.status().as_u16(), 403);
        let source = urlencoding::encode(&lookup("secrets").to_string()).into_owned();
        let r = e.http.post(format!("{}{base}/books/search?source={source}&source_content_type=application/json", e.api)).send().await.unwrap();
        assert_eq!(r.status().as_u16(), 403);
        // Nor through an ingest pipeline that moves the document (the owner's, made in the console).
        let (s, v) = e.call(reqwest::Method::POST, "/v1/search/clusters/idx/request", Some(json!({"method": "PUT", "path": "/_ingest/pipeline/move", "body": {"processors": [{"set": {"field": "_index", "value": "secrets"}}]}}))).await;
        assert_eq!((s, v["status"].as_i64()), (200, Some(200)), "{v}");
        let (s, v) = e.call(reqwest::Method::PUT, &format!("{base}/books/docs/9?pipeline=move&refresh=true"), Some(json!({"k": "moved"}))).await;
        assert_eq!((s, v["error"]["type"].as_str()), (403, Some("security_exception")), "{v}");
        let (s, _) = e.call(reqwest::Method::GET, &format!("{base}/secrets/docs/9"), None).await;
        assert_eq!(s, 404, "nothing written where the pipeline pointed");
        let (s, v) = e.call(reqwest::Method::GET, &format!("{base}/books/docs/1"), None).await;
        assert_eq!((s, v["_source"]["year"].as_i64()), (200, Some(2018)), "{v}");
        let (s, v) = e.call(reqwest::Method::POST, &format!("{base}/books/search"), Some(json!({"query": {"term": {"year": 2021}}}))).await;
        assert_eq!((s, v["hits"]["total"]["value"].as_i64()), (200, Some(2)), "{v}");
        let (_, v) = e.call(reqwest::Method::GET, &format!("{base}/books"), None).await;
        assert_eq!(v["books"]["mappings"]["properties"]["year"]["type"], "integer", "{v}");
        let (_, v) = e.call(reqwest::Method::GET, &format!("{base}/books/mapping"), None).await;
        assert_eq!(v["books"]["mappings"]["properties"]["year"]["type"], "integer", "{v}");
        let (s, v) = e.call(reqwest::Method::POST, &format!("{base}/books/analyze"), Some(json!({"field": "title", "text": "Rust Book"}))).await;
        assert_eq!((s, v["tokens"].as_array().map(Vec::len)), (200, Some(2)), "{v}");
        let (s, v) = e.call(reqwest::Method::POST, &format!("{base}/books/delete_by_query?refresh=true"), Some(json!({"query": {"term": {"year": 2018}}}))).await;
        assert_eq!((s, v["deleted"].as_i64()), (200, Some(1)), "{v}");
        let (s, _) = e.call(reqwest::Method::DELETE, &format!("{base}/books/docs/3"), None).await;
        assert_eq!(s, 200);
        // Elasticsearch's own errors and statuses come through.
        let (s, v) = e.call(reqwest::Method::GET, &format!("{base}/books/docs/1"), None).await;
        assert_eq!((s, &v["found"]), (404, &json!(false)), "{v}");
        let (s, v) = e.call(reqwest::Method::GET, &format!("{base}/nope"), None).await;
        assert_eq!((s, v["error"]["type"].as_str()), (404, Some("index_not_found_exception")), "{v}");
        // A write names one index; `_` names are Elasticsearch's own APIs, not indices.
        assert_eq!(e.call(reqwest::Method::DELETE, &format!("{base}/books*"), None).await.0, 400);
        assert_eq!(e.call(reqwest::Method::GET, &format!("{base}/_all"), None).await.0, 400);
        let (s, _) = e.call(reqwest::Method::DELETE, &format!("{base}/books"), None).await;
        assert_eq!(s, 200);
    }

    // Masking a branch (roll previews: `_update_by_query`, then `only_expunge_deletes` with
    // `expunge_deletes_allowed: 0`) rewrites the segments it shares with its parent, so the old
    // values are gone from the branch's term dictionaries (`_terms_enum`, suggesters), while the
    // parent keeps them.
    {
        let c = e.post("/v1/search/clusters", json!({"name": "masked"})).await;
        let (user, pw) = creds(&c);
        let (s, _) = e.es(&user, &pw, reqwest::Method::PUT, "/people/_doc/1?refresh=true", Some(json!({"name": "Alice Example"}))).await;
        assert_eq!(s, 201);
        let b = e.post("/v1/search/clusters/masked/branches", json!({"name": "masked-b"})).await;
        let (bu, bp) = creds(&b);
        let terms = |u: String, p: String| {
            let e = &e;
            async move { e.es(&u, &p, reqwest::Method::POST, "/people/_terms_enum", Some(json!({"field": "name.keyword"}))).await.1["terms"].to_string() }
        };
        let mask = json!({"query": {"exists": {"field": "name"}}, "script": {"source": "ctx._source.name = '[masked]'"}});
        let (s, v) = e.es(&bu, &bp, reqwest::Method::POST, "/people/_update_by_query?conflicts=proceed&refresh=true", Some(mask)).await;
        assert_eq!(s, 200, "{v}");
        // Masked but not yet rewritten: the shared segment still holds the old term.
        assert!(terms(bu.clone(), bp.clone()).await.contains("Alice Example"));
        let (s, v) = e.es(&bu, &bp, reqwest::Method::PUT, "/people/_settings", Some(json!({"index.merge.policy.expunge_deletes_allowed": 0}))).await;
        assert_eq!(s, 200, "{v}");
        let (s, v) = e.es(&bu, &bp, reqwest::Method::POST, "/people/_forcemerge?only_expunge_deletes=true", None).await;
        assert_eq!(s, 200, "{v}");
        let branch = terms(bu, bp).await;
        assert!(!branch.contains("Alice Example") && branch.contains("[masked]"), "{branch}");
        assert!(terms(user, pw).await.contains("Alice Example"), "the parent keeps its documents");
    }

    // Documents are durable: acknowledged writes survive an unload (flush, recovery on wake), a
    // branch sees them, and so does a new node on the same object storage after a restart.
    {
        let c = e.post("/v1/search/clusters", json!({"name": "durable"})).await;
        let (user, pw) = creds(&c);
        let (s, v) = e.es(&user, &pw, reqwest::Method::PUT, "/notes/_doc/1?refresh=true", Some(json!({"text": "kept"}))).await;
        assert_eq!(s, 201, "{v}");
        assert!(e.post("/v1/search/clusters/durable/unload", json!({})).await["unloaded"].as_bool().unwrap());
        // An unload through the API records the asleep figures at once (no metering pass needed).
        let shown = e.get("/v1/search/clusters/durable").await;
        assert_eq!((shown["status"]["state"].as_str(), shown["indices"].as_i64(), shown["docs"].as_i64()), (Some("asleep"), Some(1), Some(1)), "{shown}");
        assert!(shown["stored_bytes"].as_i64().unwrap() > 0, "{shown}");
        let (s, v) = e.es(&user, &pw, reqwest::Method::GET, "/notes/_doc/1", None).await;
        assert_eq!((s, v["_source"]["text"].as_str()), (200, Some("kept")), "{v}");
        e.control.sample().await.unwrap();
        let shown = e.get("/v1/search/clusters/durable").await;
        assert!(shown["stored_bytes"].as_i64().unwrap() > 0, "{shown}");
        // A branch sees the parent's documents, and shows its figures from the start.
        let b = e.post("/v1/search/clusters/durable/branches", json!({"name": "durable-b"})).await;
        assert_eq!((b["indices"].as_i64(), b["docs"].as_i64()), (Some(1), Some(1)), "{b}");
        assert!(b["stored_bytes"].as_i64().unwrap() > 0, "{b}");
        let (bu, bp) = creds(&b);
        let (s, v) = e.es(&bu, &bp, reqwest::Method::GET, "/notes/_doc/1", None).await;
        assert_eq!((s, v["_source"]["text"].as_str()), (200, Some("kept")), "{v}");
        // Written, not refreshed, then the node stops: the WAL has it.
        let (s, v) = e.es(&user, &pw, reqwest::Method::PUT, "/notes/_doc/2", Some(json!({"text": "late"}))).await;
        assert_eq!(s, 201, "{v}");
        e.control.shutdown().await.unwrap();
        // A new node on another machine: the same catalog and object storage, an empty disk.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let es = format!("http://{}", listener.local_addr().unwrap());
        let mut cfg = e.cfg.clone();
        cfg.http_port = listener.local_addr().unwrap().port();
        cfg.home = e.home.with_extension("restarted");
        std::fs::create_dir_all(&cfg.home).unwrap();
        copy_catalog(&e.home, &cfg.home);
        let restarted_home = cfg.home.clone();
        let control = Control::new(cfg, e.objects.clone()).await.unwrap();
        tokio::spawn(search_server::serve(listener, control.node.clone(), search_server::ListenOptions::default()));
        let get = |id: &'static str| e.http.get(format!("{es}/notes/_doc/{id}")).basic_auth(&user, Some(&pw)).send();
        for (id, text) in [("1", "kept"), ("2", "late")] {
            let v: Value = get(id).await.unwrap().json().await.unwrap();
            assert_eq!(v["_source"]["text"], text, "{v}");
        }
        let r = e.http.get(format!("{es}/notes/_count")).basic_auth(&user, Some(&pw)).send().await.unwrap();
        assert_eq!(r.json::<Value>().await.unwrap()["count"], 2);
        control.shutdown().await.unwrap();
        let _ = std::fs::remove_dir_all(restarted_home);
    }
}

/// Keys and scopes: the credentials roll hands out (API keys, narrowed keys, an app's link, a
/// console grant) and the engine's own reach only their cluster and what they were given, and
/// stop at once when revoked; no header vouches for a caller.
#[tokio::test]
async fn keys_reach_only_what_they_were_given() {
    let e = env_with(|c| c.domain = Some("search.example.test".into())).await;

    // API keys a client gets instead of the cluster's password (roll secrets' managed links):
    // they search, and stop working once revoked; the password is untouched.
    {
        let c = e.post("/v1/search/clusters", json!({"name": "keys"})).await;
        let (user, pw) = creds(&c);
        let (s, _) = e.es(&user, &pw, reqwest::Method::PUT, "/notes/_doc/1?refresh=true", Some(json!({"t": "x"}))).await;
        assert_eq!(s, 201);
        let k = e.post("/v1/search/clusters/keys/keys", json!({"name": "roll secrets prod ES_KEY", "expires_in_s": 3600})).await;
        assert!(k["expires_at"].as_i64().is_some(), "{k}");
        let header = format!("ApiKey {}", k["api_key"].as_str().unwrap());
        let search = |h: String| {
            let url = format!("{}/notes/_count", e.es);
            let http = e.http.clone();
            async move { http.get(url).header("Authorization", h).send().await.unwrap().status().as_u16() }
        };
        assert_eq!(search(header.clone()).await, 200);
        let (s, _) = e.call(reqwest::Method::DELETE, &format!("/v1/search/clusters/keys/keys/{}", k["id"].as_str().unwrap()), None).await;
        assert_eq!(s, 204);
        assert_eq!(search(header).await, 401);
        let (s, _) = e.call(reqwest::Method::DELETE, &format!("/v1/search/clusters/keys/keys/{}", k["id"].as_str().unwrap()), None).await;
        assert_eq!(s, 404);
        // The cluster's own password still works.
        assert_eq!(e.es(&user, &pw, reqwest::Method::GET, "/notes/_count", None).await.0, 200);
        // A data key writes documents but can't make keys or users of its own.
        let d = e.post("/v1/search/clusters/keys/keys", json!({"name": "app", "access": "data"})).await;
        // The answer says which access it made (the default is admin).
        assert_eq!((d["access"].as_str(), k["access"].as_str()), (Some("data"), Some("admin")));
        let h = format!("ApiKey {}", d["api_key"].as_str().unwrap());
        let send = |m: reqwest::Method, path: &str, body: Value| {
            let r = e.http.request(m, format!("{}{path}", e.es)).header("Authorization", h.clone()).json(&body).send();
            async move { r.await.unwrap().status().as_u16() }
        };
        assert_eq!(send(reqwest::Method::PUT, "/notes/_doc/2", json!({"t": "y"})).await, 201);
        assert_eq!(send(reqwest::Method::POST, "/_security/api_key", json!({"name": "more"})).await, 403);
        assert_eq!(send(reqwest::Method::PUT, "/_security/user/x", json!({"password": "pw-pw-pw-pw", "roles": ["superuser"]})).await, 403);
        let (s, _) = e.call(reqwest::Method::POST, "/v1/search/clusters/keys/keys", Some(json!({"name": "x", "access": "root"}))).await;
        assert_eq!(s, 400);
    }

    // Keys narrowed by `indices` and `access`: `read` searches but writes nothing, `append` adds to
    // its data stream but reads nothing and writes nowhere else, and an OpenSearch-flavor `read`
    // user is held to its indices as well.
    {
        let e = &e;
        let c = e.post("/v1/search/clusters", json!({"name": "narrow"})).await;
        let (user, pw) = creds(&c);
        for (path, doc) in [("/products/_doc/1?refresh=true", json!({"t": "shoe"})), ("/private/_doc/1?refresh=true", json!({"t": "x"}))] {
            assert_eq!(e.es(&user, &pw, reqwest::Method::PUT, path, Some(doc)).await.0, 201);
        }
        let (s, v) = e.es(&user, &pw, reqwest::Method::PUT, "/_index_template/logs", Some(json!({"index_patterns": ["logs-*"], "data_stream": {}}))).await;
        assert_eq!(s, 200, "{v}");
        let key = |body: Value| async move { e.post("/v1/search/clusters/narrow/keys", body).await };
        let send = |k: &Value, m: reqwest::Method, path: &str, body: Option<Value>| {
            let mut r = e.http.request(m, format!("{}{path}", e.es)).header("Authorization", format!("ApiKey {}", k["api_key"].as_str().unwrap()));
            if let Some(b) = body {
                r = r.json(&b);
            }
            async move { r.send().await.unwrap().status().as_u16() }
        };
        let read = key(json!({"name": "web", "access": "read", "indices": ["prod*"]})).await;
        assert_eq!((read["access"].as_str(), &read["indices"]), (Some("read"), &json!(["prod*"])));
        assert_eq!(send(&read, reqwest::Method::POST, "/products/_search", Some(json!({}))).await, 200);
        assert_eq!(send(&read, reqwest::Method::PUT, "/products/_doc/2", Some(json!({"t": "y"}))).await, 403);
        assert_eq!(send(&read, reqwest::Method::POST, "/private/_search", Some(json!({}))).await, 403);
        let drain = key(json!({"name": "drain", "access": "append", "indices": ["logs-app"]})).await;
        assert_eq!(send(&drain, reqwest::Method::POST, "/logs-app/_doc?refresh=true", Some(json!({"@timestamp": "2026-11-21T00:00:00Z", "m": "hi"}))).await, 201);
        assert_eq!(send(&drain, reqwest::Method::POST, "/logs-app/_search", Some(json!({}))).await, 403);
        assert_eq!(send(&drain, reqwest::Method::POST, "/logs-other/_doc", Some(json!({"@timestamp": "2026-11-21T00:00:00Z"}))).await, 403);
        assert_eq!(send(&drain, reqwest::Method::PUT, "/products/_doc/3", Some(json!({"t": "z"}))).await, 403);
        let (_, v) = e.es(&user, &pw, reqwest::Method::GET, "/logs-app/_count", None).await;
        assert_eq!(v["count"], 1, "{v}");
        // A data key restricted to its indices.
        let data = key(json!({"name": "app", "access": "data", "indices": ["products"]})).await;
        assert_eq!(send(&data, reqwest::Method::PUT, "/products/_doc/4", Some(json!({"t": "w"}))).await, 201);
        assert_eq!(send(&data, reqwest::Method::PUT, "/private/_doc/4", Some(json!({"t": "w"}))).await, 403);
        // Templates are the whole cluster's (this one would match `private`): not a narrowed key's.
        assert_eq!(send(&data, reqwest::Method::PUT, "/_index_template/sneaky", Some(json!({"index_patterns": ["priv*"]}))).await, 403);
        for (bad, why) in [
            (json!({"name": "x", "access": "admin", "indices": ["a"]}), "admin"),
            (json!({"name": "x", "access": "append", "indices": ["logs-*"]}), "pattern"),
            (json!({"name": "x", "access": "append"}), "names its indices"),
            (json!({"name": "x", "access": "read", "indices": ["other:logs"]}), "remote"),
            (json!({"name": "x", "access": "read", "indices": [".security"]}), "start with"),
        ] {
            let (s, v) = e.call(reqwest::Method::POST, "/v1/search/clusters/narrow/keys", Some(bad.clone())).await;
            assert!(s == 400 && v.to_string().contains(why), "{bad}: {s} {v}");
        }
        // OpenSearch: a read user of its own, on its indices only.
        let c = e.post("/v1/search/clusters", json!({"name": "narrow-os", "flavor": "opensearch"})).await;
        let (user, pw) = creds(&c);
        for path in ["/products/_doc/1?refresh=true", "/private/_doc/1?refresh=true"] {
            assert_eq!(e.es(&user, &pw, reqwest::Method::PUT, path, Some(json!({"t": "x"}))).await.0, 201);
        }
        let k = e.post("/v1/search/clusters/narrow-os/keys", json!({"name": "web", "access": "read", "indices": ["products"]})).await;
        let (ku, kp) = (k["username"].as_str().unwrap(), k["password"].as_str().unwrap());
        assert_eq!(e.es(ku, kp, reqwest::Method::POST, "/products/_search", Some(json!({}))).await.0, 200);
        assert_eq!(e.es(ku, kp, reqwest::Method::PUT, "/products/_doc/2", Some(json!({"t": "y"}))).await.0, 403);
        assert_eq!(e.es(ku, kp, reqwest::Method::POST, "/private/_search", Some(json!({}))).await.0, 403);
    }

    // An API key made anywhere but the cluster's own host (the shared address, roll's console)
    // answers an `encoded` that names its cluster (`<id>@<cluster>:<secret>`), so a copied value
    // works at the shared address as at the cluster's own host; made at its own host it's
    // Elasticsearch's. No other cluster, and no other cluster's host, accepts it.
    {
        use base64::Engine;
        let (user, pw) = creds(&e.post("/v1/search/clusters", json!({"name": "shop"})).await);
        let (_, opw) = creds(&e.post("/v1/search/clusters", json!({"name": "other"})).await);
        let r = e.post("/v1/search/clusters/shop/request", json!({"method": "POST", "path": "/_security/api_key", "body": {"name": "app"}})).await;
        let k = body(&r);
        let (id, secret, encoded) = (k["id"].as_str().unwrap(), k["api_key"].as_str().unwrap(), k["encoded"].as_str().unwrap());
        let b64 = |s: String| base64::engine::general_purpose::STANDARD.encode(s);
        assert_eq!(encoded, b64(format!("{id}@shop:{secret}")));
        let auth = |key: String, host: Option<&'static str>| {
            let mut r = e.http.get(format!("{}/_security/_authenticate", e.es)).header("authorization", format!("ApiKey {key}"));
            if let Some(h) = host {
                r = r.header("host", h);
            }
            async move { r.send().await.unwrap().status().as_u16() }
        };
        let (shop, other) = (Some("shop.search.example.test"), Some("other.search.example.test"));
        // At the shared address and the cluster's own host, with the cluster's own credentials.
        let made_at = |host: Option<&'static str>| {
            let mut r = e.http.post(format!("{}/_security/api_key", e.es)).basic_auth(&user, Some(&pw)).json(&json!({"name": "copied"}));
            if let Some(h) = host {
                r = r.header("host", h);
            }
            async move {
                let k: Value = r.send().await.unwrap().json().await.unwrap();
                let (id, secret) = (k["id"].as_str().unwrap().to_string(), k["api_key"].as_str().unwrap().to_string());
                (k["encoded"].as_str().unwrap().to_string(), id, secret)
            }
        };
        let (shared, sid, ssecret) = made_at(None).await;
        assert_eq!(shared, b64(format!("{sid}@shop:{ssecret}")));
        let (own, oid, osecret) = made_at(shop).await;
        assert_eq!(own, b64(format!("{oid}:{osecret}")));
        // The shared address: the qualified key only (a bare id names no cluster there).
        assert_eq!(auth(encoded.to_string(), None).await, 200);
        assert_eq!(auth(b64(format!("{id}:{secret}")), None).await, 401);
        assert_eq!(auth(b64(format!("{id}@other:{secret}")), None).await, 401);
        // The cluster's own host: bare or its own qualifier; another cluster's host: neither.
        assert_eq!(auth(encoded.to_string(), shop).await, 200);
        assert_eq!(auth(b64(format!("{id}:{secret}")), shop).await, 200);
        assert_eq!(auth(encoded.to_string(), other).await, 401);
        assert_eq!(auth(b64(format!("{id}:{secret}")), other).await, 401);
        // Host names are case-insensitive.
        assert_eq!(auth(encoded.to_string(), Some("Shop.Search.Example.test")).await, 200);
        // Another cluster's own token at this one's host: refused, not run on the other cluster.
        let r = e.http.post(format!("{}/_security/api_key", e.es)).header("host", "shop.search.example.test").bearer_auth(format!("other_{opw}")).json(&json!({"name": "x"})).send().await.unwrap();
        assert_eq!(r.status().as_u16(), 401);
    }

    // A switch to OpenSearch doesn't let Elasticsearch's credentials in: an API key, an access token
    // and a key of roll's get 401. Revoking roll's key meanwhile holds across the switch back.
    {
        use reqwest::Method;
        let c = e.post("/v1/search/clusters", json!({"name": "flip", "idle_timeout_s": 0})).await;
        let (u, p) = creds(&c);
        let b64 = |s: String| base64::Engine::encode(&base64::engine::general_purpose::STANDARD, s);
        assert_eq!(e.es(&u, &p, Method::PUT, "/_security/user/alice", Some(json!({"password": "alicepw1", "roles": ["superuser"]}))).await.0, 200);
        let (_, k) = e.es(&u, &p, Method::POST, "/_security/api_key", Some(json!({"name": "mine"}))).await;
        let user_key = format!("ApiKey {}", b64(format!("{}@flip:{}", k["id"].as_str().unwrap(), k["api_key"].as_str().unwrap())));
        let (_, t) = e.es(&u, &p, Method::POST, "/_security/oauth2/token", Some(json!({"grant_type": "password", "username": "alice", "password": "alicepw1"}))).await;
        let token = format!("Bearer {}", t["access_token"].as_str().unwrap_or_else(|| panic!("{t}")));
        let roll = e.post("/v1/search/clusters/flip/keys", json!({"name": "leaked"})).await;
        let roll_key = format!("ApiKey {}", roll["api_key"].as_str().unwrap());
        let status = |auth: String| {
            let r = e.http.get(format!("{}/_security/_authenticate", e.es)).header("host", "flip.search.example.test").header("authorization", auth).send();
            async move { r.await.unwrap().status().as_u16() }
        };
        let switch = |flavor: &'static str| {
            let e = &e;
            let (u, p) = (u.clone(), p.clone());
            async move {
                let (s, v) = e.call(Method::PATCH, "/v1/search/clusters/flip", Some(json!({"flavor": flavor}))).await;
                assert_eq!(s, 200, "{v}");
                let deadline = std::time::Instant::now() + Duration::from_secs(10);
                while (e.es(&u, &p, Method::GET, "/", None).await.1["version"]["distribution"] == "opensearch") != (flavor == "opensearch") {
                    assert!(std::time::Instant::now() < deadline, "not {flavor} yet");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        };
        for auth in [&user_key, &token, &roll_key] {
            assert_eq!(status(auth.clone()).await, 200, "the premise: {auth}");
        }
        switch("opensearch").await;
        for auth in [&user_key, &token, &roll_key] {
            assert_eq!(status(auth.clone()).await, 401, "{auth} on OpenSearch");
        }
        // A client's say-so isn't roll's: the header is dropped on the public port, so this looks
        // for a user of the key's id and finds none, and the key is left as it is.
        let r = e.http.delete(format!("{}/_plugins/_security/api/internalusers/{}", e.es, k["id"].as_str().unwrap())).basic_auth(&u, Some(&p)).header(search_es::xpack::security::DORMANT_KEY_HEADER, "true").send().await.unwrap();
        assert_eq!(r.status().as_u16(), 404, "{}", r.text().await.unwrap_or_default());
        let (s, v) = e.call(Method::DELETE, &format!("/v1/search/clusters/flip/keys/{}", roll["id"].as_str().unwrap()), None).await;
        assert!(s < 300, "revoking an Elasticsearch key on OpenSearch: {s} {v}");
        // A data user's `_cat/shards` on OpenSearch answers for what it may see, hidden indices
        // (the security index) left out, rather than refusing it.
        let os = e.post("/v1/search/clusters/flip/keys", json!({"name": "os-data", "access": "data"})).await;
        let r = e.http.get(format!("{}/_cat/shards?format=json", e.es)).basic_auth(os["username"].as_str().unwrap(), os["password"].as_str()).send().await.unwrap();
        let (s, body) = (r.status().as_u16(), r.text().await.unwrap_or_default());
        assert!(s == 200 && !body.contains("opendistro_security"), "{s} {body}");
        switch("elasticsearch").await;
        assert_eq!(status(roll_key).await, 401, "revoked on OpenSearch, still revoked");
        assert_eq!(status(user_key).await, 200, "a key nobody revoked works again");
    }

    // An app's link to a cluster gets a credential of its own (apps' `Resources::link`): it reads and
    // writes the data, can't manage the cluster's security, and stops working once revoked: an API
    // key on an Elasticsearch-flavor cluster, an internal user of OpenSearch Security on an
    // OpenSearch-flavor one (which has no API keys).
    {
        for (name, flavor) in [("es-link", "elasticsearch"), ("os-link", "opensearch")] {
            e.post("/v1/search/clusters", json!({"name": name, "flavor": flavor})).await;
            let cred = e.control.mint_link(name, "svc_1").await.unwrap();
            let vars: std::collections::HashMap<_, _> = cred.vars.iter().cloned().collect();
            let send = |method: reqwest::Method, path: &str, body: Option<Value>| {
                let mut r = match (vars.get("ELASTICSEARCH_URL"), vars.get("OPENSEARCH_URL")) {
                    (Some(u), _) => e.http.request(method, format!("{}{path}", e.es)).header("Host", host_of(u)).header("Authorization", format!("ApiKey {}", vars["ELASTICSEARCH_API_KEY"])),
                    (_, Some(u)) => {
                        let parsed = reqwest::Url::parse(u).unwrap();
                        let user = urlencoding::decode(parsed.username()).unwrap().into_owned();
                        let pw = urlencoding::decode(parsed.password().unwrap()).unwrap().into_owned();
                        e.http.request(method, format!("{}{path}", e.es)).basic_auth(user, Some(pw))
                    }
                    _ => panic!("no URL in {vars:?}"),
                };
                if let Some(b) = body {
                    r = r.json(&b);
                }
                async move { r.send().await.unwrap().status().as_u16() }
            };
            assert_eq!(send(reqwest::Method::PUT, "/items/_doc/1?refresh=true", Some(json!({"n": 1}))).await, 201, "{name}");
            assert_eq!(send(reqwest::Method::GET, "/items/_doc/1", None).await, 200, "{name}");
            let (path, user) = match flavor {
                "opensearch" => ("/_plugins/_security/api/internalusers/intruder", json!({"password": "correcthorsebattery", "opendistro_security_roles": ["all_access"]})),
                _ => ("/_security/user/intruder", json!({"password": "intruder-pass-1", "roles": ["superuser"]})),
            };
            assert_eq!(send(reqwest::Method::PUT, path, Some(user)).await, 403, "{name}: no security");
            e.control.revoke_link(name, &cred.kept).await.unwrap();
            assert_eq!(send(reqwest::Method::GET, "/items/_doc/1", None).await, 401, "{name}: revoked");
            e.control.revoke_link(name, &cred.kept).await.unwrap();
        }
        // The keys route on an OpenSearch-flavor cluster (roll secrets): an internal user of its own,
        // the data role, removed on DELETE, and refused once its expiry passes.
        let as_user = |u: &str, p: &str, method: reqwest::Method, path: &str, body: Option<Value>| {
            let mut r = e.http.request(method, format!("{}{path}", e.es)).basic_auth(u, Some(p));
            if let Some(b) = body {
                r = r.json(&b);
            }
            async move { r.send().await.unwrap().status().as_u16() }
        };
        let k = e.post("/v1/search/clusters/os-link/keys", json!({"name": "worker", "access": "data"})).await;
        assert!(k.get("api_key").is_none(), "{k}");
        let (u, p) = (k["username"].as_str().unwrap().to_string(), k["password"].as_str().unwrap().to_string());
        assert_eq!(as_user(&u, &p, reqwest::Method::PUT, "/items/_doc/2", Some(json!({"n": 2}))).await, 201);
        assert_eq!(as_user(&u, &p, reqwest::Method::PUT, "/_plugins/_security/api/internalusers/x", Some(json!({"password": "correcthorsebattery"}))).await, 403);
        let (s, _) = e.call(reqwest::Method::DELETE, &format!("/v1/search/clusters/os-link/keys/{}", k["id"].as_str().unwrap()), None).await;
        assert_eq!(s, 204);
        assert_eq!(as_user(&u, &p, reqwest::Method::GET, "/items/_doc/2", None).await, 401, "removed");
        let (s, _) = e.call(reqwest::Method::DELETE, "/v1/search/clusters/os-link/keys/admin", None).await;
        assert_eq!(s, 404, "the keys route removes only users it made");
        // An expiring key: the user carries the expiry the route answered, and once that moment has
        // passed it is refused. No clock is waited on: the expiry is moved into the past instead.
        let k = e.post("/v1/search/clusters/os-link/keys", json!({"name": "brief", "expires_in_s": 3600})).await;
        let expires_at = k["expires_at"].as_i64().unwrap_or_else(|| panic!("no expires_at: {k}"));
        let (u, p) = (k["username"].as_str().unwrap().to_string(), k["password"].as_str().unwrap().to_string());
        assert_eq!(as_user(&u, &p, reqwest::Method::GET, "/items/_doc/2", None).await, 200);
        let user_path = format!("/_plugins/_security/api/internalusers/{}", k["id"].as_str().unwrap());
        let stored = body(&e.post("/v1/search/clusters/os-link/request", json!({"method": "GET", "path": user_path})).await);
        let at_ms: i64 = stored[k["id"].as_str().unwrap()]["attributes"]["roll_expires_at"].as_str().and_then(|v| v.parse().ok()).unwrap_or_else(|| panic!("{stored}"));
        assert_eq!(at_ms.div_euclid(1000), expires_at, "{stored}");
        let moved = e.post("/v1/search/clusters/os-link/request", json!({"method": "PATCH", "path": user_path, "body": [{"op": "replace", "path": "/attributes/roll_expires_at", "value": "1"}]})).await;
        assert_eq!(moved["status"], 200, "{moved}");
        assert_eq!(as_user(&u, &p, reqwest::Method::GET, "/items/_doc/2", None).await, 401, "expired");
    }

    // A grant's console request needs `reveal` on the cluster too when the API the cluster routes
    // it to answers or sets a credential (a new API key, a user's password); everything else,
    // whatever its path spells, needs only the route's `admin`.
    {
        let id = e.post("/v1/search/clusters", json!({ "name": "vault" })).await["id"].as_str().unwrap().to_string();
        let rules = |actions: Value| json!([{ "product": "search", "resources": [{ "id": id }], "actions": actions }]).to_string();
        let (admin, both) = (rules(json!({ "admin": "allow" })), rules(json!({ "admin": "allow", "reveal": "allow" })));
        let console = |grant: &str, method: &str, path: &str, body: Value| {
            let capable = if grant.contains("reveal") { "reveal" } else { "" };
            let req = e.http.post(format!("{}/v1/search/clusters/vault/request", e.api)).header("x-test-grant", grant).header("x-test-capable", capable).json(&json!({ "method": method, "path": path, "body": body }));
            async move {
                let r = req.send().await.unwrap();
                (r.status().as_u16(), r.json::<Value>().await.unwrap_or(Value::Null))
            }
        };
        assert_eq!(console(&admin, "GET", "/_cat/indices", Value::Null).await.0, 200);
        assert_eq!(console(&admin, "GET", "/enrollments/_search?q=api_key:x", Value::Null).await.0, 200, "an index and a query string named after a credential answer none");
        for (method, path, body) in [("POST", "/_security/api_key", json!({ "name": "k" })), ("PUT", "/_security/user/ann", json!({ "password": "a-long-password-1", "roles": [] }))] {
            let (s, v) = console(&admin, method, path, body.clone()).await;
            assert!(s == 403 && v["error"].as_str().is_some_and(|m| m.contains("needs reveal")), "{method} {path}: {s} {v}");
            let (s, v) = console(&both, method, path, body).await;
            assert_eq!((s, v["status"].as_u64()), (200, Some(200)), "{method} {path}: {v}");
        }
    }

    // Only the node says who a request authenticated as, on the request in process: no header
    // does (the old `x-roll-derived-key` and `x-roll-authenticated-user`, any case), whatever the
    // credentials beside it. And what it verified reaches the request's internal calls: a derived
    // key's search application search, rendered and run as the caller, is narrowed.
    {
        let c = e.post("/v1/search/clusters", json!({"name": "spoof"})).await;
        let (user, pw) = creds(&c);
        let path = format!("/v1/search/clusters/{}", c["id"].as_str().unwrap());
        let keys = format!("{path}/browser-keys");
        let bulk = [
            ("products", "1", json!({"tenant": "acme", "public": true})),
            ("products", "2", json!({"tenant": "globex", "public": true})),
            ("products", "3", json!({"tenant": "acme", "public": false})),
            ("other", "5", json!({"tenant": "acme", "public": true})),
        ]
        .iter()
        .map(|(i, id, d)| format!("{}\n{d}\n", json!({"index": {"_index": i, "_id": id}})))
        .collect::<String>();
        let r = e.post(&format!("{path}/request"), json!({"method": "POST", "path": "/_bulk?refresh=true", "body": bulk})).await;
        assert_eq!(r["status"], 200, "{r}");
        let app = json!({"indices": ["products"], "template": {
            "script": {"source": {"query": {"term": {"tenant.keyword": "{{t}}"}}}, "params": {"t": ""}},
            "dictionary": {"properties": {"t": {"type": "string"}}, "additionalProperties": false}}});
        let r = e.post(&format!("{path}/request"), json!({"method": "PUT", "path": "/_application/search_application/shop-search", "body": app})).await;
        assert!(r["status"].as_u64() < Some(300), "{r}");
        let parent = e.post(&keys, json!({"name": "saas", "application": "shop-search", "filter": {"term": {"public": true}}, "derivable": true})).await;
        let other = e.post(&keys, json!({"name": "other", "indices": ["other"]})).await;
        let pid = parent["id"].as_str().unwrap();
        let exp = unix_now() + 600;
        let acme = search_es::xpack::security::derived::sign(parent["signing_secret"].as_str().unwrap(), &json!({"key": pid, "cluster": "spoof", "exp": exp, "filter": {"term": {"tenant.keyword": "acme"}}}).to_string());

        // What a forger would claim: the parent, narrowed to nothing.
        let claim = json!({"key": pid, "auth": {"narrowing": {}}}).to_string();
        let forged = [("x-roll-derived-key", claim.as_str()), ("X-Roll-Derived-Key", claim.as_str()), ("x-roll-authenticated-user", "elastic"), ("X-Roll-Authenticated-User", "elastic")];
        let send = |auth: Option<(&str, String)>, header: (&str, &str), p: &str| {
            let mut r = e.http.post(format!("{}{p}", e.es)).header(header.0, header.1).json(&json!({}));
            r = match auth {
                Some(("basic", _)) => r.basic_auth(&user, Some(&pw)),
                Some((_, key)) => r.header("authorization", format!("ApiKey {key}")),
                None => r,
            };
            r.send()
        };
        let hits = |v: &Value| v["hits"]["hits"].as_array().map(|h| h.iter().filter_map(|x| x["_id"].as_str().map(str::to_string)).collect::<Vec<_>>());
        for header in forged {
            let r = send(None, header, "/products/_search").await.unwrap();
            assert_eq!(r.status().as_u16(), 401, "{header:?} alone");
            // Beside a browser key of another index: that key's own view.
            let key = other["api_key"].as_str().unwrap().to_string();
            assert_eq!(send(Some(("key", key.clone())), header, "/products/_search").await.unwrap().status().as_u16(), 403, "{header:?} with another index's key");
            let v: Value = send(Some(("key", key)), header, "/other/_search").await.unwrap().json().await.unwrap();
            assert_eq!(hits(&v), Some(vec!["5".to_string()]), "{header:?}: {v}");
            // Beside the cluster's own credentials: ignored, the owner reads everything.
            let v: Value = send(Some(("basic", String::new())), header, "/products/_search").await.unwrap().json().await.unwrap();
            assert_eq!(v["hits"]["total"]["value"], 3, "{header:?} with the owner's credentials: {v}");
        }

        // The application's search runs its template as the caller: the derived key's filter and the
        // parent's both hold there (as the owner it would find globex's document, and acme's hidden one).
        let run = |t: &str| {
            e.http
                .post(format!("{}/_application/search_application/shop-search/_search", e.es))
                .header("authorization", format!("ApiKey {acme}"))
                .json(&json!({ "params": { "t": t } }))
                .send()
        };
        for (t, want) in [("globex", vec![]), ("acme", vec!["1".to_string()])] {
            let r = run(t).await.unwrap();
            assert_eq!(r.status().as_u16(), 200, "t={t}");
            let v: Value = r.json().await.unwrap();
            assert_eq!(hits(&v), Some(want), "t={t}: {v}");
        }

        // A loopback remote is the cluster's own indices: a derived key's filter and its parent's
        // bound a read through it exactly as they bound the local one, and it reaches no index
        // the key doesn't (a loopback is never a way around a key).
        let nodes: Value = e.http.get(format!("{}/_nodes/_local", e.es)).basic_auth(&user, Some(&pw)).send().await.unwrap().json().await.unwrap();
        let me = nodes["nodes"].as_object().unwrap().values().next().unwrap()["transport_address"].as_str().unwrap().to_string();
        let r = e.http.put(format!("{}/_cluster/settings", e.es)).basic_auth(&user, Some(&pw)).json(&json!({"persistent": {"cluster.remote.me.seeds": [me]}})).send().await.unwrap();
        assert_eq!(r.status().as_u16(), 200);
        let by_index = e.post(&keys, json!({"name": "by-index", "indices": ["products"], "filter": {"term": {"public": true}}, "derivable": true})).await;
        let narrowed = search_es::xpack::security::derived::sign(
            by_index["signing_secret"].as_str().unwrap(),
            &json!({"key": by_index["id"], "cluster": "spoof", "exp": exp, "filter": {"term": {"tenant.keyword": "acme"}}}).to_string(),
        );
        let read = |api: &'static str, index: &'static str, body: Value| {
            let req = e.http.post(format!("{}/{index}/{api}", e.es)).header("authorization", format!("ApiKey {narrowed}")).json(&body);
            async move {
                let r = req.send().await.unwrap();
                let status = r.status().as_u16();
                (status, r.json::<Value>().await.unwrap_or(Value::Null))
            }
        };
        for index in ["products", "me:products"] {
            let (s, v) = read("_search", index, json!({})).await;
            assert_eq!((s, hits(&v)), (200, Some(vec!["1".to_string()])), "the derived key's search of {index}: {v}");
            let (s, v) = read("_count", index, json!({})).await;
            assert_eq!((s, v["count"].as_i64()), (200, Some(1)), "the derived key's count of {index}: {v}");
        }
        // Terms are enumerated only for a reader of every document, which a key with a filter
        // never is: none, on both names (and none of globex's).
        let enumerate = json!({"field": "tenant.keyword"});
        let (local, looped) = (read("_terms_enum", "products", enumerate.clone()).await, read("_terms_enum", "me:products", enumerate.clone()).await);
        assert_eq!((local.0, &local.1["terms"]), (200, &json!([])), "the derived key's terms: {}", local.1);
        assert_eq!((looped.0, &looped.1["terms"]), (200, &json!([])), "the derived key's terms through the loopback: {}", looped.1);
        // A browser key opens no scroll, through a loopback either.
        for index in ["products", "me:products"] {
            let (s, v) = read("_search?scroll=1m", index, json!({})).await;
            assert_eq!(s, 400, "a browser key's scroll of {index}: {v}");
        }
        // An index the key doesn't reach is refused by the gate, on both names.
        for (api, body) in [("_search", json!({})), ("_count", json!({})), ("_terms_enum", enumerate)] {
            for index in ["other", "me:other"] {
                let (s, v) = read(api, index, body.clone()).await;
                assert_eq!(s, 403, "{api} on {index}, which the key doesn't reach: {v}");
            }
        }
    }
}

/// Relevance tuning through `/v1/search`: a synonyms set a search then uses, a query ruleset that
/// pins a document, an index's settings (roll's suggestions on; a private setting refused) and
/// one document's explanation.
#[tokio::test]
async fn relevance_tuning_routes() {
    let e = env().await;
    let e = &e;
    e.post("/v1/search/clusters", json!({"name": "rel"})).await;
    let base = "/v1/search/clusters/rel";
    let call = |m: reqwest::Method, path: &str, body: Option<Value>| {
        let p = format!("{base}{path}");
        async move { e.call(m, &p, body).await }
    };
    let (s, v) = call(reqwest::Method::PUT, "/synonyms/furniture", Some(json!({"synonyms_set": [{"id": "couch", "synonyms": "couch, sofa"}]}))).await;
    assert_eq!((s, v["result"].as_str()), (201, Some("created")), "Elasticsearch's status comes through: {v}");
    let index = json!({
        "settings": {"analysis": {"filter": {"syn": {"type": "synonym_graph", "synonyms_set": "furniture", "updateable": true}}, "analyzer": {"syn": {"tokenizer": "standard", "filter": ["lowercase", "syn"]}}}},
        "mappings": {"properties": {"title": {"type": "text", "analyzer": "standard", "search_analyzer": "syn"}}}
    });
    assert_eq!(call(reqwest::Method::PUT, "/indices/shop", Some(index)).await.0, 200);
    for (id, title) in [("1", "red sofa"), ("2", "blue chair"), ("3", "green lamp")] {
        assert_eq!(call(reqwest::Method::PUT, &format!("/indices/shop/docs/{id}?refresh=true"), Some(json!({"title": title}))).await.0, 201);
    }
    let search = |q: Value| call(reqwest::Method::POST, "/indices/shop/search", Some(q));
    let (s, v) = search(json!({"query": {"match": {"title": "couch"}}})).await;
    assert_eq!((s, v["hits"]["hits"][0]["_id"].as_str()), (200, Some("1")), "the set's synonym matched: {v}");
    // One rule more, then the set lists it.
    assert!(call(reqwest::Method::PUT, "/synonyms/furniture/seat", Some(json!({"synonyms": "seat, chair"}))).await.0 < 300);
    let (s, v) = call(reqwest::Method::GET, "/synonyms/furniture", None).await;
    assert_eq!((s, v["count"].as_i64()), (200, Some(2)), "{v}");
    let (s, v) = search(json!({"query": {"match": {"title": "seat"}}})).await;
    assert_eq!((s, v["hits"]["hits"][0]["_id"].as_str()), (200, Some("2")), "{v}");
    let (s, v) = call(reqwest::Method::GET, "/synonyms", None).await;
    assert_eq!((s, v["count"].as_i64()), (200, Some(1)), "{v}");
    // A ruleset pins the lamp to the top of a search for "sofa".
    let rules = json!({"rules": [{"rule_id": "lamp", "type": "pinned", "criteria": [{"type": "exact", "metadata": "q", "values": ["sofa"]}], "actions": {"ids": ["3"]}}]});
    let (s, v) = call(reqwest::Method::PUT, "/query_rules/promos", Some(rules)).await;
    assert!(s < 300, "{s} {v}");
    let (s, v) = call(reqwest::Method::POST, "/query_rules/promos/test", Some(json!({"match_criteria": {"q": "sofa"}}))).await;
    assert_eq!((s, v["total_matched_rules"].as_i64()), (200, Some(1)), "{v}");
    let (s, v) = search(json!({"retriever": {"rule": {"retriever": {"standard": {"query": {"match": {"title": "sofa"}}}}, "match_criteria": {"q": "sofa"}, "ruleset_ids": ["promos"]}}})).await;
    let ids: Vec<&str> = v["hits"]["hits"].as_array().unwrap().iter().filter_map(|h| h["_id"].as_str()).collect();
    assert_eq!((s, ids), (200, vec!["3", "1"]), "{v}");
    assert_eq!(call(reqwest::Method::GET, "/query_rules", None).await.1["count"], 1);
    // Settings: roll's suggestions on, a private setting refused as Elasticsearch refuses it.
    let (s, v) = call(reqwest::Method::PUT, "/indices/shop/settings", Some(json!({"index.roll.analytics.enabled": true, "index.roll.suggestions.enabled": true}))).await;
    assert_eq!(s, 200, "{v}");
    let (_, v) = call(reqwest::Method::GET, "/indices/shop/settings?flat_settings=true", None).await;
    assert_eq!(v["shop"]["settings"]["index.roll.suggestions.enabled"], "true", "{v}");
    let (s, v) = call(reqwest::Method::PUT, "/indices/shop/settings", Some(json!({"index.roll.suggestions.source": "shop"}))).await;
    assert!(s == 400 && v.to_string().contains("can not update private setting"), "{s} {v}");
    // A write names one index.
    assert_eq!(call(reqwest::Method::PUT, "/indices/shop*/settings", Some(json!({"index.refresh_interval": "1s"}))).await.0, 400);
    // Why a document matched.
    let (s, v) = call(reqwest::Method::POST, "/indices/shop/explain/1", Some(json!({"query": {"match": {"title": "sofa"}}}))).await;
    assert_eq!((s, &v["matched"]), (200, &json!(true)), "{v}");
    // Elasticsearch's answers come through: a set in use isn't deleted; `_` ids are refused.
    let (s, v) = call(reqwest::Method::DELETE, "/synonyms/furniture", None).await;
    assert_eq!(s, 400, "{v}");
    assert_eq!(call(reqwest::Method::GET, "/synonyms/_all", None).await.0, 400);
    assert_eq!(call(reqwest::Method::DELETE, "/query_rules/promos", None).await.0, 200);
    assert_eq!(call(reqwest::Method::GET, "/query_rules/promos", None).await.0, 404);
}

/// A cluster's audit log entries (`GET …/audit`), and the one of them that is `event` and
/// whose entry passes `f`.
async fn audit_entries(e: &Env, cluster: &str, query: &str) -> Vec<Value> {
    e.get(&format!("/v1/search/clusters/{cluster}/audit{query}")).await["entries"].as_array().unwrap().clone()
}

fn audited<'a>(entries: &'a [Value], event: &str, f: impl Fn(&Value) -> bool) -> Option<&'a Value> {
    entries.iter().find(|x| x["event"] == event && f(&x["entry"])).map(|x| &x["entry"])
}

/// The security audit log (docs/search/README.md, "Audit log"): what matters for security, under
/// Elasticsearch's event names, and never a secret.
#[tokio::test]
async fn the_audit_log_records_what_matters_for_security() {
    let e = env().await;

    // The security audit log (docs/search/README.md, "Audit log"): a wrong password, a denied
    // index, an API key made and invalidated and a role change each show up under Elasticsearch's
    // event names with its fields, newest first; a granted request only once the cluster asks for
    // it; an OpenSearch-flavor cluster records OpenSearch's categories as its stored audit config
    // says; a deleted cluster's entries go with it, and come back with a restore.
    {
        use reqwest::Method;
        let c = e.post("/v1/search/clusters", json!({"name": "aud"})).await;
        let (user, pw) = creds(&c);
        for (path, body) in [
            ("/open/_doc/1?refresh=true", json!({"t": "x"})),
            ("/secret/_doc/1?refresh=true", json!({"t": "y"})),
            ("/_security/role/reader", json!({"indices": [{"names": ["open"], "privileges": ["read"]}]})),
            ("/_security/user/bob", json!({"password": "bob-password-1", "roles": ["reader"]})),
        ] {
            let (s, v) = e.es(&user, &pw, Method::PUT, path, Some(body)).await;
            assert!(s == 200 || s == 201, "{path}: {v}");
        }
        assert_eq!(e.es("bob@aud", "not-bobs-password", Method::GET, "/open/_search", None).await.0, 401);
        assert_eq!(e.es("bob@aud", "bob-password-1", Method::GET, "/secret/_search", None).await.0, 403);
        assert_eq!(e.es("bob@aud", "bob-password-1", Method::GET, "/open/_search", None).await.0, 200);
        let k = e.post("/v1/search/clusters/aud/keys", json!({"name": "ci"})).await;
        let key_id = k["id"].as_str().unwrap();
        assert_eq!(e.call(Method::DELETE, &format!("/v1/search/clusters/aud/keys/{key_id}"), None).await.0, 204);
        let (s, _) = e.es(&user, &pw, Method::PUT, "/_security/role/reader", Some(json!({"indices": [{"names": ["open", "more"], "privileges": ["read"]}]}))).await;
        assert_eq!(s, 200);

        let all = audit_entries(&e, "aud", "").await;
        let failed = audited(&all, "authentication_failed", |x| x["user.name"] == "bob").expect("the wrong password");
        assert_eq!((&failed["event.type"], &failed["url.path"], &failed["request.method"]), (&json!("rest"), &json!("/open/_search"), &json!("GET")), "{failed}");
        assert_eq!(failed["origin.address"], "127.0.0.1", "the address the allowlist checks: {failed}");
        let denied = audited(&all, "access_denied", |x| x["user.name"] == "bob").expect("the denied index");
        assert_eq!(
            (&denied["action"], &denied["indices"], &denied["user.realm"], &denied["authentication.type"], &denied["request.name"]),
            (&json!("indices:data/read/search"), &json!(["secret"]), &json!("default_native"), &json!("REALM"), &json!("SearchRequest")),
            "{denied}"
        );
        let put_user = audited(&all, "security_config_change", |x| x["event.action"] == "put_user").expect("the new user");
        assert_eq!(put_user["put"]["user"], json!({"name": "bob", "enabled": true, "roles": ["reader"], "has_password": true}));
        let created = audited(&all, "security_config_change", |x| x["event.action"] == "create_apikey").expect("the key");
        assert_eq!((&created["create"]["apikey"]["id"], &created["create"]["apikey"]["name"]), (&json!(key_id), &json!("ci")), "{created}");
        let invalidated = audited(&all, "security_config_change", |x| x["event.action"] == "invalidate_apikeys").expect("the revoked key");
        assert_eq!(invalidated["invalidate"]["apikeys"]["ids"], json!([key_id]));
        let role = audited(&all, "security_config_change", |x| x["event.action"] == "put_role").expect("the role change");
        assert_eq!(role["put"]["role"]["role_descriptor"]["indices"][0]["names"], json!(["open", "more"]), "newest first: {role}");
        assert!(audited(&all, "access_granted", |_| true).is_none(), "granted access isn't recorded by default");
        let ats: Vec<i64> = all.iter().map(|x| x["at_ms"].as_i64().unwrap()).collect();
        assert!(ats.windows(2).all(|w| w[0] >= w[1]), "newest first: {ats:?}");
        let only = audit_entries(&e, "aud", "?event=access_denied").await;
        assert!(!only.is_empty() && only.iter().all(|x| x["event"] == "access_denied"));
        let later = audit_entries(&e, "aud", &format!("?from={}", ats[0] + 1)).await;
        assert!(later.is_empty(), "{later:?}");

        // Granted access once the cluster includes it; event names are checked; `enabled: false`
        // records nothing more.
        let settings = |v: Value| e.es(&user, &pw, Method::PUT, "/_cluster/settings", Some(json!({"persistent": v})));
        let (s, v) = settings(json!({"xpack.security.audit.logfile.events.include": "bogus"})).await;
        assert_eq!((s, v["error"]["reason"].as_str()), (400, Some("invalid event name specified [bogus]")), "{v}");
        assert_eq!(settings(json!({"xpack.security.audit.logfile.events.include": "_all"})).await.0, 200);
        assert_eq!(e.es("bob@aud", "bob-password-1", Method::GET, "/open/_search", None).await.0, 200);
        let granted = audit_entries(&e, "aud", "?event=access_granted").await;
        assert!(audited(&granted, "access_granted", |x| x["user.name"] == "bob" && x["indices"] == json!(["open"])).is_some(), "{granted:?}");
        assert_eq!(settings(json!({"xpack.security.audit.enabled": false})).await.0, 200);
        let before = audit_entries(&e, "aud", "").await.len();
        assert_eq!(e.es("bob@aud", "wrong-again", Method::GET, "/", None).await.0, 401);
        assert_eq!(audit_entries(&e, "aud", "").await.len(), before, "nothing recorded while disabled");

        // OpenSearch: its categories, and its stored audit config takes effect.
        let o = e.post("/v1/search/clusters", json!({"name": "aud-os", "flavor": "opensearch"})).await;
        let (ou, opw) = creds(&o);
        for (path, body) in [
            ("/open/_doc/1?refresh=true", json!({"t": "x"})),
            ("/secret/_doc/1?refresh=true", json!({"t": "y"})),
            ("/_plugins/_security/api/roles/reader", json!({"index_permissions": [{"index_patterns": ["open"], "allowed_actions": ["read"]}]})),
            ("/_plugins/_security/api/internalusers/carol", json!({"password": "Zq9#vLx2!pRt7mWk", "opendistro_security_roles": ["reader"]})),
        ] {
            let (s, v) = e.es(&ou, &opw, Method::PUT, path, Some(body)).await;
            assert!(s == 200 || s == 201, "{path}: {v}");
        }
        assert_eq!(e.es("carol@aud-os", "not-carols", Method::GET, "/open/_search", None).await.0, 401);
        assert_eq!(e.es("carol@aud-os", "Zq9#vLx2!pRt7mWk", Method::GET, "/secret/_search", None).await.0, 403);
        let os = audit_entries(&e, "aud-os", "").await;
        let failed = audited(&os, "FAILED_LOGIN", |x| x["audit_request_effective_user"] == "carol").expect("the wrong password");
        assert_eq!((&failed["audit_request_layer"], &failed["audit_rest_request_path"], &failed["audit_format_version"]), (&json!("REST"), &json!("/open/_search"), &json!(4)), "{failed}");
        let denied = audited(&os, "MISSING_PRIVILEGES", |x| x["audit_request_effective_user"] == "carol").expect("the denied index");
        assert_eq!((&denied["audit_request_privilege"], &denied["audit_trace_indices"]), (&json!("indices:data/read/search"), &json!(["secret"])), "{denied}");
        let write = audited(&os, "COMPLIANCE_INTERNAL_CONFIG_WRITE", |x| x["audit_trace_doc_id"] == "roles").expect("the role");
        assert_eq!((&write["audit_request_effective_user"], &write["audit_compliance_operation"]), (&json!("admin"), &json!("UPDATE")), "{write}");
        let (s, v) = e.es(&ou, &opw, Method::PATCH, "/_plugins/_security/api/audit", Some(json!([{"op": "replace", "path": "/config/audit/enable_rest", "value": false}]))).await;
        assert_eq!(s, 200, "{v}");
        let before = audit_entries(&e, "aud-os", "?event=FAILED_LOGIN").await.len();
        assert_eq!(e.es("carol@aud-os", "still-not-carols", Method::GET, "/", None).await.0, 401);
        assert_eq!(audit_entries(&e, "aud-os", "?event=FAILED_LOGIN").await.len(), before, "REST categories off");

        // A deleted cluster's entries go with it (a new cluster of the same name starts with its
        // own making and nothing else) and come back when it is restored, the delete's own and
        // the restore's among them.
        let id = c["id"].as_str().unwrap();
        assert_eq!(e.call(Method::DELETE, "/v1/search/clusters/aud", None).await.0, 200);
        e.post("/v1/search/clusters", json!({"name": "aud"})).await;
        let did = |entries: &[Value]| entries.iter().map(|x| x["entry"]["event.action"].as_str().unwrap_or_default().to_string()).collect::<Vec<_>>();
        assert_eq!(did(&audit_entries(&e, "aud", "").await), ["cluster.create"]);
        let (s, v) = e.call(Method::POST, &format!("/v1/search/clusters/{id}/restore"), Some(json!({"name": "aud-back"}))).await;
        assert_eq!(s, 200, "{v}");
        let back = audit_entries(&e, "aud-back", "?event=security_config_change").await;
        assert!(audited(&back, "security_config_change", |x| x["event.action"] == "put_user").is_some(), "{back:?}");
        let through_roll = did(&audit_entries(&e, "aud-back", "?event=cluster.delete,cluster.restore").await);
        assert_eq!(through_roll, ["cluster.restore", "cluster.delete"], "kept with its storage, and back with it");
    }

    // No audit entry holds a credential, a query string or a request body: every secret the
    // requests below carry (passwords, an API key, a token, the cluster's own password, markers in
    // bodies and query strings) is looked for in the entries as the API answers them and in the
    // objects as stored, with every event recorded.
    {
        use base64::Engine;
        use reqwest::Method;
        let c = e.post("/v1/search/clusters", json!({"name": "sec"})).await;
        let (user, pw) = creds(&c);
        let (s, _) = e.es(&user, &pw, Method::PUT, "/_cluster/settings", Some(json!({"persistent": {"xpack.security.audit.logfile.events.include": "_all"}}))).await;
        assert_eq!(s, 200);
        let (s, _) = e.es(&user, &pw, Method::PUT, "/_security/role/r", Some(json!({"indices": [{"names": ["open"], "privileges": ["all"]}]}))).await;
        assert_eq!(s, 200);
        let (s, _) = e.es(&user, &pw, Method::PUT, "/_security/user/dave", Some(json!({"password": "USER-SECRET-pw-1", "roles": ["r"]}))).await;
        assert_eq!(s, 200);
        let (s, _) = e.es(&user, &pw, Method::POST, "/_security/user/dave/_password", Some(json!({"password": "USER-SECRET-pw-2"}))).await;
        assert_eq!(s, 200);
        assert_eq!(e.es("dave@sec", "WRONG-SECRET-pw", Method::GET, "/open/_search?q=QUERY-MARKER", None).await.0, 401);
        assert_eq!(e.es("dave@sec", "USER-SECRET-pw-2", Method::POST, "/secret/_doc?routing=QUERY-MARKER", Some(json!({"t": "BODY-MARKER"}))).await.0, 403);
        assert_eq!(e.es("dave@sec", "USER-SECRET-pw-2", Method::POST, "/open/_doc", Some(json!({"t": "BODY-MARKER"}))).await.0, 201);
        let (s, k) = e.es(&user, &pw, Method::POST, "/_security/api_key", Some(json!({"name": "k", "role_descriptors": {"x": {"cluster": ["monitor"]}}, "metadata": {"m": 1}}))).await;
        assert_eq!(s, 200, "{k}");
        let key = k["api_key"].as_str().unwrap().to_string();
        let encoded = base64::engine::general_purpose::STANDARD.encode(format!("{}@sec:{key}", k["id"].as_str().unwrap()));
        let with = |h: String, path: &'static str| {
            let (url, http) = (format!("{}{path}", e.es), e.http.clone());
            async move { http.get(url).header("Authorization", h).send().await.unwrap().status().as_u16() }
        };
        assert_eq!(with(format!("ApiKey {encoded}"), "/secret/_search").await, 403);
        let wrong_key = base64::engine::general_purpose::STANDARD.encode(format!("{}@sec:WRONG-KEY-SECRET", k["id"].as_str().unwrap()));
        assert_eq!(with(format!("ApiKey {wrong_key}"), "/").await, 401);
        assert_eq!(with("Bearer sec_BEARER-SECRET-token".into(), "/").await, 401);
        let (s, _) = e.es(&user, &pw, Method::POST, "/_security/api_key/grant", Some(json!({"grant_type": "password", "username": "dave", "password": "USER-SECRET-pw-2", "api_key": {"name": "g"}}))).await;
        assert_eq!(s, 200);

        let secrets = ["USER-SECRET", "WRONG-SECRET", "QUERY-MARKER", "BODY-MARKER", "WRONG-KEY-SECRET", "BEARER-SECRET", key.as_str(), encoded.as_str(), pw.as_str(), "Basic ", "ApiKey ", "authorization", "Authorization"];
        let answered = e.get("/v1/search/clusters/sec/audit?size=1000").await;
        let entries = answered["entries"].as_array().unwrap();
        for event in ["authentication_failed", "anonymous_access_denied", "access_denied", "access_granted", "security_config_change"] {
            assert!(entries.iter().any(|x| x["event"] == event), "no {event} recorded to check: {answered}");
        }
        let mut stored = String::new();
        for o in e.control.data.list_audit("sec").await.unwrap() {
            stored.push_str(std::str::from_utf8(&e.control.data.read_audit(&o).await.unwrap().unwrap()).unwrap());
        }
        assert!(!stored.is_empty());
        for (what, text) in [("answered", answered.to_string()), ("stored", stored)] {
            for secret in secrets {
                assert!(!text.contains(secret), "{what} audit entries hold {secret:?}: {text}");
            }
        }
    }
}

/// Who did what through roll (docs/search/README.md, "Audit log"): a person's control-plane
/// actions and console requests are in the cluster's audit log with them and their address, a
/// request that goes on to the cluster is decided by its IP allowlist as one to its endpoint is
/// (and its refusal recorded), and roll's own requests are exempt and named as roll's.
#[tokio::test]
async fn the_audit_log_names_who_did_what_through_roll() {
    use reqwest::Method;
    let e = env().await;
    const OFFICE: &str = "203.0.113.7";
    const ELSEWHERE: &str = "198.51.100.9";
    let (s, c) = e.call_from("ana", OFFICE, Method::POST, "/v1/search/clusters", Some(json!({"name": "who"}))).await;
    assert_eq!(s, 200, "{c}");
    let path = format!("/v1/search/clusters/{}", c["id"].as_str().unwrap());

    // She makes a key and revokes it, lets only her office in, and creates an index in the console.
    let (s, k) = e.call_from("ana", OFFICE, Method::POST, &format!("{path}/keys"), Some(json!({"name": "ci"}))).await;
    assert_eq!(s, 200, "{k}");
    let key_id = k["id"].as_str().unwrap();
    assert_eq!(e.call_from("ana", OFFICE, Method::DELETE, &format!("{path}/keys/{key_id}"), None).await.0, 204);
    // The office's network given twice is kept once.
    let (s, v) = e.call_from("ana", OFFICE, Method::PATCH, &path, Some(json!({"ip_allowlist": ["203.0.113.0/24", "203.0.113.9/24"], "max_in_flight": 8}))).await;
    assert_eq!(s, 200, "{v}");
    // A path roll serves, with a method it doesn't take: 405, and nothing recorded.
    assert_eq!(e.call_from("ana", OFFICE, Method::PUT, &format!("{path}/password"), None).await.0, 405);
    let console = json!({"method": "put", "path": "/orders?wait_for_active_shards=1", "body": {"settings": {"number_of_replicas": 0}}});
    let (s, r) = e.call_from("ana", OFFICE, Method::POST, &format!("{path}/request"), Some(console.clone())).await;
    assert_eq!((s, &r["status"]), (200, &json!(200)), "{r}");

    // The same request from outside the list is turned away as one to the endpoint is, and so
    // is a read; the cluster's settings (the list among them) and its audit log stay reachable.
    let (s, refused) = e.call_from("ana", ELSEWHERE, Method::POST, &format!("{path}/request"), Some(console)).await;
    assert_eq!(s, 403, "{refused}");
    assert!(refused["error"].as_str().unwrap().starts_with("Forbidden due to traffic filtering: 198.51.100.9"), "{refused}");
    assert_eq!(e.call_from("ana", ELSEWHERE, Method::GET, &format!("{path}/indices"), None).await.0, 403);
    assert_eq!(e.call_from("ana", ELSEWHERE, Method::GET, &path, None).await.0, 200);
    // roll's own request (a job: nobody's address) isn't asked.
    let own = e.post(&format!("{path}/request"), json!({"method": "GET", "path": "/orders"})).await;
    assert_eq!(own["status"], 200, "{own}");
    // A branch is a copy of the data: a developer (write, not admin) can't make one from outside
    // the list, by either route, nor one from inside with a list of its own (an open one).
    let dev = json!([{ "product": "search", "resources": [{ "id": c["id"] }], "actions": { "read": "allow", "write": "allow" } }]).to_string();
    let as_dev = |from: &str, url: String, body: Value| e.http.post(url).header("x-test-grant", dev.as_str()).header("x-test-from", from).json(&body).send();
    for (url, body) in [(format!("{}{path}/branches", e.api), json!({"name": "who-dev"})), (format!("{}/v1/search/clusters", e.api), json!({"name": "who-dev", "parent": "who"}))] {
        let r = as_dev(ELSEWHERE, url, body).await.unwrap();
        assert_eq!(r.status(), 403);
        assert!(r.text().await.unwrap().contains("Forbidden due to traffic filtering"));
    }
    let r = as_dev(OFFICE, format!("{}{path}/branches", e.api), json!({"name": "who-dev", "ip_allowlist": []})).await.unwrap();
    assert_eq!(r.status(), 403);
    assert!(r.text().await.unwrap().contains("needs admin on who"));

    // An unusual method is `other`.
    assert_eq!(e.call_from("ana", OFFICE, Method::POST, &format!("{path}/request"), Some(json!({ "method": "unusual", "path": "/" }))).await.0, 400);
    let (s, page) = e.call_from("ana", ELSEWHERE, Method::GET, &format!("{path}/audit?size=1000"), None).await;
    assert_eq!(s, 200, "{page}");
    assert!(page.to_string().contains(r#""method":"other""#) && !page.to_string().to_lowercase().contains("unusual"), "{page}");
    let all = page["entries"].as_array().unwrap().clone();
    let did = |action: &str, outcome: &str| {
        let found = all.iter().find(|x| x["event"] == "roll_control" && x["actor"] == "usr_ana" && x["entry"]["event.action"] == action && x["entry"]["event.outcome"] == outcome);
        found.unwrap_or_else(|| panic!("no {outcome} {action} in {all:?}")).clone()
    };
    // Each thing she did, as hers, from her address, by its route's pattern.
    for (action, method, route) in [
        ("cluster.create", "POST", "/v1/search/clusters"),
        ("cluster.key.create", "POST", "/v1/search/clusters/{id}/keys"),
        ("cluster.key.delete", "DELETE", "/v1/search/clusters/{id}/keys/{key}"),
        ("cluster.allowlist.set", "PATCH", "/v1/search/clusters/{id}"),
        ("cluster.settings.set", "PATCH", "/v1/search/clusters/{id}"),
        ("cluster.console.request", "POST", "/v1/search/clusters/{id}/request"),
    ] {
        let x = did(action, "success");
        assert_eq!(x["actor"], "usr_ana", "{x}");
        let en = &x["entry"];
        assert_eq!((&en["user.name"], &en["user.full_name"], &en["user.realm"], &en["origin.address"]), (&json!("usr_ana"), &json!("ana"), &json!("roll"), &json!(OFFICE)), "{en}");
        assert_eq!((&en["request.method"], &en["url.path"]), (&json!(method), &json!(route)), "{en}");
    }
    assert_eq!(did("cluster.key.delete", "success")["entry"]["roll.detail"], json!({"key": key_id}));
    assert_eq!(did("cluster.allowlist.set", "success")["entry"]["roll.detail"], json!({"ip_allowlist": ["203.0.113.0/24"]}));
    assert!(!all.iter().any(|x| x["entry"]["event.action"] == "cluster.unknown"), "a 405 isn't an action");
    assert_eq!(did("cluster.settings.set", "success")["entry"]["roll.detail"], json!({"settings": ["max_in_flight"]}));
    assert_eq!(did("cluster.console.request", "success")["entry"]["roll.detail"], json!({"method": "PUT", "path": "/orders", "answered": 200}));
    // The cluster's own entry of the revoked key names her too: the owner ran for her.
    let revoked = audited(&all, "security_config_change", |x| x["event.action"] == "invalidate_apikeys").expect("the cluster's own entry");
    assert_eq!((&revoked["user.run_by.name"], &revoked["user.run_by.realm"], &revoked["origin.address"]), (&json!("usr_ana"), &json!("roll"), &json!(OFFICE)), "{revoked}");
    // The refusals: hers, from the address that was turned away.
    for action in ["cluster.console.request", "cluster.read"] {
        let en = did(action, "refused")["entry"].clone();
        assert_eq!((&en["user.name"], &en["origin.address"], &en["http.response.status_code"]), (&json!("usr_ana"), &json!(ELSEWHERE), &json!(403)), "{en}");
    }
    // roll's own: named so, with no address, and found (or left out) by who did it.
    let by = |actor: &str| all.iter().filter(|x| x["actor"] == actor).count();
    let hers = audit_entries(&e, "who", "?actor=usr_ana&size=1000").await;
    assert_eq!(hers.len(), by("usr_ana"));
    let rolls = audit_entries(&e, "who", "?actor=roll").await;
    assert_eq!((rolls.len(), by("roll")), (1, 1), "{rolls:?}");
    assert_eq!((&rolls[0]["entry"]["event.action"], &rolls[0]["entry"]["user.name"]), (&json!("cluster.console.request"), &json!("roll")));
    assert!(rolls[0]["entry"].get("origin.address").is_none(), "{rolls:?}");
    // Never a query string, a body or a credential.
    let text = page.to_string();
    for secret in ["wait_for_active_shards", "number_of_replicas", k["api_key"].as_str().unwrap()] {
        assert!(!text.contains(secret), "audit entries hold {secret:?}: {text}");
    }
}

/// A cluster with `idle_timeout_s` 0 is up from the moment it exists, when the setting
/// changes to 0, and after a node starts: never asleep until its first request.
#[tokio::test]
async fn always_on_clusters_load_without_a_request() {
    let e = env().await;
    let c = e.post("/v1/search/clusters", json!({"name": "always", "idle_timeout_s": 0})).await;
    let (user, pw) = creds(&c);
    assert_eq!(e.control.node.loaded(), ["always"]);
    assert_eq!(e.get("/v1/search/clusters/always").await["status"]["state"], "loaded");
    let listed = e.get("/v1/search/clusters").await;
    assert_eq!(listed[0]["status"]["state"], "loaded", "{listed}");
    // A cluster that may sleep is created asleep, and loads once it may not.
    e.post("/v1/search/clusters", json!({"name": "sometimes"})).await;
    assert_eq!(e.get("/v1/search/clusters/sometimes").await["status"]["state"], "asleep");
    let (s, v) = e.call(reqwest::Method::PATCH, "/v1/search/clusters/sometimes", Some(json!({"idle_timeout_s": 0}))).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(e.get("/v1/search/clusters/sometimes").await["status"]["state"], "loaded");
    // An explicit unload still puts it to sleep.
    assert!(e.post("/v1/search/clusters/sometimes/unload", json!({})).await["unloaded"].as_bool().unwrap());
    assert_eq!(e.get("/v1/search/clusters/sometimes").await["status"]["state"], "asleep");
    let (s, v) = e.es(&user, &pw, reqwest::Method::PUT, "/kept/_doc/1?refresh=true", Some(json!({"n": 1}))).await;
    assert_eq!(s, 201, "{v}");
    e.control.shutdown().await.unwrap();
    // A node that starts on the same catalog loads both again on its own.
    let mut cfg = e.cfg.clone();
    cfg.home = e.home.with_extension("restarted");
    std::fs::create_dir_all(&cfg.home).unwrap();
    copy_catalog(&e.home, &cfg.home);
    let restarted_home = cfg.home.clone();
    let control = Control::new(cfg, e.objects.clone()).await.unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let mut loaded = control.node.loaded();
        loaded.sort();
        if loaded == ["always", "sometimes"] {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{loaded:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let l = control.node.get_loaded("always").unwrap();
    assert_eq!(l.cluster.state().metadata.indices.len(), 1, "loaded with its data");
    drop(l);
    control.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(restarted_home);
}

/// `GET /` with Basic auth, from a task of its own (the request that wakes a cluster).
fn spawn_get(e: &Env, user: &str, password: &str, path: &str) -> tokio::task::JoinHandle<u16> {
    let req = e.http.get(format!("{}{path}", e.es)).basic_auth(user, Some(password));
    tokio::spawn(async move { req.send().await.unwrap().status().as_u16() })
}

/// Unloads a cluster and makes its next wake take `delay`, so changes can land mid-wake.
async fn asleep_with_slow_wake(e: &Env, name: &str, delay: Duration) {
    assert!(e.post(&format!("/v1/search/clusters/{name}/unload"), json!({})).await["unloaded"].as_bool().unwrap());
    e.control.set_wake_delay(delay);
}

/// A password rotation or a delete that lands while the cluster is waking applies: the request
/// authenticated before it is served, and from then on only the new state counts.
#[tokio::test]
async fn changes_during_a_wake_apply() {
    let e = env().await;

    {
        let c = e.post("/v1/search/clusters", json!({"name": "rot", "idle_timeout_s": 0})).await;
        let (user, old) = creds(&c);
        assert_eq!(e.es(&user, &old, reqwest::Method::PUT, "/i", Some(json!({}))).await.0, 200);
        asleep_with_slow_wake(&e, "rot", Duration::from_millis(400)).await;
        // The request looks the cluster up (old password), then the cluster loads for 400 ms.
        let waking = spawn_get(&e, &user, &old, "/");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(e.control.node.loaded(), Vec::<String>::new(), "still waking");
        let r = e.post("/v1/search/clusters/rot/password", json!({})).await;
        let (_, new) = creds(&r);
        e.control.set_wake_delay(Duration::ZERO);
        // Authenticated before the rotation: served.
        assert_eq!(waking.await.unwrap(), 200);
        assert_eq!(e.control.node.loaded(), ["rot"]);
        // From the rotation on, only the new password works, and the cluster stays loaded.
        assert_eq!(e.es(&user, &old, reqwest::Method::GET, "/", None).await.0, 401);
        assert_eq!(e.es(&user, &new, reqwest::Method::GET, "/", None).await.0, 200);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(e.es(&user, &old, reqwest::Method::GET, "/", None).await.0, 401);
        assert_eq!(e.es(&user, &new, reqwest::Method::GET, "/i", None).await.0, 200);
    }

    {
        let c = e.post("/v1/search/clusters", json!({"name": "ghost"})).await;
        let (user, old) = creds(&c);
        for i in ["a", "b"] {
            assert_eq!(e.es(&user, &old, reqwest::Method::PUT, &format!("/{i}"), Some(json!({}))).await.0, 200);
        }
        asleep_with_slow_wake(&e, "ghost", Duration::from_millis(400)).await;
        let waking = spawn_get(&e, &user, &old, "/");
        tokio::time::sleep(Duration::from_millis(100)).await;
        let (s, v) = e.call(reqwest::Method::DELETE, "/v1/search/clusters/ghost", None).await;
        assert_eq!(s, 200, "{v}");
        e.control.set_wake_delay(Duration::ZERO);
        // The wake started before the delete and was let finish; the delete then unloaded it.
        assert_eq!(waking.await.unwrap(), 200);
        assert!(!e.control.node.loaded().contains(&"ghost".to_string()));
        assert_eq!(e.es(&user, &old, reqwest::Method::GET, "/", None).await.0, 401);
        assert_eq!(e.call(reqwest::Method::GET, "/v1/search/clusters/ghost", None).await.0, 404);
        // A new cluster of the same name is new: empty, and only its own password works.
        let c = e.post("/v1/search/clusters", json!({"name": "ghost"})).await;
        let (_, new) = creds(&c);
        assert_eq!(e.es(&user, &old, reqwest::Method::GET, "/", None).await.0, 401);
        let (s, v) = e.es(&user, &new, reqwest::Method::GET, "/_mapping", None).await;
        assert_eq!((s, index_names(&v)), (200, Vec::<String>::new()), "{v}");
        assert_eq!(e.es(&user, &old, reqwest::Method::GET, "/", None).await.0, 401);
    }
}

/// Five `_cluster/health` waits of `timeout` at once; returns their statuses, sorted.
async fn health_burst(e: &Env, user: &str, pw: &str, timeout: &str) -> Vec<u16> {
    let tasks: Vec<_> = (0..5).map(|_| spawn_get(e, user, pw, &format!("/_cluster/health?wait_for_status=green&timeout={timeout}"))).collect();
    let mut out = Vec::new();
    for t in tasks {
        out.push(t.await.unwrap());
    }
    out.sort_unstable();
    out
}

/// A loaded cluster's settings change under it: `max_in_flight` at once, a flavor once the
/// requests running finish, and the console takes bodies up to the cluster's `max_body_mb`.
#[tokio::test]
async fn settings_apply_to_a_loaded_cluster() {
    let e = env().await;

    {
        let c = e.post("/v1/search/clusters", json!({"name": "lim", "max_in_flight": 64})).await;
        let (user, pw) = creds(&c);
        // A replica that can't be assigned: yellow, so green waits run until their timeout.
        let (s, v) = e.es(&user, &pw, reqwest::Method::PUT, "/y", Some(json!({"settings": {"number_of_replicas": 1}}))).await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(health_burst(&e, &user, &pw, "300ms").await, [408; 5]);
        let (s, v) = e.call(reqwest::Method::PATCH, "/v1/search/clusters/lim", Some(json!({"max_in_flight": 1}))).await;
        assert_eq!((s, &v["max_in_flight"]), (200, &json!(1)), "{v}");
        // One runs, one waits, the rest are turned away.
        let got = health_burst(&e, &user, &pw, "500ms").await;
        assert_eq!(got.iter().filter(|s| **s == 429).count(), 3, "{got:?}");
        // And back up.
        e.call(reqwest::Method::PATCH, "/v1/search/clusters/lim", Some(json!({"max_in_flight": 8}))).await;
        assert_eq!(health_burst(&e, &user, &pw, "300ms").await, [408; 5]);
    }

    {
        let c = e.post("/v1/search/clusters", json!({"name": "flv", "flavor": "opensearch", "idle_timeout_s": 0})).await;
        let (user, pw) = creds(&c);
        let (s, v) = e.es(&user, &pw, reqwest::Method::PUT, "/y", Some(json!({"settings": {"number_of_replicas": 1}}))).await;
        assert_eq!(s, 200, "{v}");
        let busy = spawn_get(&e, &user, &pw, "/_cluster/health?wait_for_status=green&timeout=1s");
        tokio::time::sleep(Duration::from_millis(150)).await;
        let (s, v) = e.call(reqwest::Method::PATCH, "/v1/search/clusters/flv", Some(json!({"flavor": "elasticsearch"}))).await;
        assert_eq!((s, &v["flavor"]), (200, &json!("elasticsearch")), "{v}");
        // A request is running: the cluster keeps speaking OpenSearch, node-level answers included.
        let (_, root) = e.es(&user, &pw, reqwest::Method::GET, "/", None).await;
        assert_eq!(root["version"]["distribution"], "opensearch", "{root}");
        let r = e.http.get(format!("{}/", e.es)).basic_auth(&user, Some("wrong")).send().await.unwrap();
        assert_eq!(r.status().as_u16(), 401);
        assert_eq!(busy.await.unwrap(), 408);
        // Once it finished, the cluster reloads as Elasticsearch, though it never goes idle.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let (s, root) = e.es(&user, &pw, reqwest::Method::GET, "/", None).await;
            assert_eq!(s, 200);
            if root["version"].get("distribution").is_none() {
                assert_eq!(root["version"]["number"], "9.5.5");
                break;
            }
            assert!(std::time::Instant::now() < deadline, "still OpenSearch: {root}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    {
        e.post("/v1/search/clusters", json!({"name": "big"})).await;
        e.post("/v1/search/clusters", json!({"name": "small", "max_body_mb": 1})).await;
        let blob = "x".repeat(10_000);
        let mut bulk = String::new();
        for i in 0..400 {
            bulk.push_str(&format!("{{\"index\":{{\"_index\":\"blobs\",\"_id\":\"{i}\"}}}}\n{{\"blob\":\"{blob}\"}}\n"));
        }
        assert!(bulk.len() > 3 << 20);
        let mapping = json!({"method": "PUT", "path": "/blobs", "body": {"mappings": {"properties": {"blob": {"type": "keyword", "index": false, "doc_values": false}}}}});
        assert_eq!(e.post("/v1/search/clusters/big/request", mapping).await["status"], 200);
        // Over axum's 2 MB default, within the cluster's 100 MiB.
        let r = e.post("/v1/search/clusters/big/request", json!({"method": "POST", "path": "/_bulk", "body": bulk})).await;
        assert_eq!(r["status"], 200, "{}", &r.to_string()[..500.min(r.to_string().len())]);
        assert_eq!(body(&r)["errors"], false);
        // Over a 1 MiB cluster's limit: the cluster answers Elasticsearch's 413 when the request
        // fits the envelope, the API a 413 of its own when it doesn't.
        let mid = &bulk[..(1 << 20) + 30_000];
        let mid = &mid[..mid.rfind('\n').unwrap() + 1];
        let r = e.post("/v1/search/clusters/small/request", json!({"method": "POST", "path": "/_bulk", "body": mid})).await;
        assert_eq!(r["status"], 413, "{r}");
        let (s, v) = e.call(reqwest::Method::POST, "/v1/search/clusters/small/request", Some(json!({"method": "POST", "path": "/_bulk", "body": bulk}))).await;
        assert_eq!(s, 413, "{v}");
        assert!(v["error"].as_str().unwrap().contains("max_body_mb"), "{v}");
    }
}

/// A sleeping cluster wakes on its own when a background job comes due (a started continuous
/// transform's next checkpoint), as Elasticsearch runs it on schedule, and nothing wakes a
/// cluster without jobs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_due_transform_wakes_its_sleeping_cluster() {
    let e = env_with(|c| c.job_wake_interval = Some(std::time::Duration::from_millis(200))).await;
    let c = e.post("/v1/search/clusters", json!({"name": "jobs"})).await;
    let (user, pw) = creds(&c);
    e.post("/v1/search/clusters", json!({"name": "idle"})).await;
    let (s, v) = e.es(&user, &pw, reqwest::Method::PUT, "/src/_doc/1?refresh=true", Some(json!({"t": "2026-01-01T00:00:00Z", "k": "a"}))).await;
    assert_eq!(s, 201, "{v}");
    let transform = json!({
        "source": {"index": "src"}, "dest": {"index": "dst"}, "frequency": "1s",
        "sync": {"time": {"field": "t", "delay": "0s"}},
        "pivot": {"group_by": {"k": {"terms": {"field": "k.keyword"}}}, "aggs": {"n": {"value_count": {"field": "k.keyword"}}}}
    });
    let (s, v) = e.es(&user, &pw, reqwest::Method::PUT, "/_transform/t", Some(transform)).await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = e.es(&user, &pw, reqwest::Method::POST, "/_transform/t/_start", None).await;
    assert_eq!(s, 200, "{v}");
    for name in ["jobs", "idle"] {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let (s, v) = e.call(reqwest::Method::POST, &format!("/v1/search/clusters/{name}/unload"), Some(json!({}))).await;
            assert_eq!(s, 200, "{v}");
            if v["unloaded"] == true || !e.control.node.loaded().iter().any(|n| &**n == name) {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "{name} never unloaded: {v}");
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }
    // Asleep, a cluster says when its next job wakes it (unless that already happened).
    let (_, v) = e.call(reqwest::Method::GET, "/v1/search/clusters/jobs", None).await;
    assert!(v["status"]["state"] == "loaded" || v["status"]["wakes_at"].as_i64().is_some_and(|t| t > 0), "{v}");
    let (_, v) = e.call(reqwest::Method::GET, "/v1/search/clusters/idle", None).await;
    assert_eq!((v["status"]["state"].as_str(), v["status"].get("wakes_at")), (Some("asleep"), None), "{v}");
    // No request: the transform's next trigger loads its cluster again.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
    while !e.control.node.loaded().iter().any(|n| &**n == "jobs") {
        assert!(tokio::time::Instant::now() < deadline, "the due transform never woke its cluster");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(!e.control.node.loaded().iter().any(|n| &**n == "idle"), "a cluster without jobs stays asleep");
}

/// A data stream lifecycle's retention wakes its sleeping cluster when a backing index comes
/// due for deletion, as Elasticsearch's lifecycle deletes it on its next poll; the write index
/// stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_due_retention_deletion_wakes_its_sleeping_cluster() {
    let e = env_with(|c| c.job_wake_interval = Some(std::time::Duration::from_millis(200))).await;
    let c = e.post("/v1/search/clusters", json!({"name": "logs"})).await;
    let (user, pw) = creds(&c);
    let template = json!({"index_patterns": ["logs-app*"], "data_stream": {}, "template": {"lifecycle": {"data_retention": "3s"}}});
    let (s, v) = e.es(&user, &pw, reqwest::Method::PUT, "/_index_template/app", Some(template)).await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = e.es(&user, &pw, reqwest::Method::PUT, "/_data_stream/logs-app", None).await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = e.es(&user, &pw, reqwest::Method::POST, "/logs-app/_rollover", None).await;
    assert_eq!(s, 200, "{v}");
    let old = v["old_index"].as_str().unwrap().to_string();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let (s, v) = e.call(reqwest::Method::POST, "/v1/search/clusters/logs/unload", Some(json!({}))).await;
        assert_eq!(s, 200, "{v}");
        if v["unloaded"] == true || !e.control.node.loaded().iter().any(|n| &**n == "logs") {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "never unloaded: {v}");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let (_, v) = e.call(reqwest::Method::GET, "/v1/search/clusters/logs", None).await;
    assert!(v["status"]["state"] == "loaded" || v["status"]["wakes_at"].as_i64().is_some_and(|t| t > 0), "{v}");
    // No request: the retention's deadline loads the cluster, and the lifecycle deletes the
    // old backing index.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
    while !e.control.node.loaded().iter().any(|n| &**n == "logs") {
        assert!(tokio::time::Instant::now() < deadline, "the due deletion never woke its cluster");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    loop {
        let (s, v) = e.es(&user, &pw, reqwest::Method::GET, "/_data_stream/logs-app", None).await;
        assert_eq!(s, 200, "{v}");
        let indices: Vec<String> = v["data_streams"][0]["indices"].as_array().unwrap().iter().map(|i| i["index_name"].as_str().unwrap().to_string()).collect();
        if !indices.contains(&old) {
            assert_eq!(indices.len(), 1, "the write index stays: {indices:?}");
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "the old backing index was never deleted: {indices:?}");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// A snapshot lifecycle policy's next run wakes its sleeping cluster, which takes the snapshot
/// on schedule, as Elasticsearch's scheduler does, into the default repository every cluster
/// has without setup.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_due_slm_run_wakes_its_sleeping_cluster() {
    let e = env_with(|c| c.job_wake_interval = Some(std::time::Duration::from_millis(200))).await;
    let c = e.post("/v1/search/clusters", json!({"name": "snaps"})).await;
    let (user, pw) = creds(&c);
    let calls = [
        (reqwest::Method::PUT, "/_cluster/settings", json!({"persistent": {"slm.minimum_interval": "0s"}})),
        (reqwest::Method::PUT, "/docs/_doc/1?refresh=true", json!({"a": 1})),
        (reqwest::Method::PUT, "/_slm/policy/p", json!({"schedule": "3s", "name": "<snap-{now/d}>", "repository": "found-snapshots"})),
    ];
    for (m, uri, body) in calls {
        let (s, v) = e.es(&user, &pw, m, uri, Some(body)).await;
        assert!(s < 300, "{uri}: {v}");
    }
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let (s, v) = e.call(reqwest::Method::POST, "/v1/search/clusters/snaps/unload", Some(json!({}))).await;
        assert_eq!(s, 200, "{v}");
        if v["unloaded"] == true || !e.control.node.loaded().iter().any(|n| &**n == "snaps") {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "never unloaded: {v}");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let (_, v) = e.call(reqwest::Method::GET, "/v1/search/clusters/snaps", None).await;
    assert!(v["status"]["state"] == "loaded" || v["status"]["wakes_at"].as_i64().is_some_and(|t| t > 0), "{v}");
    // No request: the policy's next run loads the cluster, and the snapshot is taken.
    while !e.control.node.loaded().iter().any(|n| &**n == "snaps") {
        assert!(tokio::time::Instant::now() < deadline, "the due policy never woke its cluster");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    loop {
        let (s, v) = e.es(&user, &pw, reqwest::Method::GET, "/_slm/policy/p", None).await;
        assert_eq!(s, 200, "{v}");
        if v["p"]["stats"]["snapshots_taken"].as_i64() >= Some(1) {
            let name = v["p"]["last_success"]["snapshot_name"].as_str().unwrap().to_string();
            let (s, v) = e.es(&user, &pw, reqwest::Method::GET, &format!("/_snapshot/found-snapshots/{name}"), None).await;
            assert_eq!((s, &v["snapshots"][0]["metadata"]["policy"]), (200, &json!("p")), "{v}");
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "the policy never took its snapshot: {v}");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

/// OpenSearch's snapshot management policies on an OpenSearch-flavor cluster, through the
/// cluster's API and the console route the dashboard's Snapshots tab uses: a policy is stored
/// with its job and its deletion's schedule taken from its creation's, listed, explained (before
/// its job's first run: its name alone), stopped and deleted. Its runs are tested tick by tick
/// in search-es (`opensearch::sm`), where the job's minutes can be run by hand.
#[tokio::test]
async fn opensearch_snapshot_management_policies_are_served() {
    use reqwest::Method;
    let e = env().await;
    let c = e.post("/v1/search/clusters", json!({"name": "smc", "flavor": "opensearch"})).await;
    let (user, pw) = creds(&c);
    let policy = json!({"creation": {"schedule": {"cron": {"expression": "30 1 * * *", "timezone": "UTC"}}}, "deletion": {"condition": {"max_count": 7}}, "snapshot_config": {"repository": "found-snapshots", "indices": "*"}});
    let (s, v) = e.es(&user, &pw, Method::POST, "/_plugins/_sm/policies/nightly", Some(policy)).await;
    let schedule = &v["sm_policy"]["deletion"]["schedule"]["cron"]["expression"];
    assert_eq!((s, &v["_id"], schedule, &v["sm_policy"]["enabled"]), (201, &json!("nightly-sm-policy"), &json!("30 1 * * *"), &json!(true)), "{v}");
    let console = |m: &str, p: &str| e.post("/v1/search/clusters/smc/request", json!({"method": m, "path": p, "body": null}));
    let listed = body(&console("GET", "/_plugins/_sm/policies").await);
    assert_eq!((&listed["total_policies"], &listed["policies"][0]["sm_policy"]["name"]), (&json!(1), &json!("nightly")), "{listed}");
    let explained = body(&console("GET", "/_plugins/_sm/policies/*/_explain").await);
    assert_eq!(explained["policies"], json!([{"name": "nightly", "enabled": true}]), "{explained}");
    assert_eq!(body(&console("POST", "/_plugins/_sm/policies/nightly/_stop").await), json!({"acknowledged": true}));
    let (_, v) = e.es(&user, &pw, Method::GET, "/_plugins/_sm/policies/nightly", None).await;
    assert_eq!((&v["_version"], &v["sm_policy"]["enabled"], &v["sm_policy"]["enabled_time"]), (&json!(2), &json!(false), &Value::Null), "{v}");
    assert_eq!(e.es(&user, &pw, Method::DELETE, "/_plugins/_sm/policies/nightly", None).await.0, 200);
    let (s, v) = e.es(&user, &pw, Method::GET, "/_plugins/_sm/policies/nightly", None).await;
    assert_eq!((s, &v["error"]["reason"]), (404, &json!("Snapshot management policy not found")), "{v}");
}

/// An S3-compatible bucket in memory (path-style requests): objects with ETags, `If-None-Match:
/// *` and `If-Match` writes, ranged reads, `ListObjectsV2`, multipart uploads (listed by prefix),
/// and the access key each request was signed with.
#[derive(Clone, Default)]
struct MockBucket {
    objects: Arc<std::sync::Mutex<std::collections::BTreeMap<String, Vec<u8>>>>,
    signed_by: Arc<std::sync::Mutex<std::collections::BTreeSet<String>>>,
    /// Listings never end: every page is truncated, with 1,000 keys of 1 KiB.
    endless: Arc<std::sync::atomic::AtomicBool>,
    /// Objects a multipart upload completed, with their part counts (their ETags end `-<parts>`).
    multipart: Arc<std::sync::Mutex<std::collections::BTreeMap<String, usize>>>,
    /// Multipart uploads in progress: upload id → (key, parts by number).
    uploads: Arc<std::sync::Mutex<std::collections::BTreeMap<String, MockUpload>>>,
    /// Part uploads fail (a bucket failing mid-upload).
    fail_parts: Arc<std::sync::atomic::AtomicBool>,
    /// Writes of `test-blob-*` objects are acknowledged and dropped (an S3 clone that loses them).
    drop_test_blobs: Arc<std::sync::atomic::AtomicBool>,
    /// Writes of `index.latest` fail (after the `index-N` they name landed).
    fail_latest: Arc<std::sync::atomic::AtomicBool>,
    /// What another writer puts in `index.latest` just before the next write of it lands.
    latest_race: Arc<std::sync::Mutex<Option<Vec<u8>>>>,
    /// The next new `index-N` write says it arrived (the first), then waits for the second.
    hold_index: Arc<std::sync::Mutex<Option<MockHold>>>,
}

/// A held write in a [`MockBucket`]: told it arrived, then waits to be released.
type MockHold = (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>);

/// A multipart upload in a [`MockBucket`]: its key and parts by number.
type MockUpload = (String, std::collections::BTreeMap<u32, Vec<u8>>);

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match (b[i], b.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok())) {
            (b'%', Some(v)) => {
                out.push(v);
                i += 3;
            }
            (c, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl MockBucket {
    async fn start() -> (String, MockBucket) {
        let m = MockBucket::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        // Parts and blobs are megabytes: no body limit.
        let router = axum::Router::new().fallback(Self::handle).layer(axum::extract::DefaultBodyLimit::disable()).with_state(m.clone());
        tokio::spawn(async move { axum::serve(listener, router).await });
        (endpoint, m)
    }

    fn keys(&self, prefix: &str) -> Vec<String> {
        self.objects.lock().unwrap().keys().filter(|k| k.starts_with(prefix)).cloned().collect()
    }

    fn etag(&self, key: &str, v: &[u8]) -> String {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        v.hash(&mut h);
        match self.multipart.lock().unwrap().get(key) {
            Some(n) => format!("\"{:032x}-{n}\"", h.finish()),
            None => format!("\"{:032x}\"", h.finish()),
        }
    }

    async fn handle(axum::extract::State(m): axum::extract::State<MockBucket>, method: axum::http::Method, uri: axum::http::Uri, headers: axum::http::HeaderMap, body: axum::body::Bytes) -> axum::response::Response {
        use axum::http::StatusCode;
        use axum::response::IntoResponse;
        use std::sync::atomic::Ordering::Relaxed;
        let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default();
        if let Some(key) = auth.split("Credential=").nth(1).and_then(|c| c.split('/').next()) {
            m.signed_by.lock().unwrap().insert(key.to_string());
        }
        let key = uri.path().strip_prefix("/backups").unwrap_or_default().trim_start_matches('/').to_string();
        let q: std::collections::BTreeMap<String, String> = uri
            .query()
            .unwrap_or_default()
            .split('&')
            .filter(|p| !p.is_empty())
            .map(|p| p.split_once('=').map_or((p.to_string(), String::new()), |(k, v)| (k.to_string(), percent_decode(v))))
            .collect();
        let header = |h: &str| headers.get(h).and_then(|v| v.to_str().ok()).map(str::to_string);
        let dropped = m.drop_test_blobs.load(Relaxed) && key.contains("/test-blob-");
        let tagged = |status: StatusCode, etag: String, body: Vec<u8>| (status, [("etag", etag)], body).into_response();
        match method.as_str() {
            "GET" if key.is_empty() && q.contains_key("uploads") => {
                let prefix = q.get("prefix").cloned().unwrap_or_default();
                let items: String = m.uploads.lock().unwrap().iter().filter(|(_, (k, _))| k.starts_with(&prefix)).map(|(id, (k, _))| format!("<Upload><Key>{k}</Key><UploadId>{id}</UploadId></Upload>")).collect();
                format!("<ListMultipartUploadsResult><IsTruncated>false</IsTruncated>{items}</ListMultipartUploadsResult>").into_response()
            }
            "GET" if key.is_empty() && m.endless.load(Relaxed) => {
                let items: String = (0..1000).map(|i| format!("<Contents><Key>prod/roll/indices/{i}{}</Key><Size>1</Size></Contents>", "k".repeat(1024))).collect();
                format!("<ListBucketResult><IsTruncated>true</IsTruncated><NextContinuationToken>more</NextContinuationToken>{items}</ListBucketResult>").into_response()
            }
            "GET" if key.is_empty() => {
                let prefix = q.get("prefix").cloned().unwrap_or_default();
                let items: String = m.objects.lock().unwrap().iter().filter(|(k, _)| k.starts_with(&prefix)).map(|(k, v)| format!("<Contents><Key>{k}</Key><Size>{}</Size></Contents>", v.len())).collect();
                format!("<ListBucketResult><IsTruncated>false</IsTruncated>{items}</ListBucketResult>").into_response()
            }
            "GET" => {
                let Some(v) = m.objects.lock().unwrap().get(&key).cloned() else {
                    return (StatusCode::NOT_FOUND, "<Error><Code>NoSuchKey</Code><Message>no</Message></Error>").into_response();
                };
                let etag = m.etag(&key, &v);
                let range = header("range").and_then(|r| {
                    let (a, b) = r.strip_prefix("bytes=")?.split_once('-')?;
                    Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?))
                });
                match range {
                    Some((a, b)) => tagged(StatusCode::PARTIAL_CONTENT, etag, v.get(a..=b.min(v.len().saturating_sub(1))).unwrap_or_default().to_vec()),
                    None => tagged(StatusCode::OK, etag, v),
                }
            }
            "POST" if q.contains_key("uploads") => {
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                let id = format!("upload{}", NEXT.fetch_add(1, Relaxed));
                m.uploads.lock().unwrap().insert(id.clone(), (key, Default::default()));
                format!("<InitiateMultipartUploadResult><UploadId>{id}</UploadId></InitiateMultipartUploadResult>").into_response()
            }
            "POST" if q.contains_key("uploadId") => {
                let Some((k, parts)) = m.uploads.lock().unwrap().remove(&q["uploadId"]) else {
                    return (StatusCode::NOT_FOUND, "<Error><Code>NoSuchUpload</Code><Message>no</Message></Error>").into_response();
                };
                if !dropped {
                    m.multipart.lock().unwrap().insert(k.clone(), parts.len());
                    m.objects.lock().unwrap().insert(k, parts.into_values().flatten().collect());
                }
                "<CompleteMultipartUploadResult></CompleteMultipartUploadResult>".into_response()
            }
            "PUT" if q.contains_key("partNumber") => {
                if m.fail_parts.load(Relaxed) {
                    return (StatusCode::INTERNAL_SERVER_ERROR, "<Error><Code>InternalError</Code><Message>part lost</Message></Error>").into_response();
                }
                let mut uploads = m.uploads.lock().unwrap();
                let Some((_, parts)) = uploads.get_mut(&q["uploadId"]) else {
                    return (StatusCode::NOT_FOUND, "<Error><Code>NoSuchUpload</Code><Message>no</Message></Error>").into_response();
                };
                parts.insert(q["partNumber"].parse().unwrap_or(0), body.to_vec());
                tagged(StatusCode::OK, m.etag("", &body), Vec::new())
            }
            "PUT" if dropped => tagged(StatusCode::OK, m.etag("", &body), Vec::new()),
            "PUT" if m.fail_latest.load(Relaxed) && key.ends_with("/index.latest") => StatusCode::FORBIDDEN.into_response(),
            "PUT" => {
                let held = if key.rsplit('/').next().is_some_and(|f| f.starts_with("index-")) && header("if-none-match").is_some() { m.hold_index.lock().unwrap().take() } else { None };
                if let Some((arrived, release)) = held {
                    arrived.notify_one();
                    release.notified().await;
                }
                let mut objects = m.objects.lock().unwrap();
                if key.ends_with("/index.latest")
                    && let Some(other) = m.latest_race.lock().unwrap().take()
                {
                    objects.insert(key.clone(), other);
                }
                let current = objects.get(&key).map(|v| m.etag(&key, v));
                let refused = match (header("if-none-match"), header("if-match")) {
                    (Some(_), _) => current.is_some(),
                    (_, Some(want)) => current.as_deref() != Some(want.as_str()),
                    _ => false,
                };
                if refused {
                    return StatusCode::PRECONDITION_FAILED.into_response();
                }
                m.multipart.lock().unwrap().remove(&key);
                let etag = m.etag(&key, &body);
                objects.insert(key, body.to_vec());
                tagged(StatusCode::OK, etag, Vec::new())
            }
            "DELETE" if q.contains_key("uploadId") => {
                m.uploads.lock().unwrap().remove(&q["uploadId"]);
                StatusCode::NO_CONTENT.into_response()
            }
            "DELETE" => {
                let mut objects = m.objects.lock().unwrap();
                if let Some(want) = header("if-match")
                    && objects.get(&key).is_some_and(|v| m.etag(&key, v) != want)
                {
                    return StatusCode::PRECONDITION_FAILED.into_response();
                }
                objects.remove(&key);
                StatusCode::NO_CONTENT.into_response()
            }
            _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
        }
    }
}

/// The bucket an `s3` repository test writes to: the in-memory [`MockBucket`], or a real
/// S3-compatible server when `ROLL_SEARCH_S3_TEST_ENDPOINT` names one (with
/// `ROLL_SEARCH_S3_TEST_BUCKET`, `_ACCESS_KEY` and `_SECRET_KEY`; MinIO in Docker, say). Each
/// test keeps its objects under a base path of its own.
struct TestBucket {
    mock: Option<MockBucket>,
    settings: Value,
    client: search_es::s3::Client,
    base: String,
}

impl TestBucket {
    async fn start(name: &str) -> TestBucket {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let base = format!("{name}-{n}");
        let real = std::env::var("ROLL_SEARCH_S3_TEST_ENDPOINT").ok().filter(|e| !e.is_empty());
        let (endpoint, bucket, keys, mock) = match real {
            Some(endpoint) => {
                let var = |k: &str| std::env::var(format!("ROLL_SEARCH_S3_TEST_{k}")).unwrap_or_else(|_| panic!("ROLL_SEARCH_S3_TEST_{k} is needed with an endpoint"));
                (endpoint, var("BUCKET"), Some((var("ACCESS_KEY"), var("SECRET_KEY"))), None)
            }
            None => {
                let (endpoint, m) = MockBucket::start().await;
                (endpoint, "backups".to_string(), None, Some(m))
            }
        };
        let mut settings = json!({"bucket": bucket, "base_path": base, "endpoint": endpoint, "path_style_access": true});
        if let Some((a, s)) = &keys {
            settings["access_key"] = json!(a);
            settings["secret_key"] = json!(s);
        }
        let at = search_es::s3::Location { endpoint: reqwest::Url::parse(&endpoint).unwrap(), bucket, region: "us-east-1".into(), path_style: true };
        let creds = keys.map(|(access_key, secret_key)| search_es::s3::Credentials { access_key, secret_key, session_token: None });
        let client = search_es::s3::Client::new(at, creds, &search_es::egress::Egress::of(|_| None, true).unwrap()).unwrap();
        TestBucket { mock, settings, client, base }
    }

    /// An `s3` repository here, with `extra` settings.
    fn repo(&self, extra: Value) -> Value {
        let mut settings = self.settings.clone();
        for (k, v) in extra.as_object().unwrap() {
            settings[k] = v.clone();
        }
        json!({"type": "s3", "settings": settings})
    }

    /// `<base_path>/roll/`: where the repository keeps everything.
    fn prefix(&self) -> String {
        format!("{}/roll/", self.base)
    }

    async fn objects(&self, under: &str) -> Vec<(String, u64)> {
        self.client.list(&format!("{}{under}", self.prefix())).await.unwrap()
    }
}

/// Documents of random text, about `size` bytes each, gzip barely shrinks.
fn random_docs(n: usize, size: usize, seed: u64) -> Vec<Value> {
    let mut x = seed | 1;
    (0..n)
        .map(|i| {
            let raw: Vec<u8> = (0..size * 3 / 4)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    x as u8
                })
                .collect();
            json!({"n": i, "blob": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, raw)})
        })
        .collect()
}

/// Indexes `docs` (from [`random_docs`]) into a new `index` of one segment, their blobs as
/// `binary`: stored, not analyzed.
async fn index_docs(e: &Env, user: &str, pw: &str, index: &str, docs: &[Value]) {
    let (s, v) = e.es(user, pw, reqwest::Method::PUT, &format!("/{index}"), Some(json!({"mappings": {"properties": {"blob": {"type": "binary"}}}}))).await;
    assert_eq!(s, 200, "{v}");
    for (i, d) in docs.iter().enumerate() {
        let (s, v) = e.es(user, pw, reqwest::Method::PUT, &format!("/{index}/_doc/{i}"), Some(d.clone())).await;
        assert_eq!(s, 201, "{v}");
    }
    let (s, v) = e.es(user, pw, reqwest::Method::POST, &format!("/{index}/_refresh"), None).await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = e.es(user, pw, reqwest::Method::POST, &format!("/{index}/_forcemerge?max_num_segments=1"), None).await;
    assert_eq!(s, 200, "{v}");
}

/// A snapshot's contents go up as `chunk_size` objects, each larger than `buffer_size` as a
/// multipart upload (both validated as Elasticsearch does), and restore whole; a part that fails
/// aborts its upload, and `_cleanup` aborts the uploads a crash left under the repository.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_s3_repository_uploads_in_parts() {
    let b = TestBucket::start("parts").await;
    let e = env_with(|c| c.node_settings.push((search_control::S3_ALLOW_PRIVATE.into(), "true".into()))).await;
    let (u, p) = creds(&e.post("/v1/search/clusters", json!({"name": "parts"})).await);
    for (extra, reason) in [
        (json!({"chunk_size": "10mb", "buffer_size": "20mb"}), "[bad] chunk_size (10mb) can't be lower than buffer_size (20mb)."),
        (json!({"chunk_size": "1kb"}), "failed to parse value [1kb] for setting [chunk_size], must be >= [5mb]"),
        (json!({"buffer_size": "6gb"}), "failed to parse value [6gb] for setting [buffer_size], must be <= [5gb]"),
        (json!({"max_multipart_parts": 0}), "Failed to parse value [0] for setting [max_multipart_parts] must be >= 1"),
    ] {
        let (s, v) = e.es(&u, &p, reqwest::Method::PUT, "/_snapshot/bad", Some(b.repo(extra))).await;
        assert_eq!((s, v["error"]["caused_by"]["reason"].as_str()), (500, Some(reason)), "{v}");
    }
    // ~7 MiB of stored blobs in one segment: a full 6 MiB chunk (5 MiB and 1 MiB parts) and a
    // smaller last one.
    index_docs(&e, &u, &p, "docs", &random_docs(10, 1 << 20, 7)).await;
    let (s, v) = e.es(&u, &p, reqwest::Method::PUT, "/_snapshot/backup", Some(b.repo(json!({"buffer_size": "5mb", "chunk_size": "6mb"})))).await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = e.es(&u, &p, reqwest::Method::PUT, "/_snapshot/backup/one?wait_for_completion=true", Some(json!({"indices": "docs"}))).await;
    assert_eq!((s, v["snapshot"]["state"].as_str()), (200, Some("SUCCESS")), "{v}");
    let chunks: Vec<(String, u64)> = b.objects("indices/").await.into_iter().filter(|(k, _)| k.ends_with(".gz")).collect();
    let full: Vec<&String> = chunks.iter().filter(|(_, n)| *n == 6 << 20).map(|(k, _)| k).collect();
    assert!(chunks.len() >= 2 && !full.is_empty() && chunks.iter().all(|(_, n)| *n <= 6 << 20), "{chunks:?}");
    let (_, etag) = b.client.get_tagged(full[0], 16 << 20).await.unwrap().unwrap();
    assert!(etag.trim_matches('"').ends_with("-2"), "not uploaded in two parts: {etag}");
    let (s, v) = e.es(&u, &p, reqwest::Method::POST, "/_snapshot/backup/one/_restore?wait_for_completion=true", Some(json!({"rename_pattern": "docs", "rename_replacement": "back"}))).await;
    assert_eq!(s, 200, "{v}");
    let (_, v) = e.es(&u, &p, reqwest::Method::GET, "/back/_count", None).await;
    assert_eq!(v["count"], 10, "{v}");
    let (_, from) = e.es(&u, &p, reqwest::Method::GET, "/docs/_doc/9", None).await;
    let (_, to) = e.es(&u, &p, reqwest::Method::GET, "/back/_doc/9", None).await;
    assert_eq!(from["_source"], to["_source"]);

    // A part the bucket fails aborts its upload: nothing is left in progress.
    if let Some(m) = &b.mock {
        index_docs(&e, &u, &p, "more", &random_docs(8, 1 << 20, 9)).await;
        m.fail_parts.store(true, std::sync::atomic::Ordering::Relaxed);
        let (s, v) = e.es(&u, &p, reqwest::Method::PUT, "/_snapshot/backup/two?wait_for_completion=true", Some(json!({"indices": "more"}))).await;
        m.fail_parts.store(false, std::sync::atomic::Ordering::Relaxed);
        assert!(s >= 500 || v["snapshot"]["state"] != "SUCCESS", "{v}");
        assert!(m.uploads.lock().unwrap().is_empty(), "an upload was left in progress");
    }

    // An upload a crash left under the repository goes with `_cleanup`; one elsewhere stays.
    let inside = format!("{}indices/gone/0/0123456789abcdef0123456789abcdef-1.0.gz", b.prefix());
    let outside = format!("{}-other/dangling", b.base);
    let id_in = b.client.create_multipart(&inside).await.unwrap();
    let id_out = b.client.create_multipart(&outside).await.unwrap();
    let (s, v) = e.es(&u, &p, reqwest::Method::POST, "/_snapshot/backup/_cleanup", None).await;
    assert_eq!(s, 200, "{v}");
    let listed = |prefix: String| {
        let c = &b.client;
        async move { c.list_uploads(&prefix, 100).await.unwrap() }
    };
    match b.mock.is_some() || !listed(b.prefix()).await.is_empty() || !listed(inside.clone()).await.iter().any(|(_, id)| *id == id_in) {
        true => {
            assert!(!listed(inside.clone()).await.iter().any(|(_, id)| *id == id_in), "the dangling upload is still there");
            assert!(listed(outside.clone()).await.iter().any(|(_, id)| *id == id_out), "an upload outside the repository went");
        }
        // MinIO lists uploads by exact key only: a prefix finds none (its own expiry removes them).
        false => eprintln!("the bucket lists multipart uploads by exact key only: dangling-upload cleanup not checked"),
    }
    let _ = b.client.abort_multipart(&inside, &id_in).await;
    let _ = b.client.abort_multipart(&outside, &id_out).await;
}

/// `max_snapshot_bytes_per_sec` paces a snapshot's uploads, `max_restore_bytes_per_sec` and the
/// cluster's `indices.recovery.max_bytes_per_sec` a restore's reads, and `_nodes/stats/repositories`
/// counts the time throttled and what was uploaded. A throttle guarantees an upper bound: no
/// transfer goes faster than its rate, beyond one payment of burst. A slower one is the host's
/// load (a debug build, a busy machine), so the measured rates are printed, not asserted from
/// below; what the limiter waited is checked against the bytes, the rate and the time spent
/// producing them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_s3_repository_throttles_bucket_traffic() {
    // The most bytes one payment covers: a 1 MiB drain plus the ~1 MiB record that crossed it
    // (a restore pays per received piece, far less).
    const BURST: f64 = (2 << 20) as f64;
    // Timer and scheduling slack.
    const SLACK: f64 = 0.25;
    let b = TestBucket::start("throttle").await;
    let e = env_with(|c| c.node_settings.push((search_control::S3_ALLOW_PRIVATE.into(), "true".into()))).await;
    let (u, p) = creds(&e.post("/v1/search/clusters", json!({"name": "throttle"})).await);
    index_docs(&e, &u, &p, "docs", &random_docs(6, 1 << 20, 3)).await;
    let rate = (2u64 << 20) as f64;
    let (s, v) = e.es(&u, &p, reqwest::Method::PUT, "/_snapshot/slow", Some(b.repo(json!({"max_snapshot_bytes_per_sec": "2mb", "max_restore_bytes_per_sec": "2mb"})))).await;
    assert_eq!(s, 200, "{v}");
    let stats = |human: bool| {
        let e = &e;
        let (u, p) = (u.clone(), p.clone());
        async move {
            let (_, v) = e.es(&u, &p, reqwest::Method::GET, &format!("/_nodes/stats/repositories?human={human}"), None).await;
            v["nodes"].as_object().unwrap().values().next().unwrap()["repositories"]["slow"].clone()
        }
    };
    let secs = |v: &Value, k: &str| v[k].as_f64().unwrap() / 1e9;
    // No faster than `rate`, beyond one payment.
    let not_faster = |what: &str, bytes: f64, took: f64, rate: f64| {
        eprintln!("{what}: {bytes:.0} bytes in {took:.2}s, {:.0} B/s against {rate:.0} ({:.2} of it)", bytes / took, bytes / took / rate);
        assert!(bytes <= rate * took + BURST, "{what}: {bytes:.0} bytes in {took:.2}s is faster than {rate:.0} B/s");
    };

    let started = std::time::Instant::now();
    let (s, v) = e.es(&u, &p, reqwest::Method::PUT, "/_snapshot/slow/one?wait_for_completion=true", Some(json!({"indices": "docs"}))).await;
    let took = started.elapsed().as_secs_f64();
    assert_eq!((s, v["snapshot"]["state"].as_str()), (200, Some("SUCCESS")), "{v}");
    let s1 = stats(false).await;
    eprintln!("snapshot stats: {s1}");
    let uploaded = s1["uploaded_size_in_bytes"].as_f64().unwrap();
    not_faster("snapshot", uploaded, took, rate);
    assert_eq!((s1["shard_snapshots_started"].as_i64(), s1["shard_snapshots_completed"].as_i64(), s1["shard_snapshots_in_progress"].as_i64()), (Some(1), Some(1), Some(0)), "{s1}");
    assert!(s1["uploaded_blobs"].as_i64() >= Some(1), "{s1}");
    // The limiter waits for what producing the bytes didn't already take, and never longer than
    // the bytes take at the rate.
    let (throttled, producing) = (secs(&s1, "total_write_throttled_time_nanos"), s1["total_read_time_in_millis"].as_f64().unwrap() / 1e3);
    let owed = uploaded / rate - producing - BURST / rate - SLACK;
    assert!(throttled <= uploaded / rate + SLACK, "throttled {throttled:.2}s for {uploaded:.0} bytes at {rate:.0} B/s: {s1}");
    assert!(throttled >= owed, "throttled {throttled:.2}s, owed at least {owed:.2}s: {s1}");
    if owed > 0.0 {
        assert!(throttled > 0.0, "{s1}");
    }

    let restore = |to: &'static str| {
        let e = &e;
        let (u, p) = (u.clone(), p.clone());
        async move {
            let started = std::time::Instant::now();
            let (s, v) = e.es(&u, &p, reqwest::Method::POST, "/_snapshot/slow/one/_restore?wait_for_completion=true", Some(json!({"rename_pattern": "docs", "rename_replacement": to}))).await;
            assert_eq!(s, 200, "{v}");
            started.elapsed().as_secs_f64()
        }
    };
    not_faster("restore", uploaded, restore("r1").await, rate);
    let s2 = stats(false).await;
    let read_throttled = secs(&s2, "total_read_throttled_time_nanos");
    assert!(read_throttled <= uploaded / rate + SLACK, "read throttled {read_throttled:.2}s for {uploaded:.0} bytes at {rate:.0} B/s: {s2}");
    // Without a repository limit, the cluster's recovery limit paces restores.
    let (s, v) = e.es(&u, &p, reqwest::Method::PUT, "/_snapshot/slow", Some(b.repo(json!({"max_snapshot_bytes_per_sec": "2mb"})))).await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = e.es(&u, &p, reqwest::Method::PUT, "/_cluster/settings", Some(json!({"persistent": {"indices.recovery.max_bytes_per_sec": "4mb"}}))).await;
    assert_eq!(s, 200, "{v}");
    not_faster("restore under the recovery limit", uploaded, restore("r2").await, 2.0 * rate);
    let (_, v) = e.es(&u, &p, reqwest::Method::GET, "/r2/_count", None).await;
    assert_eq!(v["count"], 6, "{v}");
    let s3 = stats(true).await;
    let read_throttled = secs(&s3, "total_read_throttled_time_nanos");
    assert!(read_throttled <= uploaded / rate + uploaded / (2.0 * rate) + 2.0 * SLACK, "read throttled {read_throttled:.2}s: {s3}");
    assert!(s3["total_write_throttled_time"].is_string() && s3["uploaded_size"].is_string(), "{s3}");
}

/// `_analyze` really exercises a bucket: on a good one it passes with Elasticsearch's answer
/// (registers, overwrite protection, blobs past `buffer_size` in parts, rare overwrites, aborts
/// and early reads) and leaves nothing behind; a bucket that acknowledges writes it drops fails
/// it as Elasticsearch fails it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_s3_repository_analysis_exercises_the_bucket() {
    let b = TestBucket::start("analyze").await;
    let e = env_with(|c| c.node_settings.push((search_control::S3_ALLOW_PRIVATE.into(), "true".into()))).await;
    let (u, p) = creds(&e.post("/v1/search/clusters", json!({"name": "analyze"})).await);
    let (s, v) = e.es(&u, &p, reqwest::Method::PUT, "/_snapshot/good", Some(b.repo(json!({"buffer_size": "5mb"})))).await;
    assert_eq!(s, 200, "{v}");
    let path = "/_snapshot/good/_analyze?blob_count=12&max_blob_size=6mb&max_total_data_size=24mb&seed=42&detailed=true&rare_action_probability=0.5&timeout=120s";
    let (s, v) = e.es(&u, &p, reqwest::Method::POST, path, None).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!((v["blob_count"].as_i64(), v["summary"]["write"]["count"].as_i64(), v["details"].as_array().map(Vec::len)), (Some(12), Some(12), Some(12)), "{v}");
    assert_eq!((v["max_blob_size"].as_str(), v["rare_action_probability"].as_f64(), &v["issues_detected"]), (Some("6mb"), Some(0.5), &json!([])), "{v}");
    let written = v["summary"]["write"]["total_size_bytes"].as_i64().unwrap();
    assert!(written > 0 && written <= 24 << 20 && v["summary"]["read"]["count"].as_i64() >= Some(1), "{v}");
    assert!(v["details"].as_array().unwrap().iter().any(|d| d["blob"]["overwritten"] == true || d["blob"]["read_early"] == true), "no rare action ran: {v}");
    assert!(b.objects("temp-analysis-").await.is_empty(), "the analysis left blobs behind");
    if b.mock.is_some() || !b.client.list_uploads(&b.prefix(), 10).await.unwrap().is_empty() {
        assert!(b.client.list_uploads(&b.prefix(), 10).await.unwrap().is_empty(), "the analysis left uploads behind");
    }

    // A bucket that loses writes it acknowledged.
    let (endpoint, m) = MockBucket::start().await;
    m.drop_test_blobs.store(true, std::sync::atomic::Ordering::Relaxed);
    let repo = json!({"type": "s3", "settings": {"bucket": "backups", "base_path": "broken", "endpoint": endpoint, "path_style_access": true}});
    let (s, v) = e.es(&u, &p, reqwest::Method::PUT, "/_snapshot/broken", Some(repo)).await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = e.es(&u, &p, reqwest::Method::POST, "/_snapshot/broken/_analyze?blob_count=5&max_blob_size=64kb&seed=3", None).await;
    let err = &v["error"];
    assert_eq!((s, err["type"].as_str()), (500, Some("repository_verification_exception")), "{v}");
    assert!(err["reason"].as_str().unwrap().starts_with("[broken] Elasticsearch observed the storage system underneath this repository behaved incorrectly"), "{v}");
    assert!(err["caused_by"]["reason"].as_str().unwrap().starts_with("[broken] failure processing [blob analysis [broken:temp-analysis-"), "{v}");
    let innermost = err["caused_by"]["caused_by"]["reason"].as_str().unwrap();
    assert!(innermost.starts_with("[broken] node [{") && innermost.ends_with("reported blob not found after it was written"), "{v}");
    assert_eq!(err["root_cause"][0]["reason"].as_str(), Some(innermost), "{v}");
    assert!(m.keys("broken/roll/temp-analysis-").is_empty(), "the failed analysis left blobs behind");
}

/// A repository's endpoint written as an address is checked against what the node's own names
/// resolve to when its client is built, not against a copy that may be empty or stale: a
/// deny-list name leading to it is refused before anything connects.
#[tokio::test]
async fn a_repository_endpoint_at_one_of_the_nodes_own_addresses_is_refused() {
    let e = env_with(|c| c.node_settings.push((search_control::EGRESS_DENY_NAMES.into(), "1.2.3.4".into()))).await;
    let (u, p) = creds(&e.post("/v1/search/clusters", json!({"name": "own"})).await);
    let repo = json!({"type": "s3", "settings": {"bucket": "backups", "endpoint": "http://1.2.3.4:9", "path_style_access": true}});
    let (s, v) = e.es(&u, &p, reqwest::Method::PUT, "/_snapshot/own?verify=false", Some(repo)).await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = e.es(&u, &p, reqwest::Method::POST, "/_snapshot/own/_verify", None).await;
    assert!(s >= 400 && v.to_string().contains("[1.2.3.4] is an address roll may not reach"), "{s} {v}");
}

/// An `s3` repository in a tenant's bucket: credentials sign every request and are never shown,
/// snapshots are incremental, another cluster registering the bucket restores them (ids,
/// routing, versions and sequence numbers intact), deleting a snapshot keeps what a later one
/// shares, and `_cleanup` removes what no snapshot references.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_s3_repository_moves_indices_between_clusters() {
    let (endpoint, bucket) = MockBucket::start().await;
    let e = env_with(|c| {
        c.node_settings.push((search_control::S3_ALLOW_PRIVATE.into(), "true".into()));
        c.sealer = search_control::Sealer::from_secret("0123456789abcdef0123456789abcdef");
    })
    .await;
    let (ua, pa) = creds(&e.post("/v1/search/clusters", json!({"name": "src"})).await);
    let (ub, pb) = creds(&e.post("/v1/search/clusters", json!({"name": "dst"})).await);
    let repo = json!({"type": "s3", "settings": {
        "bucket": "backups", "base_path": "prod", "endpoint": endpoint, "path_style_access": true,
        "access_key": "AKIDTENANT", "secret_key": "tenant-secret-key",
    }});
    for i in 0..20 {
        let (s, v) = e.es(&ua, &pa, reqwest::Method::PUT, &format!("/docs/_doc/{i}?routing=r{}", i % 3), Some(json!({"n": i, "text": "hello world"}))).await;
        assert_eq!(s, 201, "{v}");
    }
    e.es(&ua, &pa, reqwest::Method::POST, "/docs/_refresh", None).await;
    let (s, v) = e.es(&ua, &pa, reqwest::Method::PUT, "/_snapshot/backup", Some(repo.clone())).await;
    assert_eq!(s, 200, "{v}");
    for (s, v) in [e.es(&ua, &pa, reqwest::Method::GET, "/_snapshot/backup", None).await, e.es(&ua, &pa, reqwest::Method::GET, "/_cluster/state/metadata", None).await] {
        assert_eq!(s, 200);
        assert!(!v.to_string().contains("tenant-secret-key") && !v.to_string().contains("AKIDTENANT"), "credentials shown: {v}");
    }
    let (s, v) = e.es(&ua, &pa, reqwest::Method::PUT, "/_snapshot/backup/one?wait_for_completion=true", Some(json!({"indices": "docs"}))).await;
    assert_eq!((s, v["snapshot"]["state"].as_str()), (200, Some("SUCCESS")), "{v}");
    assert_eq!(bucket.signed_by.lock().unwrap().iter().cloned().collect::<Vec<_>>(), vec!["AKIDTENANT".to_string()]);

    // A second snapshot after one more document uploads only the new segment.
    let (s, _) = e.es(&ua, &pa, reqwest::Method::PUT, "/docs/_doc/20?routing=r2&refresh=true", Some(json!({"n": 20}))).await;
    assert_eq!(s, 201);
    let (s, v) = e.es(&ua, &pa, reqwest::Method::PUT, "/_snapshot/backup/two?wait_for_completion=true", Some(json!({"indices": "docs"}))).await;
    assert_eq!(s, 200, "{v}");
    let (_, v) = e.es(&ua, &pa, reqwest::Method::GET, "/_snapshot/backup/two/_status", None).await;
    let stats = &v["snapshots"][0]["stats"];
    assert!(stats["incremental"]["file_count"].as_i64() < stats["total"]["file_count"].as_i64(), "{v}");

    // Another cluster finds both and restores the first, as it was.
    let (s, v) = e.es(&ub, &pb, reqwest::Method::PUT, "/_snapshot/backup", Some(repo)).await;
    assert_eq!(s, 200, "{v}");
    let (_, v) = e.es(&ub, &pb, reqwest::Method::GET, "/_snapshot/backup/_all", None).await;
    let names: Vec<&str> = v["snapshots"].as_array().unwrap().iter().filter_map(|s| s["snapshot"].as_str()).collect();
    assert_eq!(names, ["one", "two"], "{v}");
    let (s, v) = e.es(&ub, &pb, reqwest::Method::POST, "/_snapshot/backup/one/_restore?wait_for_completion=true", Some(json!({}))).await;
    assert_eq!(s, 200, "{v}");
    let (_, v) = e.es(&ub, &pb, reqwest::Method::GET, "/docs/_count", None).await;
    assert_eq!(v["count"], 20, "{v}");
    let (_, from) = e.es(&ua, &pa, reqwest::Method::GET, "/docs/_doc/7?routing=r1", None).await;
    let (s, to) = e.es(&ub, &pb, reqwest::Method::GET, "/docs/_doc/7?routing=r1", None).await;
    assert_eq!(s, 200, "{to}");
    for k in ["_source", "_seq_no", "_version", "_primary_term", "_routing"] {
        assert_eq!(from[k], to[k], "{k}: {from} vs {to}");
    }

    // Deleting the first keeps what the second shares; the second still restores whole.
    let (s, v) = e.es(&ua, &pa, reqwest::Method::DELETE, "/_snapshot/backup/one", None).await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = e.es(&ub, &pb, reqwest::Method::POST, "/_snapshot/backup/two/_restore?wait_for_completion=true", Some(json!({"rename_pattern": "docs", "rename_replacement": "docs2"}))).await;
    assert_eq!(s, 200, "{v}");
    let (_, v) = e.es(&ub, &pb, reqwest::Method::GET, "/docs2/_count", None).await;
    assert_eq!(v["count"], 21, "{v}");

    // `_cleanup` deletes what no snapshot references.
    bucket.objects.lock().unwrap().insert("prod/roll/indices/stray/0/0123456789abcdef0123456789abcdef-1.0.gz".into(), vec![0; 10]);
    let (s, v) = e.es(&ua, &pa, reqwest::Method::POST, "/_snapshot/backup/_cleanup", None).await;
    assert_eq!((s, v["results"]["deleted_blobs"].as_i64()), (200, Some(1)), "{v}");
    assert!(bucket.keys("prod/roll/indices/stray/").is_empty());
}

/// roll secrets as a fake (rolld's is `Secrets::bind_ref`, `resolve_as` and
/// `digest_as`): keys by reference with a version, the clusters a project's canvas holds, who may
/// reveal (a person's `usr_…`, or `operator`), and protected references (refused to an untrusted
/// copy).
#[derive(Default)]
struct FakeSecrets {
    keys: std::sync::Mutex<std::collections::BTreeMap<String, (String, u32)>>,
    canvas: std::sync::Mutex<Vec<String>>,
    revealers: std::sync::Mutex<Vec<String>>,
    protected: Vec<String>,
    resolves: std::sync::Mutex<Vec<search_control::secret_refs::Holder>>,
}

impl FakeSecrets {
    /// What resolving `reference` for `h` answers, `who` (else its maker) asking.
    fn check(&self, h: &search_control::secret_refs::Holder, who: &str, reference: &str) -> Result<(String, u32), search_control::secret_refs::Refused> {
        use search_control::secret_refs::Refused;
        if !self.canvas.lock().unwrap().contains(&h.id) {
            return Err(Refused::Invalid(format!("no project: search:search:{} isn't on any project's canvas", h.id)));
        }
        if !self.revealers.lock().unwrap().iter().any(|r| r == who) {
            return Err(Refused::Forbidden(format!("not trusted: {who} may not reveal production:/")));
        }
        if h.copy && self.protected.iter().any(|p| p == reference) {
            return Err(Refused::Forbidden("protected: production is protected".into()));
        }
        self.keys.lock().unwrap().get(reference).cloned().ok_or_else(|| Refused::Invalid(format!("no such key: {reference}")))
    }

    fn set(&self, reference: &str, value: &str) {
        let mut keys = self.keys.lock().unwrap();
        let version = keys.get(reference).map_or(1, |(_, v)| v + 1);
        keys.insert(reference.into(), (value.into(), version));
    }
}

fn refused(r: search_control::secret_refs::Refused) -> String {
    r.message().to_string()
}

#[async_trait::async_trait]
impl search_control::secret_refs::ResourceSecrets for FakeSecrets {
    async fn may_write(&self, who: &search_control::secret_refs::Who, h: &search_control::secret_refs::Holder, reference: &str) -> Result<String, search_control::secret_refs::Refused> {
        // As roll secrets' `bind_ref`: a signed-in person (an admin too) is themselves; the
        // operator's token or an open daemon is the operator.
        let principal = who.user.as_ref().map_or_else(|| "operator".to_string(), |u| u.user.clone());
        self.check(h, &principal, reference).map(|_| principal)
    }

    async fn resolve(&self, h: &search_control::secret_refs::Holder, reference: &str) -> Result<search_control::secret_refs::Revealed, String> {
        let (value, _) = self.check(h, &h.maker, reference).map_err(refused)?;
        self.resolves.lock().unwrap().push(h.clone());
        Ok(search_control::secret_refs::Revealed::new(value))
    }

    async fn digest(&self, h: &search_control::secret_refs::Holder, reference: &str) -> Result<String, String> {
        self.check(h, &h.maker, reference).map(|(_, v)| format!("v{v}")).map_err(refused)
    }
}

/// An `s3` repository's keys as roll secrets references: written only through roll's API by
/// someone who may reveal them (never through the cluster's endpoint), kept as written, resolved
/// for the cluster as their maker when its client is built and again only once a rotation moves
/// the digest; refused to a cluster no project holds, to a branch reaching a protected
/// environment, once the maker can't reveal them, and once the secret is deleted (the snapshot
/// fails with why, never anonymously); registering it elsewhere through the endpoint drops them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_s3_repository_takes_its_keys_from_roll_secrets() {
    let (endpoint, bucket) = MockBucket::start().await;
    let e = env_with(|c| c.node_settings.push((search_control::S3_ALLOW_PRIVATE.into(), "true".into()))).await;
    let made = |name: &str| e.call_as("ada", reqwest::Method::POST, "/v1/search/clusters", Some(json!({"name": name})));
    let (s, vault) = made("vault").await;
    assert_eq!(s, 200, "{vault}");
    let (u, p) = creds(&vault);
    let id = vault["id"].as_str().unwrap().to_string();
    let (s, loose) = made("loose").await;
    assert_eq!(s, 200, "{loose}");
    let (access, secret) = ("roll://production/AWS_ACCESS_KEY_ID", "roll://production/AWS_SECRET_ACCESS_KEY");
    let fake = Arc::new(FakeSecrets { protected: vec![access.into(), secret.into()], ..Default::default() });
    fake.canvas.lock().unwrap().push(id.clone());
    fake.set(access, "AKIDONE");
    fake.set(secret, "fake-secret-one");
    e.control.set_secrets(fake.clone());
    let repo = json!({"type": "s3", "settings": {"bucket": "backups", "base_path": "refs", "endpoint": endpoint, "path_style_access": true, "access_key": access, "secret_key": secret}});
    let route = |cluster: &str| format!("/v1/search/clusters/{cluster}/repositories/backup");

    // The cluster's own endpoint (its password: a cluster admin) can't name a reference, not
    // even saying who wrote it: a client's maker header is dropped, there and through the console.
    let forged = reqwest::Client::new()
        .put(format!("{}/_snapshot/backup", e.es))
        .basic_auth(&u, Some(&p))
        .header(search_es::secret_refs::MAKER_HEADER, "usr_ada")
        .json(&repo)
        .send()
        .await
        .unwrap();
    let (s, v) = (forged.status().as_u16(), forged.json::<Value>().await.unwrap());
    assert_eq!((s, v["error"]["type"].as_str()), (400, Some("settings_exception")), "{v}");
    assert!(v["error"]["reason"].as_str().unwrap().contains("roll's API"), "{v}");
    let console = json!({"method": "PUT", "path": "/_snapshot/backup", "body": repo.clone(), "headers": [[search_es::secret_refs::MAKER_HEADER, "usr_ada"]]});
    let (s, v) = e.call_as("ada", reqwest::Method::POST, &format!("/v1/search/clusters/{id}/request"), Some(console)).await;
    assert!(s == 200 && v["status"] == 400 && v["body"].as_str().unwrap().contains("roll's API"), "{v}");
    // Through roll's API: someone who may not reveal it is refused, and so is a cluster no
    // project holds.
    let (s, v) = e.call_as("ada", reqwest::Method::PUT, &route(&id), Some(repo.clone())).await;
    assert_eq!(s, 403, "{v}");
    fake.revealers.lock().unwrap().push("usr_ada".into());
    // Only exactly `roll://…` is a reference (roll secrets' parser): a near miss is refused, never
    // kept as a value.
    for near in [" roll://production/KEY", "ROLL://production/KEY"] {
        let mut bad = repo.clone();
        bad["settings"]["access_key"] = json!(near);
        bad["settings"]["secret_key"] = json!(near);
        let (s, v) = e.call_as("ada", reqwest::Method::PUT, &route(&id), Some(bad)).await;
        assert!(s == 400 && v.to_string().contains("written like a roll secrets reference"), "{near:?}: {v}");
    }
    let (s, v) = e.call_as("ada", reqwest::Method::PUT, &route(loose["id"].as_str().unwrap()), Some(repo.clone())).await;
    assert!(s == 400 && v.to_string().contains("isn't on any project's canvas"), "{v}");

    // Registered and verified with the resolved keys; the reference shows as written.
    let (s, v) = e.call_as("ada", reqwest::Method::PUT, &route(&id), Some(repo)).await;
    assert_eq!(s, 200, "{v}");
    let (_, v) = e.es(&u, &p, reqwest::Method::GET, "/_snapshot/backup", None).await;
    assert_eq!(v["backup"]["settings"]["secret_key"], secret, "{v}");
    let (_, state) = e.es(&u, &p, reqwest::Method::GET, "/_cluster/state/metadata", None).await;
    assert!(!state.to_string().contains("fake-secret-one"), "a value in the cluster state");
    e.es(&u, &p, reqwest::Method::PUT, "/docs/_doc/1?refresh=true", Some(json!({"n": 1}))).await;
    let snapshot = |name: &str| format!("/_snapshot/backup/{name}?wait_for_completion=true");
    let (s, v) = e.es(&u, &p, reqwest::Method::PUT, &snapshot("one"), Some(json!({"indices": "docs"}))).await;
    assert_eq!((s, v["snapshot"]["state"].as_str()), (200, Some("SUCCESS")), "{v}");
    assert_eq!(bucket.signed_by.lock().unwrap().iter().cloned().collect::<Vec<_>>(), ["AKIDONE"]);
    assert_eq!(fake.resolves.lock().unwrap().len(), 2, "resolved once, then kept while the digests stay");
    assert!(fake.resolves.lock().unwrap().iter().all(|h| h.maker == "usr_ada" && !h.copy));

    // A rotation moves the digest: the next snapshot signs with the new key.
    fake.set(access, "AKIDTWO");
    bucket.signed_by.lock().unwrap().clear();
    let (s, v) = e.es(&u, &p, reqwest::Method::PUT, &snapshot("two"), Some(json!({"indices": "docs"}))).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(bucket.signed_by.lock().unwrap().iter().cloned().collect::<Vec<_>>(), ["AKIDTWO"]);

    // The maker loses reveal: the next snapshot fails, with why and without the value.
    fake.revealers.lock().unwrap().clear();
    let (s, v) = e.es(&u, &p, reqwest::Method::PUT, &snapshot("lost"), Some(json!({"indices": "docs"}))).await;
    assert_eq!(s, 500, "{v}");
    assert!(v.to_string().contains("usr_ada may not reveal") && !v.to_string().contains("fake-secret"), "{v}");
    fake.revealers.lock().unwrap().push("usr_ada".into());

    // The cluster taken off the project's canvas: the next snapshot fails, with why.
    fake.canvas.lock().unwrap().clear();
    let (s, v) = e.es(&u, &p, reqwest::Method::PUT, &snapshot("off-canvas"), Some(json!({"indices": "docs"}))).await;
    assert!(s == 500 && v.to_string().contains("isn't on any project's canvas"), "{v}");
    fake.canvas.lock().unwrap().push(id.clone());

    // A branch asks as the cluster it came from, untrusted: production is refused, visibly.
    let (s, branch) = e.call_as("ada", reqwest::Method::POST, &format!("/v1/search/clusters/{id}/branches"), Some(json!({"name": "vault-dev"}))).await;
    assert_eq!(s, 200, "{branch}");
    let (bu, bp) = creds(&branch);
    let (s, v) = e.es(&bu, &bp, reqwest::Method::PUT, &snapshot("from-branch"), Some(json!({"indices": "docs"}))).await;
    assert_eq!(s, 500, "{v}");
    assert!(v.to_string().contains("protected") && !v.to_string().contains("fake-secret"), "{v}");
    assert!(fake.resolves.lock().unwrap().iter().all(|h| !h.copy), "nothing resolved for the branch");

    // The secret deleted: the snapshot fails with why, and nothing reaches the bucket unsigned.
    fake.keys.lock().unwrap().remove(secret);
    let before = bucket.keys("").len();
    let (s, v) = e.es(&u, &p, reqwest::Method::PUT, &snapshot("three"), Some(json!({"indices": "docs"}))).await;
    assert_eq!(s, 500, "{v}");
    assert!(v["error"]["reason"].as_str().unwrap().contains("no such key"), "{v}");
    assert_eq!(bucket.keys("").len(), before);

    // Pointed elsewhere through the endpoint, without the references: they're gone, not carried.
    let (elsewhere, _) = MockBucket::start().await;
    let moved = json!({"type": "s3", "settings": {"bucket": "backups", "base_path": "refs", "endpoint": elsewhere, "path_style_access": true}});
    let (s, v) = e.es(&u, &p, reqwest::Method::PUT, "/_snapshot/backup", Some(moved)).await;
    assert_eq!(s, 200, "{v}");
    let (_, v) = e.es(&u, &p, reqwest::Method::GET, "/_snapshot/backup", None).await;
    assert!(v["backup"]["settings"].get("secret_key").is_none() && v["backup"]["settings"].get("access_key").is_none(), "{v}");
}

/// Branches' secrets: a branch's people may not be its parent's, so a branch runs none of its
/// parent's jobs and opens none of its parent's secrets.
#[tokio::test]
async fn a_branch_acts_as_none_of_its_parents() {
    let e = env_with(|c| {
        c.sealer = search_control::Sealer::from_secret("0123456789abcdef0123456789abcdef-branches");
        c.unsealed_secrets = false;
        c.node_settings.push((search_control::S3_ALLOW_PRIVATE.into(), "true".into()));
        c.node_settings.push((search_es::xpack::watcher::http::ALLOW_PRIVATE.into(), "true".into()));
        c.node_settings.push((search_control::INFERENCE_ALLOW_PRIVATE.into(), "true".into()));
        c.node_settings.push(("xpack.inference.skip_validate_and_start".into(), "true".into()));
    })
    .await;

    // A branch inherits its parent's bucket repository, SLM policy and watch, but runs none of
    // them as the parent: the repository is read-only there (restores work, snapshots don't), the
    // policy and its retention don't run, and the watch is inactive, so every trigger reaches the
    // webhook once.
    {
        use reqwest::Method;
        let (endpoint, bucket) = MockBucket::start().await;
        let hooks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hook_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hook_port = hook_listener.local_addr().unwrap().port();
        let counter = hooks.clone();
        let router = axum::Router::new().fallback(move || {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async { "ok" }
        });
        tokio::spawn(async move { axum::serve(hook_listener, router).await });
        let c = e.post("/v1/search/clusters", json!({"name": "prod"})).await;
        let id = c["id"].as_str().unwrap().to_string();
        let (u, p) = creds(&c);
        let repo = json!({"type": "s3", "settings": {"bucket": "backups", "base_path": "prod", "endpoint": endpoint, "path_style_access": true}});
        let watch = json!({
            "trigger": {"schedule": {"interval": "1s"}},
            "input": {"simple": {}},
            // Every execution sends: no 5s default throttle between them.
            "throttle_period": "0s",
            "actions": {"hook": {"webhook": {"method": "post", "scheme": "http", "host": "127.0.0.1", "port": hook_port, "path": "/hook", "body": "fired"}}},
        });
        let calls = [
            (Method::PUT, "/docs/_doc/1?refresh=true", json!({"a": 1})),
            (Method::PUT, "/_snapshot/backup", repo),
            (Method::PUT, "/_snapshot/backup/base?wait_for_completion=true", json!({"indices": "docs", "metadata": {"policy": "nightly"}})),
            (Method::PUT, "/_cluster/settings", json!({"persistent": {"slm.minimum_interval": "0s"}})),
            // The parent's SLM is stopped, so only a branch could run the policy.
            (Method::POST, "/_slm/stop", Value::Null),
            (Method::PUT, "/_slm/policy/nightly", json!({"schedule": "1s", "name": "<nightly-{now/d}>", "repository": "backup", "retention": {"expire_after": "1ms"}})),
            (Method::PUT, "/_watcher/watch/ping", watch),
        ];
        for (m, uri, body) in calls {
            let (s, v) = e.es(&u, &p, m, uri, Some(body).filter(|b| !b.is_null())).await;
            assert!(s < 300, "{uri}: {v}");
        }
        let objects = bucket.keys("prod/");
        let b = e.post(&format!("/v1/search/clusters/{id}/branches"), json!({"name": "prod-dev"})).await;
        let (bu, bp) = creds(&b);

        // The repository lists the parent's snapshots and restores them, and refuses writes.
        let (s, v) = e.es(&bu, &bp, Method::GET, "/_snapshot/backup", None).await;
        assert_eq!((s, &v["backup"]["settings"]["readonly"]), (200, &json!("true")), "{v}");
        let (s, v) = e.es(&bu, &bp, Method::POST, "/_snapshot/backup/base/_restore?wait_for_completion=true", Some(json!({"rename_pattern": "docs", "rename_replacement": "restored"}))).await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(e.es(&bu, &bp, Method::GET, "/restored/_count", None).await.1["count"], 1);
        let (s, v) = e.es(&bu, &bp, Method::PUT, "/_snapshot/backup/mine?wait_for_completion=true", Some(json!({"indices": "docs"}))).await;
        assert_eq!((s, v["error"]["type"].as_str()), (500, Some("repository_exception")), "{v}");
        let (s, v) = e.es(&bu, &bp, Method::DELETE, "/_snapshot/backup/base", None).await;
        assert_eq!(s, 500, "{v}");
        let (s, v) = e.es(&bu, &bp, Method::PUT, "/_snapshot/backup/base/_clone/copy", Some(json!({"indices": "docs"}))).await;
        assert_eq!((s, v["error"]["type"].as_str()), (500, Some("repository_exception")), "{v}");
        // Another spelling of the parent's place is the parent's too.
        let again = json!({"type": "s3", "settings": {"bucket": "backups", "base_path": "prod/", "endpoint": endpoint, "path_style_access": true}});
        let (s, v) = e.es(&bu, &bp, Method::PUT, "/_snapshot/mine", Some(again)).await;
        assert_eq!(s, 200, "{v}");
        let (s, v) = e.es(&bu, &bp, Method::PUT, "/_snapshot/mine/mine?wait_for_completion=true", Some(json!({"indices": "docs"}))).await;
        assert_eq!((s, v["error"]["type"].as_str()), (500, Some("repository_exception")), "{v}");

        // SLM running on the branch neither runs the inherited policy nor applies its retention.
        let (s, v) = e.es(&bu, &bp, Method::POST, "/_slm/start", None).await;
        assert_eq!(s, 200, "{v}");
        // Until its one-second schedule came due and was refused.
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            let (_, v) = e.es(&bu, &bp, Method::GET, "/_slm/policy/nightly", None).await;
            if v["nightly"]["last_failure"]["details"].as_str().unwrap_or_default().contains("inherited from the parent") {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "the policy never came due: {v}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let (s, v) = e.es(&bu, &bp, Method::POST, "/_slm/_execute_retention", None).await;
        assert_eq!(s, 200, "{v}");
        let (_, v) = e.es(&bu, &bp, Method::GET, "/_slm/policy/nightly", None).await;
        let policy = &v["nightly"];
        assert!(policy["last_failure"]["details"].as_str().unwrap_or_default().contains("inherited from the parent"), "{v}");
        assert!(policy.get("next_execution_millis").is_none(), "{v}");
        assert_eq!((&policy["stats"]["snapshots_taken"], &policy["stats"]["snapshots_failed"], &policy["stats"]["snapshot_deletion_failures"]), (&json!(0), &json!(0), &json!(0)), "{v}");
        let (s, v) = e.es(&bu, &bp, Method::PUT, "/_slm/policy/nightly/_execute", None).await;
        assert_eq!((s, v["error"]["type"].as_str()), (409, Some("illegal_state_exception")), "{v}");
        // Marked once: later loads don't mark again.
        assert!(!e.control.store.by_name("prod-dev").await.unwrap().unwrap().inherit_pending);

        // The watch came inactive: the webhook gets one call per execution of the parent's.
        let (_, v) = e.es(&bu, &bp, Method::GET, "/_watcher/watch/ping", None).await;
        assert_eq!(v["status"]["state"]["active"], false, "{v}");
        // The parent's watch runs every second: wait for its first call before stopping it, or a
        // fast run deactivates it before it ever ran and there is nothing to count.
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while hooks.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            assert!(std::time::Instant::now() < deadline, "the parent's watch never ran");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let (s, v) = e.es(&u, &p, Method::PUT, "/_watcher/watch/ping/_deactivate", None).await;
        assert_eq!(s, 200, "{v}");
        // Once the last execution recorded itself: as many calls as the parent's executions (the
        // branch's inactive copy adds none). How many ran before the deactivation depends on load,
        // so one is enough.
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            e.es(&u, &p, Method::POST, "/.watcher-history-*/_refresh?expand_wildcards=all", None).await;
            let (_, v) = e.es(&u, &p, Method::GET, "/.watcher-history-*/_count?expand_wildcards=all", None).await;
            let executions = v["count"].as_u64().unwrap() as usize;
            let calls = hooks.load(std::sync::atomic::Ordering::SeqCst);
            if executions >= 1 && calls == executions {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "{calls} calls for {executions} executions: {v}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        // The parent's snapshots and bucket are as they were.
        let (_, v) = e.es(&u, &p, Method::GET, "/_snapshot/backup/_all", None).await;
        let names: Vec<&str> = v["snapshots"].as_array().unwrap().iter().filter_map(|s| s["snapshot"].as_str()).collect();
        assert_eq!(names, ["base"], "{v}");
        assert_eq!(bucket.keys("prod/"), objects);

        // A branch made before marking existed (no pending mark) keeps its jobs as its own.
        let old = e.post(&format!("/v1/search/clusters/{id}/branches"), json!({"name": "prod-old"})).await;
        e.control.store.set_inherit_pending("prod-old", false).await.unwrap();
        let (ou, op) = creds(&old);
        let (_, v) = e.es(&ou, &op, Method::GET, "/_snapshot/backup", None).await;
        assert_eq!(v["backup"]["settings"]["readonly"], Value::Null, "{v}");
        let (_, v) = e.es(&ou, &op, Method::GET, "/_slm/policy/nightly", None).await;
        assert!(v["nightly"]["next_execution_millis"].is_i64() && v["nightly"].get("last_failure").is_none(), "{v}");
    }

    // A branch's people may not be the parent's (a branch-scoped token, the branch's own password,
    // a preview's data key), so it opens none of the parent's secrets: its connector and Fleet
    // secret stores don't have the parent's entries, a watch's credential header and the token in
    // its webhook URL are shown redacted on the parent and aren't sent from the branch, and an
    // inference endpoint refuses on the branch without calling the provider with the parent's key.
    {
        use reqwest::Method;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = Arc::new(AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let counter = calls.clone();
        let router = axum::Router::new().fallback(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            async { "ok" }
        });
        tokio::spawn(async move { axum::serve(listener, router).await });
        let c = e.post("/v1/search/clusters", json!({"name": "vault"})).await;
        let (u, p) = creds(&c);
        let id_of = |v: &Value| v["id"].as_str().unwrap_or_else(|| panic!("{v}")).to_string();
        let (_, v) = e.es(&u, &p, Method::POST, "/_connector/_secret", Some(json!({"value": "conn-key-1"}))).await;
        let conn = id_of(&v);
        let (_, v) = e.es(&u, &p, Method::POST, "/_fleet/secret", Some(json!({"value": "fleet-pw-2"}))).await;
        let fleet = id_of(&v);
        let watch = json!({
            "trigger": {"schedule": {"interval": "1h"}},
            "input": {"simple": {}},
            "actions": {"hook": {"webhook": {"method": "post", "url": format!("http://127.0.0.1:{port}/services/T0/B0/slack-token-3?key=q-4"), "headers": {"X-Api-Key": "api-key-5"}, "body": "fired"}}},
        });
        let (s, v) = e.es(&u, &p, Method::PUT, "/_watcher/watch/ping?active=false", Some(watch)).await;
        assert_eq!(s, 201, "{v}");
        let endpoint = json!({"service": "openai", "service_settings": {"api_key": "sk-parent-6", "model_id": "emb", "url": format!("http://127.0.0.1:{port}/v1/embeddings")}});
        let (s, v) = e.es(&u, &p, Method::PUT, "/_inference/text_embedding/emb", Some(endpoint)).await;
        assert_eq!(s, 200, "{v}");
        // The parent shows its watch's secrets redacted, and opens its own stores.
        let (_, v) = e.es(&u, &p, Method::GET, "/_watcher/watch/ping", None).await;
        let shown = v.to_string();
        assert!(!["slack-token-3", "q-4", "api-key-5"].iter().any(|t| shown.contains(t)) && shown.contains("::es_redacted::"), "{v}");
        assert_eq!(e.es(&u, &p, Method::GET, &format!("/_connector/_secret/{conn}"), None).await.1["value"], "conn-key-1");
        assert_eq!(e.es(&u, &p, Method::GET, &format!("/_fleet/secret/{fleet}"), None).await.1["value"], "fleet-pw-2");

        let b = e.post(&format!("/v1/search/clusters/{}/branches", id_of(&c)), json!({"name": "vault-dev"})).await;
        let (bu, bp) = creds(&b);
        for uri in [format!("/_connector/_secret/{conn}"), format!("/_fleet/secret/{fleet}")] {
            let (s, v) = e.es(&bu, &bp, Method::GET, &uri, None).await;
            assert_eq!(s, 404, "{uri}: {v}");
        }
        let (s, v) = e.es(&bu, &bp, Method::POST, "/_watcher/watch/ping/_execute", Some(json!({"action_modes": {"_all": "force_execute"}}))).await;
        assert_eq!(s, 200, "{v}");
        let action = &v["watch_record"]["result"]["actions"][0];
        assert_eq!(action["status"], "failure", "{v}");
        assert!(action["error"]["reason"].as_str().unwrap_or_default().contains("this branch doesn't have the parent's"), "{v}");
        let (s, v) = e.es(&bu, &bp, Method::POST, "/_inference/text_embedding/emb", Some(json!({"input": "words"}))).await;
        assert!(s == 400 && v.to_string().contains("this branch doesn't have the parent's provider key; set it on the branch"), "{s} {v}");
        assert_eq!(calls.load(Ordering::SeqCst), 0, "the branch called out with the parent's secrets");

        // A branch from before secrets were bound to their cluster: the parent's connector secret
        // sealed under its bare kind and its watch's URL in the clear, copied into the branch, and a
        // secret the branch made itself then. As it opens again, what it copied goes and its own stays.
        use search_es::{json::Value as V, xpack::store};
        let sealer = search_control::Sealer::from_secret("0123456789abcdef0123456789abcdef-branches").unwrap();
        let copied = V::from(sealer.seal_text("connector secret", "\"old-parent-7\""));
        let own = V::from(sealer.seal_text("connector secret", "\"branch-own-8\""));
        let path = ["watch", "actions", "hook", "webhook", "path"];
        let plant = |name: &str, entries: Vec<(&'static str, V)>| {
            let cluster = e.control.node.get_loaded(name).expect("loaded").cluster.clone();
            async move {
                cluster
                    .update(move |st| {
                        for (id, sealed) in entries {
                            store::put(st, search_es::xpack::entsearch::connectors::SECRETS, id, search_es::obj! { "sealed" => sealed }, 0)?;
                        }
                        let mut w = st.metadata.xpack.get(search_es::xpack::watcher::WATCHES, "ping").cloned().unwrap();
                        let mut at = &mut w;
                        for k in &path[..4] {
                            at = at.as_object_mut().and_then(|m| m.get_mut(*k)).expect("the webhook");
                        }
                        if let V::Obj(hook) = at {
                            hook.insert("path".into(), V::from("/services/T0/B0/legacy-token-9"));
                        }
                        store::put(st, search_es::xpack::watcher::WATCHES, "ping", w, 0).map(drop)
                    })
                    .await
                    .unwrap()
            }
        };
        plant("vault", vec![("legacy", copied.clone())]).await;
        plant("vault-dev", vec![("legacy", copied), ("mine", own)]).await;
        assert!(e.control.node.unload("vault-dev").await);
        let (s, v) = e.es(&bu, &bp, Method::GET, "/_connector/_secret/legacy", None).await;
        assert_eq!(s, 404, "the parent's copied secret: {v}");
        let (s, v) = e.es(&bu, &bp, Method::GET, "/_connector/_secret/mine", None).await;
        assert_eq!((s, &v["value"]), (200, &json!("branch-own-8")), "the branch's own secret: {v}");
        let at = |name: &str| e.control.node.get_loaded(name).unwrap().cluster.state().metadata.xpack.get(search_es::xpack::watcher::WATCHES, "ping").and_then(|w| w.pointer(&path).cloned());
        assert_eq!(at("vault-dev"), Some(V::from(search_es::seal::INHERITED)), "the parent's webhook URL in the clear");
        assert_eq!(e.es(&u, &p, Method::GET, &format!("/_connector/_secret/{conn}"), None).await.1["value"], "conn-key-1", "the parent keeps its own");
    }
}

/// roll previews' masking on a branch whose `semantic_text` field's endpoint came without the
/// parent's key: `_update_by_query` with Painless refuses (400, the provider-key message) unless it
/// says `X-Roll-Unembedded: drop`, which keeps the masked text and drops the field's chunks and
/// embeddings of the real value, without calling the provider. The header does nothing on the
/// parent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_branch_write_may_drop_embeddings_it_cant_make() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let counter = calls.clone();
    let router = axum::Router::new().fallback(move |body: axum::Json<Value>| {
        counter.fetch_add(1, Ordering::SeqCst);
        let n = body.0["input"].as_array().map_or(1, Vec::len);
        let data: Vec<Value> = (0..n).map(|i| json!({"object": "embedding", "index": i, "embedding": [0.6, 0.8, 0.0]})).collect();
        async move { axum::Json(json!({"object": "list", "data": data, "model": "emb", "usage": {"prompt_tokens": 1, "total_tokens": 1}})) }
    });
    tokio::spawn(async move { axum::serve(listener, router).await });
    let e = env_with(|c| {
        c.sealer = search_control::Sealer::from_secret("0123456789abcdef0123456789abcdef-unembedded");
        c.unsealed_secrets = false;
        c.node_settings.push((search_control::INFERENCE_ALLOW_PRIVATE.into(), "true".into()));
    })
    .await;
    let c = e.post("/v1/search/clusters", json!({"name": "shop"})).await;
    // A REST request through the console, as masking sends it: (status, body).
    let console = |cluster: &str, method: &str, path: &str, body: Option<Value>, drop: bool| {
        let mut req = json!({"method": method, "path": path});
        if let Some(b) = body {
            req["body"] = b;
        }
        if drop {
            req["headers"] = json!([[search_control::UNEMBEDDED_HEADER, "drop"]]);
        }
        let uri = format!("/v1/search/clusters/{cluster}/request");
        let e = &e;
        async move {
            let (s, v) = e.call(reqwest::Method::POST, &uri, Some(req)).await;
            assert_eq!(s, 200, "{v}");
            (v["status"].as_u64().unwrap_or(0), serde_json::from_str::<Value>(v["body"].as_str().unwrap_or("null")).unwrap_or(Value::Null))
        }
    };
    let endpoint = json!({"service": "openai", "service_settings": {"api_key": "sk-parent-1", "model_id": "emb", "url": format!("http://127.0.0.1:{port}/v1/embeddings")}});
    for (method, path, body) in [
        ("PUT", "/_inference/text_embedding/emb", endpoint),
        ("PUT", "/docs", json!({"mappings": {"properties": {"f": {"type": "semantic_text", "inference_id": "emb"}}}})),
        ("PUT", "/docs/_doc/1?refresh=true", json!({"f": "the real value"})),
    ] {
        let (s, v) = console("shop", method, path, Some(body), false).await;
        assert!(s < 300, "{path}: {v}");
    }
    let chunks = json!({"query": {"nested": {"path": "f.inference.chunks", "query": {"exists": {"field": "f.inference.chunks.embeddings"}}}}});
    let knn = json!({"query": {"nested": {"path": "f.inference.chunks", "query": {"knn": {"field": "f.inference.chunks.embeddings", "query_vector": [0.6, 0.8, 0.0], "k": 10}}}}});
    let hits = |v: &Value| v["hits"]["total"]["value"].as_u64().unwrap_or_else(|| panic!("{v}"));
    assert_eq!(hits(&console("shop", "POST", "/docs/_search", Some(chunks.clone()), false).await.1), 1, "the premise: the parent's document is embedded");
    assert_eq!(hits(&console("shop", "POST", "/docs/_search", Some(knn.clone()), false).await.1), 1, "the premise: its embeddings match");
    let b = e.post(&format!("/v1/search/clusters/{}/branches", c["id"].as_str().unwrap()), json!({"name": "shop-preview"})).await;
    let branch = b["name"].as_str().unwrap().to_string();
    let before = calls.load(Ordering::SeqCst);
    let mask = json!({"query": {"match_all": {}}, "script": {"lang": "painless", "source": "ctx._source.f = 'masked'"}});
    let ubq = "/docs/_update_by_query?conflicts=proceed&refresh=true";

    let (s, v) = console(&branch, "POST", ubq, Some(mask.clone()), false).await;
    assert!(s == 400 && v.to_string().contains("this branch doesn't have the parent's provider key; set it on the branch"), "{s} {v}");
    let (s, v) = console(&branch, "POST", ubq, Some(mask.clone()), true).await;
    assert_eq!((s, &v["updated"]), (200, &json!(1)), "{v}");
    let (_, v) = console(&branch, "GET", "/docs/_doc/1?_source_includes=f,_inference_fields", None, false).await;
    assert_eq!(v["_source"], json!({"f": "masked"}), "the masked text, and no chunks or embeddings: {v}");
    assert_eq!(hits(&console(&branch, "POST", "/docs/_search", Some(chunks.clone()), false).await.1), 0);
    assert_eq!(hits(&console(&branch, "POST", "/docs/_search", Some(knn), false).await.1), 0, "the real value's embeddings still match");
    assert_eq!(calls.load(Ordering::SeqCst), before, "the provider was called from the branch");

    // On the parent the header changes nothing: its endpoint embeds the new text.
    let (s, v) = console("shop", "POST", ubq, Some(mask), true).await;
    assert_eq!((s, &v["updated"]), (200, &json!(1)), "{v}");
    assert!(calls.load(Ordering::SeqCst) > before);
    assert_eq!(hits(&console("shop", "POST", "/docs/_search", Some(chunks), false).await.1), 1);
}

/// Keys and scopes on the data plane: an index name is authorized as the request resolves it
/// (aliases, date math, `::failures`, wildcards as each API expands them), and restricted and
/// system indices (watch history, task results, failure stores) stay out of a wildcard's reach,
/// on both dialects.
#[tokio::test]
async fn names_are_authorized_as_the_request_resolves_them() {
    let e = env().await;

    // Names are authorized as the request resolves them. An alias's index comes from wherever
    // the request names it (the body's `index` too), and an alias can't reach more than its index
    // grants; date math (`<.async-search>`) and `::failures` are resolved before the check; a
    // clone's target is authorized as its source is.
    {
        use reqwest::Method;
        let c = e.post("/v1/search/clusters", json!({"name": "rn"})).await;
        let (u, p) = creds(&c);
        for (m, path, body) in [
            (Method::PUT, "/mine/_doc/1?refresh=true", json!({"t": "mine"})),
            (Method::PUT, "/secret/_doc/1?refresh=true", json!({"t": "top secret"})),
            (Method::PUT, "/other/_doc/1?refresh=true", json!({"t": "other"})),
            (Method::PUT, "/_index_template/logs", json!({"index_patterns": ["logs-*"], "data_stream": {}, "template": {"data_stream_options": {"failure_store": {"enabled": true}}}})),
            (Method::PUT, "/_data_stream/logs-a", Value::Null),
            (Method::POST, "/mine/_async_search?keep_on_completion=true&wait_for_completion_timeout=0", json!({})),
            (Method::PUT, "/_security/role/limited", json!({"cluster": ["manage_search_application"], "indices": [{"names": ["mine*", "secret"], "privileges": ["manage"]}, {"names": ["mine*"], "privileges": ["read"]}]})),
            (Method::PUT, "/_security/user/lim", json!({"password": "lim-pass-1", "roles": ["limited"]})),
            (Method::PUT, "/_security/role/reader", json!({"indices": [{"names": ["*"], "privileges": ["read"]}]})),
            (Method::PUT, "/_security/user/rd", json!({"password": "rd-pass-1", "roles": ["reader"]})),
            (Method::PUT, "/_security/role/raw", json!({"indices": [{"names": ["mine*", "secret"], "privileges": ["manage"]}, {"names": ["mine*"], "privileges": ["indices:data/read/search"]}]})),
            (Method::PUT, "/_security/user/raw", json!({"password": "raw-pass-1", "roles": ["raw"]})),
            (Method::PUT, "/mine/_settings", json!({"index.blocks.write": true})),
            (Method::PUT, "/_security/role/fsr", json!({"indices": [{"names": ["logs-a"], "privileges": ["read", "manage"]}, {"names": ["mine*"], "privileges": ["read", "manage", "read_failure_store"]}]})),
            (Method::PUT, "/_security/user/fsr", json!({"password": "fsr-pass-1", "roles": ["fsr"]})),
            (Method::PUT, "/_security/role/fsm", json!({"indices": [{"names": ["logs-*"], "privileges": ["manage_failure_store"]}]})),
            (Method::PUT, "/_security/user/fsm", json!({"password": "fsm-pass-1", "roles": ["fsm"]})),
            (Method::PUT, "/secret/_alias/secret-w", Value::Null),
            (Method::PUT, "/mine/_alias/sec-a", Value::Null),
            (Method::PUT, "/mine-000001", json!({"aliases": {"mine-roll": {"is_write_index": true}}})),
        ] {
            let (s, v) = e.es(&u, &p, m, path, Some(body).filter(|b| !b.is_null())).await;
            assert!(s < 300, "{path}: {v}");
        }
        let lim = |m: Method, path: &str, body: Option<Value>| {
            let e = &e;
            let path = path.to_string();
            async move { e.es("lim@rn", "lim-pass-1", m, &path, body).await }
        };
        let rd = |path: &str| {
            let e = &e;
            let path = path.to_string();
            async move { e.es("rd@rn", "rd-pass-1", Method::GET, &path, None).await }
        };
        // The body's index is the alias's: `secret` would read through `mine-x`'s grants.
        let (s, v) = lim(Method::PUT, "/mine/_alias/mine-x", Some(json!({"index": "secret"}))).await;
        assert!(s == 403 && v.to_string().contains("more permissions than any of the indices"), "{s} {v}");
        let (s, v) = lim(Method::PUT, "/mine/_alias/mine-y", Some(json!({"index": "other"}))).await;
        assert!(s == 403 && v.to_string().contains("indices:admin/aliases"), "{s} {v}");
        assert_eq!(lim(Method::GET, "/mine-x/_search", None).await.0, 404, "no alias was made");
        let (s, v) = lim(Method::PUT, "/mine/_alias/mine-ok", None).await;
        assert_eq!(s, 200, "an alias that gives no more than its index: {v}");
        // Compared by action: a raw action granted on the alias's name counts as much as `read`.
        let (s, v) = e.es("raw@rn", "raw-pass-1", Method::PUT, "/secret/_alias/mine-r", None).await;
        assert!(s == 403 && v.to_string().contains("more permissions than any of the indices"), "{s} {v}");
        // `_aliases` is authorized per action, never on every index: a user limited to `mine*` may.
        let (s, v) = lim(Method::POST, "/_aliases", Some(json!({"actions": [{"add": {"index": "mine", "alias": "mine-x"}}]}))).await;
        assert_eq!(s, 200, "{v}");
        let (s, v) = lim(Method::POST, "/_aliases", Some(json!({"actions": [{"add": {"index": "other", "alias": "mine-z"}}]}))).await;
        assert!(s == 403 && !v.to_string().contains("secret"), "the action's own indices only: {s} {v}");
        // Date math and selectors are resolved before the check.
        assert_eq!(e.es(&u, &p, Method::GET, "/.async-search/_count", None).await.0, 200, "the premise: kept async results");
        for path in ["/%3C.async-search%3E/_search", "/.async-search/_search", "/logs-a::failures/_search", "/%3Clogs-a%3E::failures/_search", "/_resolve/index/%3C.async-search%3E"] {
            let (s, v) = rd(path).await;
            assert_eq!(s, 403, "{path}: {v}");
        }
        // A failure store privilege grants only the actions of the privilege it narrows.
        let fsm = |m: Method, path: &str, body: Option<Value>| {
            let e = &e;
            let path = path.to_string();
            async move { e.es("fsm@rn", "fsm-pass-1", m, &path, body).await }
        };
        let (s, v) = fsm(Method::POST, "/logs-a::failures/_delete_by_query", Some(json!({"query": {"match_all": {}}}))).await;
        assert_eq!(s, 403, "manage_failure_store writes nothing: {v}");
        let (s, v) = fsm(Method::GET, "/logs-a::failures/_settings", None).await;
        assert_ne!(s, 403, "{v}");
        // An alias over a data stream can't give more on its failure store either: `mine-fx::failures`
        // would read logs-a's failure documents.
        let (s, v) = e.es("fsr@rn", "fsr-pass-1", Method::POST, "/_aliases", Some(json!({"actions": [{"add": {"index": "logs-a", "alias": "mine-fx"}}]}))).await;
        assert!(s == 403 && v.to_string().contains("more permissions than any of the indices"), "{s} {v}");
        // Nor can a search application, which reads through an alias of its name.
        let (s, v) = lim(Method::PUT, "/_application/search_application/mine-app", Some(json!({"indices": ["secret"]}))).await;
        assert!(s == 403 && v.to_string().contains("more permissions than any of the indices"), "{s} {v}");
        // A multi get's and multi term vectors' items too.
        for path in ["/_mget", "/_mtermvectors"] {
            let (s, v) = e.es("rd@rn", "rd-pass-1", Method::POST, path, Some(json!({"docs": [{"_index": "<.async-search>", "_id": "x"}]}))).await;
            assert_eq!((s, &v["docs"][0]["error"]["type"]), (200, &json!("security_exception")), "{path}: {v}");
        }
        // A resize's target needs nothing of its own, as on Elasticsearch, but can't hold more than
        // its source, and the aliases it's made with are authorized as an alias request's.
        let (s, v) = lim(Method::POST, "/secret/_clone/mine-sc", None).await;
        assert!(s == 403 && v.to_string().contains("target index has more permissions than the source"), "{s} {v}");
        let (s, v) = lim(Method::POST, "/secret/_clone/zz-copy", Some(json!({"aliases": {"mine-leak": {}}}))).await;
        assert!(s == 403 && v.to_string().contains("indices:admin/aliases"), "secret read through mine-leak: {s} {v}");
        assert_eq!(e.es(&u, &p, Method::GET, "/zz-copy", None).await.0, 404, "nothing was made");
        let (s, v) = lim(Method::POST, "/mine/_clone/mine-copy", None).await;
        assert_eq!(s, 200, "{v}");
        // So are a create's and a rollover's: neither takes over another index's write alias.
        let hijack = json!({"aliases": {"secret-w": {"is_write_index": true}}});
        let (s, v) = lim(Method::PUT, "/mine-new", Some(hijack.clone())).await;
        assert!(s == 403 && v.to_string().contains("indices:admin/aliases"), "{s} {v}");
        let (s, v) = lim(Method::POST, "/mine-roll/_rollover", Some(hijack)).await;
        assert!(s == 403 && v.to_string().contains("indices:admin/aliases"), "{s} {v}");
        let (_, v) = e.es(&u, &p, Method::GET, "/_alias/secret-w", None).await;
        assert_eq!(v, json!({"secret": {"aliases": {"secret-w": {}}}}), "the write alias is where it was");
        assert_eq!(lim(Method::POST, "/mine-roll/_rollover", None).await.0, 200, "a rollover of the user's own");
        // Removing aliases: a name spelled out must be the user's; a pattern reaches only theirs.
        let (s, v) = lim(Method::DELETE, "/mine/_alias/sec-a", None).await;
        assert!(s == 403 && v.to_string().contains("indices:admin/aliases"), "{s} {v}");
        let (s, v) = lim(Method::POST, "/_aliases", Some(json!({"actions": [{"remove": {"index": "mine", "alias": "sec-a"}}]}))).await;
        assert_eq!(s, 403, "{v}");
        let (s, v) = lim(Method::DELETE, "/mine/_alias/*", None).await;
        assert_eq!(s, 200, "{v}");
        let (s, v) = lim(Method::POST, "/_aliases", Some(json!({"actions": [{"remove": {"index": "mine", "alias": "sec*"}}]}))).await;
        assert_eq!((s, &v["error"]["type"]), (404, &json!("aliases_not_found_exception")), "as on Elasticsearch: {v}");
        let (_, v) = e.es(&u, &p, Method::GET, "/mine/_alias", None).await;
        assert_eq!(v, json!({"mine": {"aliases": {"sec-a": {}}}}), "{v}");
        // A pattern's closed indices are the caller's only where it may change aliases.
        for (m, path) in [(Method::PUT, "/other/_alias/mine-o"), (Method::POST, "/other/_close")] {
            assert_eq!(e.es(&u, &p, m, path, None).await.0, 200, "{path}");
        }
        // `o*` reaches the closed `other` for the request's check too (it expands as the handler does,
        // #1084), where the caller may not change aliases: refused, as roll refuses `/*/` (stricter
        // than Elasticsearch, which narrows the pattern; docs/search/compatibility.md).
        let (s, v) = lim(Method::DELETE, "/o*/_alias/mine-o", None).await;
        assert!(s == 403 && v.to_string().contains("indices:admin/aliases"), "{s} {v}");
        let (_, v) = e.es(&u, &p, Method::GET, "/_alias/mine-o?expand_wildcards=all", None).await;
        assert_eq!(v, json!({"other": {"aliases": {"mine-o": {}}}}), "{v}");
    }

    // The same alias attack on OpenSearch: the body's index is authorized, and an alias can't
    // reach more than its index grants.
    {
        use reqwest::Method;
        let c = e.post("/v1/search/clusters", json!({"name": "rno", "flavor": "opensearch"})).await;
        let (u, p) = creds(&c);
        let api = "/_plugins/_security/api";
        for (m, path, body) in [
            (Method::PUT, "/mine/_doc/1?refresh=true".to_string(), json!({"t": "mine"})),
            (Method::PUT, "/secret/_doc/1?refresh=true".to_string(), json!({"t": "top secret"})),
            (Method::PUT, format!("{api}/roles/limited"), json!({"index_permissions": [{"index_patterns": ["mine*", "secret"], "allowed_actions": ["manage_aliases"]}, {"index_patterns": ["mine*"], "allowed_actions": ["read"]}]})),
            (Method::PUT, format!("{api}/internalusers/lim"), json!({"password": "Zq7-unrelated-Pw!93", "opendistro_security_roles": ["limited"]})),
            (Method::PUT, format!("{api}/roles/searcher"), json!({"index_permissions": [{"index_patterns": ["mine*", "secret"], "allowed_actions": ["manage_aliases"]}, {"index_patterns": ["mine*"], "allowed_actions": ["search"]}]})),
            (Method::PUT, format!("{api}/internalusers/srch"), json!({"password": "Zq7-unrelated-Pw!93", "opendistro_security_roles": ["searcher"]})),
        ] {
            let (s, v) = e.es(&u, &p, m, &path, Some(body)).await;
            assert!(s < 300, "{path}: {v}");
        }
        let (s, v) = e.es("lim@rno", "Zq7-unrelated-Pw!93", Method::PUT, "/mine/_alias/mine-x", Some(json!({"index": "secret"}))).await;
        assert_eq!(s, 403, "{v}");
        assert_eq!(e.es("lim@rno", "Zq7-unrelated-Pw!93", Method::GET, "/mine-x/_search", None).await.0, 404, "no alias was made");
        // Compared by action, so the `search` action group counts as much as `read`.
        let (s, v) = e.es("srch@rno", "Zq7-unrelated-Pw!93", Method::PUT, "/secret/_alias/mine-s", None).await;
        assert_eq!(s, 403, "{v}");
        assert_eq!(e.es("srch@rno", "Zq7-unrelated-Pw!93", Method::POST, "/mine-s/_search", None).await.0, 404, "no alias was made");
    }

    // Task results (`.tasks`) are every principal's: on Elasticsearch a hidden, restricted system
    // index, so a `*` data key's searches answer as before once one is stored, its by-query over
    // everything leaves them alone, and naming `.tasks` is refused; the result still reads back.
    {
        use reqwest::Method;
        let c = e.post("/v1/search/clusters", json!({"name": "tk"})).await;
        let (u, p) = creds(&c);
        assert_eq!(e.es(&u, &p, Method::PUT, "/docs/_doc/1?refresh=true", Some(json!({"a": 1}))).await.0, 201);
        let task = stored_task(&e, &u, &p, "/docs/_update_by_query", json!({"script": {"source": "ctx._source.b = 2"}})).await;
        // The update is visible before the key's by-query scans it (no version conflict).
        assert_eq!(e.es(&u, &p, Method::POST, "/docs/_refresh", None).await.0, 200);
        let (_, v) = e.es(&u, &p, Method::GET, "/.tasks/_settings", None).await;
        assert_eq!(v[".tasks"]["settings"]["index"]["hidden"], "true", "{v}");
        let key = e.post("/v1/search/clusters/tk/keys", json!({"name": "app", "access": "data"})).await;
        let auth = format!("ApiKey {}", key["api_key"].as_str().unwrap());
        let as_key = |m: Method, path: &str, body: Option<Value>| {
            let mut r = e.http.request(m, format!("{}{path}", e.es)).header("authorization", auth.clone());
            if let Some(b) = body {
                r = r.json(&b);
            }
            async move {
                let r = r.send().await.unwrap();
                (r.status().as_u16(), r.json::<Value>().await.unwrap_or(Value::Null))
            }
        };
        let (s, v) = as_key(Method::GET, "/_search", None).await;
        assert_eq!((s, &v["hits"]["total"]["value"]), (200, &json!(1)), "{v}");
        let (s, v) = as_key(Method::POST, "/*/_delete_by_query?expand_wildcards=all&refresh=true", Some(json!({"query": {"match_all": {}}}))).await;
        assert_eq!((s, &v["total"]), (200, &json!(1)), "only the key's own document: {v}");
        let (s, v) = as_key(Method::GET, "/.tasks/_search", None).await;
        assert_eq!(s, 403, "{v}");
        let (_, t) = e.es(&u, &p, Method::GET, &format!("/_tasks/{task}"), None).await;
        assert_eq!((&t["completed"], &t["response"]["updated"]), (&json!(true), &json!(1)), "{t}");
    }

    // On OpenSearch, whose plugin refuses a request over `*` when one index it reaches isn't
    // permitted: a data user's `GET /_search` answers once a task result is stored, `_cat/aliases`
    // answers for the indices it may see (an alias over watch records left out), and a by-query
    // expanding hidden indices onto watch records is refused.
    {
        use reqwest::Method;
        let c = e.post("/v1/search/clusters", json!({"name": "tko", "flavor": "opensearch"})).await;
        let (u, p) = creds(&c);
        for (m, path, body) in [
            (Method::PUT, "/docs/_doc/1?refresh=true", json!({"a": 1})),
            (Method::PUT, "/.watcher-history-7-x", json!({"settings": {"index.hidden": true}})),
            (Method::POST, "/_aliases", json!({"actions": [{"add": {"index": ".watcher-history-7-x", "alias": "wh-alias"}}]})),
        ] {
            let (s, v) = e.es(&u, &p, m, path, Some(body)).await;
            assert!(s < 300, "{path}: {v}");
        }
        stored_task(&e, &u, &p, "/docs/_update_by_query", json!({"script": {"source": "ctx._source.b = 2"}})).await;
        let key = e.post("/v1/search/clusters/tko/keys", json!({"name": "app", "access": "data"})).await;
        let (ku, kp) = (key["username"].as_str().unwrap().to_string(), key["password"].as_str().unwrap().to_string());
        let as_user = |m: Method, path: &str| {
            let r = e.http.request(m, format!("{}{path}", e.es)).basic_auth(&ku, Some(&kp)).send();
            async move {
                let r = r.await.unwrap();
                (r.status().as_u16(), r.text().await.unwrap_or_default())
            }
        };
        let (s, v) = as_user(Method::GET, "/_search").await;
        assert_eq!(s, 200, "{v}");
        let (s, v) = as_user(Method::GET, "/_cat/aliases?format=json").await;
        assert!(s == 200 && !v.contains("wh-alias"), "{s} {v}");
        let (s, v) = as_user(Method::POST, "/*/_update_by_query?expand_wildcards=all").await;
        assert_eq!(s, 403, "{v}");
    }

    // Watch records stay out of a `*` grant's reach whatever the request expands: a data key's
    // `_update_by_query` and `_delete_by_query` over `*` with `expand_wildcards=all` touch only the
    // indices it may act on, other APIs that expand hidden indices refuse, an alias over the
    // records doesn't open them, and `_has_privileges` says so.
    {
        use reqwest::Method;
        let c = e.post("/v1/search/clusters", json!({"name": "hist"})).await;
        let (u, p) = creds(&c);
        let watch = json!({"trigger": {"schedule": {"interval": "1h"}}, "input": {"simple": {"token": "hist-secret-1"}}, "actions": {"log": {"logging": {"text": "ran"}}}});
        for (m, uri, body) in [
            (Method::PUT, "/docs/_doc/1?refresh=true", json!({"a": 1})),
            (Method::PUT, "/_watcher/watch/w?active=false", watch),
            (Method::POST, "/_watcher/watch/w/_execute", json!({"record_execution": true})),
            (Method::POST, "/.watcher-history-*/_refresh?expand_wildcards=all", Value::Null),
        ] {
            let (s, v) = e.es(&u, &p, m, uri, Some(body).filter(|b| !b.is_null())).await;
            assert!(s < 300, "{uri}: {v}");
        }
        let (_, v) = e.es(&u, &p, Method::GET, "/_cat/indices/.watcher-history-*?expand_wildcards=all&format=json", None).await;
        let history = v[0]["index"].as_str().unwrap_or_else(|| panic!("the premise: a history index {v}")).to_string();
        assert_eq!(e.es(&u, &p, Method::POST, "/_aliases", Some(json!({"actions": [{"add": {"index": history, "alias": "hist-alias"}}]}))).await.0, 200);
        let key = e.post("/v1/search/clusters/hist/keys", json!({"name": "app", "access": "data"})).await;
        let auth = format!("ApiKey {}", key["api_key"].as_str().unwrap());
        let as_key = |m: Method, path: &str, body: Option<Value>| {
            let mut r = e.http.request(m, format!("{}{path}", e.es)).header("authorization", auth.clone());
            if let Some(b) = body {
                r = r.json(&b);
            }
            async move {
                let r = r.send().await.unwrap();
                (r.status().as_u16(), r.json::<Value>().await.unwrap_or(Value::Null))
            }
        };
        let script = json!({"script": {"source": "ctx._source.leaked = true"}});
        let (s, v) = as_key(Method::POST, "/*/_update_by_query?expand_wildcards=all&refresh=true&conflicts=proceed", Some(script)).await;
        assert_eq!((s, &v["total"]), (200, &json!(1)), "only the key's own index: {v}");
        let (s, v) = as_key(Method::POST, "/*/_delete_by_query?expand_wildcards=all&refresh=true", Some(json!({"query": {"term": {"leaked": true}}}))).await;
        assert_eq!((s, &v["total"]), (200, &json!(1)), "{v}");
        // Replaceable requests answer for the indices the key may act on, as on Elasticsearch.
        for path in ["/*/_settings?expand_wildcards=all", "/_stats?expand_wildcards=open,hidden", "/_mapping?expand_wildcards=all", "/_segments?expand_wildcards=all", "/_cat/aliases?format=json"] {
            let (s, v) = as_key(Method::GET, path, None).await;
            assert!(s == 200 && !v.to_string().contains(".watcher-history") && !v.to_string().contains("hist-alias"), "{path}: {s} {v}");
        }
        let (s, v) = as_key(Method::POST, "/_refresh?expand_wildcards=all", None).await;
        assert_eq!(s, 200, "{v}");
        let (s, v) = as_key(Method::GET, &format!("/{history}/_settings"), None).await;
        assert_eq!(s, 403, "named explicitly: {v}");
        let (s, v) = as_key(Method::GET, "/_cat/shards?format=json", None).await;
        assert!(s == 200 && !v.to_string().contains(".watcher-history"), "{s} {v}");
        let (s, v) = as_key(Method::POST, "/hist-alias/_search", Some(json!({}))).await;
        assert_eq!(s, 403, "through an alias: {v}");
        let (s, v) = as_key(Method::POST, "/_security/user/_has_privileges", Some(json!({"index": [{"names": [history.clone(), "docs"], "privileges": ["read"]}]}))).await;
        assert_eq!((s, &v["index"][&history]["read"], &v["index"]["docs"]["read"]), (200, &json!(false), &json!(true)), "{v}");
        // The records are as they were.
        let (_, v) = e.es(&u, &p, Method::POST, "/.watcher-history-*/_search?expand_wildcards=all", Some(json!({"query": {"match_all": {}}}))).await;
        assert_eq!(v["hits"]["total"]["value"], 1, "{v}");
        assert!(v["hits"]["hits"][0]["_source"].get("leaked").is_none(), "{v}");
    }

    // A restricted data stream's failure store stays restricted whichever name reaches it: the
    // stream's `::failures`, a failure index named directly, or `*::failures`. A failure store's
    // rollover takes nothing from its body, as a data stream's doesn't.
    {
        use reqwest::Method;
        let c = e.post("/v1/search/clusters", json!({"name": "fsx"})).await;
        let (u, p) = creds(&c);
        for (m, path, body) in [
            (Method::PUT, "/_index_template/fleet-x", json!({"index_patterns": [".fleet-x*"], "data_stream": {}, "template": {"data_stream_options": {"failure_store": {"enabled": true}}}})),
            (Method::PUT, "/_data_stream/.fleet-x", Value::Null),
            (Method::POST, "/.fleet-x/_doc?refresh=true", json!({"@timestamp": "not a date"})),
            (Method::PUT, "/_security/role/everything", json!({"indices": [{"names": ["*"], "privileges": ["read", "read_failure_store"]}]})),
            (Method::PUT, "/_security/user/ev", json!({"password": "ev-pass-1", "roles": ["everything"]})),
        ] {
            let (s, v) = e.es(&u, &p, m, path, Some(body).filter(|b| !b.is_null())).await;
            assert!(s < 300, "{path}: {v}");
        }
        let (_, v) = e.es(&u, &p, Method::GET, "/_data_stream/.fleet-x", None).await;
        let failures = v["data_streams"][0]["failure_store"]["indices"][0]["index_name"].as_str().unwrap_or_else(|| panic!("a failure index: {v}")).to_string();
        for path in ["/.fleet-x::failures/_search".to_string(), format!("/{failures}/_search")] {
            let (s, v) = e.es("ev@fsx", "ev-pass-1", Method::POST, &path, Some(json!({}))).await;
            assert_eq!(s, 403, "{path}: {v}");
        }
        let (s, v) = e.es("ev@fsx", "ev-pass-1", Method::POST, "/*::failures/_search?expand_wildcards=all", Some(json!({}))).await;
        assert!(s == 200 && !v.to_string().contains("not a date"), "{s} {v}");
        let (s, v) = e.es(&u, &p, Method::POST, "/.fleet-x::failures/_rollover", Some(json!({"aliases": {"fx": {}}}))).await;
        assert_eq!(s, 400, "{v}");
    }

    // An index API's wildcards are authorized as the API expands them: a data key on `tenant-a-*`
    // can't open, set or map another tenant's closed index through a wildcard that, expanded as
    // open indices only, would have matched nothing to check (`_open` expands closed indices,
    // `PUT _settings` and `PUT _mapping` open and closed ones), on either flavor.
    {
        let e = &e;
        let call = |k: &Value, m: reqwest::Method, path: &str, b: Option<Value>| {
            let path = path.to_string();
            let k = k.clone();
            async move {
                match k["api_key"].as_str() {
                    Some(key) => as_key(e, key, m, &path, b).await,
                    None => e.es(k["username"].as_str().unwrap(), k["password"].as_str().unwrap(), m, &path, b).await,
                }
            }
        };
        use reqwest::Method;
        for flavor in ["elasticsearch", "opensearch"] {
            let name = format!("wild-{flavor}");
            let c = e.post("/v1/search/clusters", json!({"name": name, "flavor": flavor})).await;
            let owner = json!({"username": c["username"], "password": c["password"]});
            for path in ["/tenant-a-1/_doc/1?refresh=true", "/tenant-b-1/_doc/1?refresh=true"] {
                let (s, v) = call(&owner, Method::PUT, path, Some(json!({"t": "x"}))).await;
                assert!(s < 300, "{flavor} {path}: {s} {v}");
            }
            assert_eq!(call(&owner, Method::POST, "/tenant-b-1/_close", None).await.0, 200, "{flavor}");
            let key = e.post(&format!("/v1/search/clusters/{name}/keys"), json!({"name": "a", "access": "data", "indices": ["tenant-a-*"]})).await;
            for (m, path, body) in [
                (Method::POST, "/tenant-b-*/_open", None),
                (Method::PUT, "/tenant-b-*/_settings", Some(json!({"index.blocks.read_only": true}))),
                (Method::PUT, "/tenant-b-*/_mapping", Some(json!({"properties": {"n": {"type": "long"}}}))),
            ] {
                let (s, v) = call(&key, m.clone(), path, body).await;
                assert_eq!(s, 403, "{flavor} {m} {path}: {v}");
            }
            let (_, v) = call(&owner, Method::GET, "/_cat/indices/tenant-b-1?format=json&h=status&expand_wildcards=all", None).await;
            assert_eq!(v[0]["status"], "close", "{flavor}: tenant-b-1 still closed: {v}");
            let (_, v) = call(&owner, Method::GET, "/tenant-b-1/_settings?expand_wildcards=all", None).await;
            assert!(v["tenant-b-1"]["settings"]["index"]["blocks"].is_null(), "{flavor}: no block set: {v}");
            // Its own: opened.
            assert_eq!(call(&owner, Method::POST, "/tenant-a-1/_close", None).await.0, 200, "{flavor}");
            let (s, v) = call(&key, Method::POST, "/tenant-a-*/_open", None).await;
            assert_eq!(s, 200, "{flavor}: {v}");
        }
    }
}

/// Runs `POST {path}?wait_for_completion=false` as the cluster's owner and waits for its result
/// to be stored in `.tasks`.
async fn stored_task(e: &Env, u: &str, p: &str, path: &str, body: Value) -> String {
    let (s, v) = e.es(u, p, reqwest::Method::POST, &format!("{path}?wait_for_completion=false"), Some(body)).await;
    let task = v["task"].as_str().unwrap_or_else(|| panic!("{s} {v}")).to_string();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    // Completed in memory first, then `.tasks` made for its result: wait for both.
    loop {
        let (_, t) = e.es(u, p, reqwest::Method::GET, &format!("/_tasks/{task}"), None).await;
        let (s, _) = e.es(u, p, reqwest::Method::GET, "/.tasks/_count", None).await;
        if t["completed"] == true && s == 200 {
            return task;
        }
        assert!(std::time::Instant::now() < deadline, "{t}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[path = "control/cloud_repositories.rs"]
mod cloud_repositories;
#[path = "control/grpc.rs"]
mod grpc;
#[path = "control/roll_stream.rs"]
mod roll_stream;
#[path = "control/roll_postgres.rs"]
mod roll_postgres;
use grpc::grpc;

fn gzip(raw: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    enc.write_all(raw).unwrap();
    enc.finish().unwrap()
}

/// A tenant's bucket is someone else's input. Repository data that parses past its bounds, a
/// document larger than any write could send and a listing that never ends fail without being
/// held; index names and global state the APIs would refuse fail the restore.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_s3_repository_bounds_what_a_bucket_holds() {
    use std::io::Read;
    let (endpoint, bucket) = MockBucket::start().await;
    let e = env_with(|c| c.node_settings.push((search_control::S3_ALLOW_PRIVATE.into(), "true".into()))).await;
    let (u, p) = creds(&e.post("/v1/search/clusters", json!({"name": "bounds"})).await);
    let es = |method: reqwest::Method, path: &'static str, body: Option<Value>| e.es(&u, &p, method, path, body);
    let repo = json!({"type": "s3", "settings": {"bucket": "backups", "base_path": "prod", "endpoint": endpoint, "path_style_access": true}});
    assert_eq!(es(reqwest::Method::PUT, "/docs/_doc/1?refresh=true", Some(json!({"n": 1}))).await.0, 201);
    assert_eq!(es(reqwest::Method::PUT, "/_snapshot/backup", Some(repo)).await.0, 200);
    let (s, v) = es(reqwest::Method::PUT, "/_snapshot/backup/one?wait_for_completion=true", Some(json!({"indices": "docs", "include_global_state": true}))).await;
    assert_eq!(s, 200, "{v}");
    let object = |k: &str| bucket.objects.lock().unwrap().get(k).cloned().unwrap();
    let put = |k: String, v: Vec<u8>| bucket.objects.lock().unwrap().insert(k, v);
    let latest: i64 = String::from_utf8(object("prod/roll/index.latest")).unwrap().trim().parse().unwrap();
    let mut text = Vec::new();
    flate2::read::GzDecoder::new(&object(&format!("prod/roll/index-{latest}"))[..]).read_to_end(&mut text).unwrap();
    let data: Value = serde_json::from_slice(&text).unwrap();
    // Each change is committed as the next generation, as another writer would.
    let mut generation = latest;
    let mut commit = |edit: &dyn Fn(&mut Value)| {
        generation += 1;
        let mut d = data.clone();
        d["generation"] = json!(generation);
        edit(&mut d["snapshots"][0]);
        put(format!("prod/roll/index-{generation}"), gzip(d.to_string().as_bytes()));
        put("prod/roll/index.latest".into(), generation.to_string().into_bytes());
    };
    let restore = |body: Value| e.es(&u, &p, reqwest::Method::POST, "/_snapshot/backup/one/_restore?wait_for_completion=true", Some(body));
    let mut problems = Vec::new();
    let mut expect = |what: &str, (s, v): (u16, Value), status: u16, text: &str| {
        if s != status || !v.to_string().contains(text) {
            let problem = format!("{what}: wanted {status} with [{text}], got {s} {v}");
            eprintln!("{problem}");
            problems.push(problem);
        }
    };

    // A document longer than `http.max_content_length` (100mb), though the chunk is small.
    let chunk = bucket.keys("prod/roll/indices/").into_iter().find(|k| k.ends_with(".0.gz")).unwrap();
    let saved = object(&chunk);
    put(chunk.clone(), gzip(format!("{{\"id\":\"1\",\"routing\":null,\"seq_no\":0,\"primary_term\":1,\"version\":1,\"len\":{}}}\n", 200 << 20).as_bytes()));
    expect("oversized document", restore(json!({"rename_pattern": "docs", "rename_replacement": "big"})).await, 500, "out of bounds");
    put(chunk, saved);


    // Names and global state the APIs refuse.
    commit(&|s| {
        s["indices"] = json!(["_x"]);
        let meta = s["index_meta"]["docs"].take();
        s["index_meta"] = json!({"_x": meta});
    });
    expect("index name", restore(json!({})).await, 400, "invalid_index_name_exception");
    commit(&|s| s["global"]["persistent"] = json!({"cluster.election.back_off_time": "1s"}));
    expect("static setting", restore(json!({"include_global_state": true, "rename_pattern": "docs", "rename_replacement": "g1"})).await, 400, "not dynamically updateable");
    commit(&|s| s["global"]["pipelines"] = json!({"p": {"processors": [{"no_such_processor": {}}]}}));
    expect("pipeline", restore(json!({"include_global_state": true, "rename_pattern": "docs", "rename_replacement": "g2"})).await, 400, "no_such_processor");
    let (_, v) = es(reqwest::Method::GET, "/_cat/indices?format=json&h=index", None).await;
    let restored = v.as_array().into_iter().flatten().any(|i| ["_x", "g1", "g2"].contains(&i["index"].as_str().unwrap_or_default()));
    expect("nothing restored", (200, json!(restored)), 200, "false");


    // Repository data that would parse into more values than its bound (its inflated size is
    // bounded too: `inflate`'s unit test). Unbounded, this one aborts the process.
    generation += 1;
    let mut dense = b"[".to_vec();
    dense.extend(b"0,".repeat(9 << 20));
    dense.extend(b"0]");
    put(format!("prod/roll/index-{generation}"), gzip(&dense));
    expect("value bomb", es(reqwest::Method::GET, "/_snapshot/backup/_all", None).await, 500, "values");
    bucket.objects.lock().unwrap().remove(&format!("prod/roll/index-{generation}"));


    // A listing that never ends.
    bucket.endless.store(true, std::sync::atomic::Ordering::Relaxed);
    let cleanup = tokio::time::timeout(Duration::from_secs(60), es(reqwest::Method::POST, "/_snapshot/backup/_cleanup", None)).await;
    expect("endless listing", cleanup.unwrap_or((0, Value::Null)), 500, "listing");
    assert!(problems.is_empty(), "{problems:#?}");
}

/// A bucket location holding another program's repository (Elasticsearch's, finished or not, or
/// an upload in parts) is someone else's: roll neither registers, writes nor cleans it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_s3_repository_leaves_other_programs_repositories_alone() {
    let (endpoint, bucket) = MockBucket::start().await;
    let e = env_with(|c| c.node_settings.push((search_control::S3_ALLOW_PRIVATE.into(), "true".into()))).await;
    let (u, p) = creds(&e.post("/v1/search/clusters", json!({"name": "bounds"})).await);
    let es = |method: reqwest::Method, path: &'static str, body: Option<Value>| e.es(&u, &p, method, path, body);
    let repo = json!({"type": "s3", "settings": {"bucket": "backups", "base_path": "prod", "endpoint": endpoint, "path_style_access": true}});
    assert_eq!(es(reqwest::Method::PUT, "/docs/_doc/1?refresh=true", Some(json!({"n": 1}))).await.0, 201);
    assert_eq!(es(reqwest::Method::PUT, "/_snapshot/backup", Some(repo)).await.0, 200);
    let (s, v) = es(reqwest::Method::PUT, "/_snapshot/backup/one?wait_for_completion=true", Some(json!({"indices": "docs", "include_global_state": true}))).await;
    assert_eq!(s, 200, "{v}");
    let object = |k: &str| bucket.objects.lock().unwrap().get(k).cloned().unwrap();
    let put = |k: String, v: Vec<u8>| bucket.objects.lock().unwrap().insert(k, v);
    let mut problems = Vec::new();
    let mut expect = |what: &str, (s, v): (u16, Value), status: u16, text: &str| {
        if s != status || !v.to_string().contains(text) {
            let problem = format!("{what}: wanted {status} with [{text}], got {s} {v}");
            eprintln!("{problem}");
            problems.push(problem);
        }
    };

    // Elasticsearch's repository at base path `roll`, under a roll repository at the bucket's
    // root (whose own files would be under `roll/`): neither a cleanup nor a snapshot touches it.
    let root = json!({"type": "s3", "settings": {"bucket": "backups", "endpoint": endpoint, "path_style_access": true}});
    assert_eq!(es(reqwest::Method::PUT, "/_snapshot/root", Some(root)).await.0, 200);
    put("roll/index.latest".into(), 20i64.to_be_bytes().to_vec());
    put("roll/indices/Xq/0/__a".into(), b"shard data".to_vec());
    expect("cleanup", es(reqwest::Method::POST, "/_snapshot/root/_cleanup", None).await, 500, "isn't roll's");
    expect("snapshot", es(reqwest::Method::PUT, "/_snapshot/root/s?wait_for_completion=true", Some(json!({"indices": "docs"}))).await, 500, "isn't roll's");
    assert_eq!(object("roll/index.latest"), 20i64.to_be_bytes());
    assert_eq!(object("roll/indices/Xq/0/__a"), b"shard data");
    // Elasticsearch finding its generation by listing writes no `index.latest`: its `index-N` and
    // shard files under the prefix still make it someone else's. Registering it is refused;
    // registered anyway (no `verify`), it is neither written nor cleaned, and a listing across
    // repositories fails as Elasticsearch's does.
    put("nested/roll/index-5".into(), br#"{"min_version":"7.12.0","uuid":"u","snapshots":[]}"#.to_vec());
    put("nested/roll/indices/Xq/0/__b".into(), b"shard data".to_vec());
    let nested = json!({"type": "s3", "settings": {"bucket": "backups", "base_path": "nested", "endpoint": endpoint, "path_style_access": true}});
    expect("register", es(reqwest::Method::PUT, "/_snapshot/nested", Some(nested.clone())).await, 500, "isn't roll's");
    expect("not registered", es(reqwest::Method::GET, "/_snapshot/nested", None).await, 404, "repository_missing_exception");
    assert_eq!(es(reqwest::Method::PUT, "/_snapshot/nested?verify=false", Some(nested)).await.0, 200);
    expect("cleanup without index.latest", es(reqwest::Method::POST, "/_snapshot/nested/_cleanup", None).await, 500, "isn't roll's");
    expect("snapshot without index.latest", es(reqwest::Method::PUT, "/_snapshot/nested/s?wait_for_completion=true", Some(json!({"indices": "docs"}))).await, 500, "isn't roll's");
    expect("listing", es(reqwest::Method::GET, "/_snapshot/_all/_all", None).await, 500, "isn't roll's");
    assert_eq!(object("nested/roll/indices/Xq/0/__b"), b"shard data");
    assert!(bucket.keys("nested/").len() == 2, "{:?}", bucket.keys("nested/"));
    // Elasticsearch's first snapshot before it's finalized: only its shard files are there.
    put("mid/roll/indices/Xq/0/__c".into(), b"shard data".to_vec());
    put("mid/roll/indices/Xq/0/snap-Yz.dat".into(), b"shard snapshot".to_vec());
    let mid = json!({"type": "s3", "settings": {"bucket": "backups", "base_path": "mid", "endpoint": endpoint, "path_style_access": true}});
    assert_eq!(es(reqwest::Method::PUT, "/_snapshot/mid?verify=false", Some(mid)).await.0, 200);
    expect("snapshot beside a first snapshot", es(reqwest::Method::PUT, "/_snapshot/mid/s?wait_for_completion=true", Some(json!({"indices": "docs"}))).await, 500, "isn't roll's");
    expect("cleanup beside a first snapshot", es(reqwest::Method::POST, "/_snapshot/mid/_cleanup", None).await, 500, "isn't roll's");
    assert!(bucket.keys("mid/").len() == 2, "{:?}", bucket.keys("mid/"));

    // Another program's upload in parts under `indices/` makes a location someone else's.
    bucket.uploads.lock().unwrap().insert("es-upload".into(), ("parts/roll/indices/Xq/0/__e".into(), Default::default()));
    let parts = json!({"type": "s3", "settings": {"bucket": "backups", "base_path": "parts", "endpoint": endpoint, "path_style_access": true}});
    expect("an upload in progress", es(reqwest::Method::PUT, "/_snapshot/parts", Some(parts)).await, 500, "isn't roll's");

    assert!(problems.is_empty(), "{problems:#?}");
}

/// `index-N` is the commit among other writers of one bucket: roll moves on from another roll
/// writer's, takes its own back out from Elasticsearch's, and commits while `index.latest` can't
/// be written.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_s3_repository_commits_among_other_writers() {
    let (endpoint, bucket) = MockBucket::start().await;
    let e = env_with(|c| c.node_settings.push((search_control::S3_ALLOW_PRIVATE.into(), "true".into()))).await;
    let (u, p) = creds(&e.post("/v1/search/clusters", json!({"name": "bounds"})).await);
    let es = |method: reqwest::Method, path: &'static str, body: Option<Value>| e.es(&u, &p, method, path, body);
    let repo = json!({"type": "s3", "settings": {"bucket": "backups", "base_path": "prod", "endpoint": endpoint, "path_style_access": true}});
    assert_eq!(es(reqwest::Method::PUT, "/docs/_doc/1?refresh=true", Some(json!({"n": 1}))).await.0, 201);
    assert_eq!(es(reqwest::Method::PUT, "/_snapshot/backup", Some(repo)).await.0, 200);
    let (s, v) = es(reqwest::Method::PUT, "/_snapshot/backup/one?wait_for_completion=true", Some(json!({"indices": "docs", "include_global_state": true}))).await;
    assert_eq!(s, 200, "{v}");
    let object = |k: &str| bucket.objects.lock().unwrap().get(k).cloned().unwrap();
    let put = |k: String, v: Vec<u8>| bucket.objects.lock().unwrap().insert(k, v);
    let mut problems = Vec::new();
    let mut expect = |what: &str, (s, v): (u16, Value), status: u16, text: &str| {
        if s != status || !v.to_string().contains(text) {
            let problem = format!("{what}: wanted {status} with [{text}], got {s} {v}");
            eprintln!("{problem}");
            problems.push(problem);
        }
    };

    // `index-N` is the commit, and `index.latest` moves only from the version read. Another roll
    // writer's newer one, written meanwhile, built on it: it stays. Elasticsearch's, written
    // meanwhile: roll's `index-N` and everything the snapshot uploaded go again.
    let newest = || bucket.keys("prod/roll/index-").iter().filter_map(|k| k.rsplit('-').next()?.parse::<i64>().ok()).max().unwrap();
    // Another roll writer's older one (their writes landing out of order): moved on from.
    *bucket.latest_race.lock().unwrap() = Some(b"1".to_vec());
    expect("behind another writer", es(reqwest::Method::PUT, "/_snapshot/backup/behind?wait_for_completion=true", Some(json!({"indices": "docs"}))).await, 200, "SUCCESS");
    assert_eq!(object("prod/roll/index.latest"), newest().to_string().into_bytes());
    let next = newest() + 1;
    *bucket.latest_race.lock().unwrap() = Some((next + 1).to_string().into_bytes());
    expect("passed by another writer", es(reqwest::Method::PUT, "/_snapshot/backup/passed?wait_for_completion=true", Some(json!({"indices": "docs"}))).await, 200, "SUCCESS");
    assert_eq!(newest(), next, "the index-N another writer built on stays");
    expect("listed past a missing index.latest generation", es(reqwest::Method::GET, "/_snapshot/backup/passed", None).await, 200, "SUCCESS");
    put("prod/roll/index.latest".into(), next.to_string().into_bytes());
    let before = bucket.keys("prod/");
    *bucket.latest_race.lock().unwrap() = Some(7i64.to_be_bytes().to_vec());
    expect("taken by Elasticsearch", es(reqwest::Method::PUT, "/_snapshot/backup/taken?wait_for_completion=true", Some(json!({"indices": "docs"}))).await, 500, "isn't roll's any more");
    // Its `index-N` and shard files went (the delete conditional on what it wrote); chunks are
    // left to `_cleanup`.
    let left: Vec<String> = bucket.keys("prod/").into_iter().filter(|k| !before.contains(k)).collect();
    assert!(left.iter().all(|k| k.ends_with(".gz")), "{left:?}");
    put("prod/roll/index.latest".into(), next.to_string().into_bytes());
    // An `index.latest` that can't be written after `index-N` leaves each snapshot listed with
    // every file it needs, and the generations readers start from in place; once the store
    // takes it again, the next commit moves it.
    bucket.fail_latest.store(true, std::sync::atomic::Ordering::Relaxed);
    for n in 1..=8 {
        let (s, v) = e.es(&u, &p, reqwest::Method::PUT, &format!("/_snapshot/backup/late{n}?wait_for_completion=true"), Some(json!({"indices": "docs"}))).await;
        expect("committed without index.latest", (s, v), 200, "SUCCESS");
    }
    bucket.fail_latest.store(false, std::sync::atomic::Ordering::Relaxed);
    expect("caught up", es(reqwest::Method::PUT, "/_snapshot/backup/caught-up?wait_for_completion=true", Some(json!({"indices": "docs"}))).await, 200, "SUCCESS");
    assert_eq!(object("prod/roll/index.latest"), newest().to_string().into_bytes());
    let (_, v) = es(reqwest::Method::GET, "/_snapshot/backup/_all", None).await;
    let listed: Vec<&str> = v["snapshots"].as_array().into_iter().flatten().filter_map(|s| s["snapshot"].as_str()).collect();
    assert!(["behind", "passed", "late1", "late8", "caught-up"].iter().all(|n| listed.contains(n)) && !listed.contains(&"taken"), "{listed:?}");
    expect("restored", e.es(&u, &p, reqwest::Method::POST, "/_snapshot/backup/late1/_restore?wait_for_completion=true", Some(json!({"rename_pattern": "docs", "rename_replacement": "late"}))).await, 200, "late");
    assert!(problems.is_empty(), "{problems:#?}");
}

/// Snapshots and deletes running at once in one repository: two snapshots of one index, a delete
/// while a snapshot commits and a snapshot while a delete commits each leave what's committed
/// whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn snapshots_and_deletes_of_one_repository_wait_for_each_other() {
    let (endpoint, bucket) = MockBucket::start().await;
    let e = env_with(|c| c.node_settings.push((search_control::S3_ALLOW_PRIVATE.into(), "true".into()))).await;
    let (u, p) = creds(&e.post("/v1/search/clusters", json!({"name": "bounds"})).await);
    let es = |method: reqwest::Method, path: &'static str, body: Option<Value>| e.es(&u, &p, method, path, body);
    let repo = json!({"type": "s3", "settings": {"bucket": "backups", "base_path": "prod", "endpoint": endpoint, "path_style_access": true}});
    assert_eq!(es(reqwest::Method::PUT, "/docs/_doc/1?refresh=true", Some(json!({"n": 1}))).await.0, 201);
    assert_eq!(es(reqwest::Method::PUT, "/_snapshot/backup", Some(repo)).await.0, 200);
    let (s, v) = es(reqwest::Method::PUT, "/_snapshot/backup/one?wait_for_completion=true", Some(json!({"indices": "docs", "include_global_state": true}))).await;
    assert_eq!(s, 200, "{v}");
    let mut problems = Vec::new();
    let mut expect = |what: &str, (s, v): (u16, Value), status: u16, text: &str| {
        if s != status || !v.to_string().contains(text) {
            let problem = format!("{what}: wanted {status} with [{text}], got {s} {v}");
            eprintln!("{problem}");
            problems.push(problem);
        }
    };

    // Two snapshots of one index taken at once upload its new segment under the same keys: one
    // failing after the other committed leaves the committed one whole.
    assert_eq!(es(reqwest::Method::PUT, "/docs/_doc/fresh?refresh=true", Some(json!({"n": 2}))).await.0, 201);
    let (arrived, release) = (Arc::new(tokio::sync::Notify::new()), Arc::new(tokio::sync::Notify::new()));
    *bucket.hold_index.lock().unwrap() = Some((arrived.clone(), release.clone()));
    let first = es(reqwest::Method::PUT, "/_snapshot/backup/first?wait_for_completion=true", Some(json!({"indices": "docs"})));
    let second = async {
        arrived.notified().await;
        let r = es(reqwest::Method::PUT, "/_snapshot/backup/second?wait_for_completion=true", Some(json!({"indices": "docs"}))).await;
        release.notify_one();
        r
    };
    let (first, second) = tokio::join!(first, second);
    expect("committed while the other waited", second, 200, "SUCCESS");
    expect("refused after the other committed", first, 500, "concurrent modification");
    expect("the committed one restores", e.es(&u, &p, reqwest::Method::POST, "/_snapshot/backup/second/_restore?wait_for_completion=true", Some(json!({"rename_pattern": "docs", "rename_replacement": "second"}))).await, 200, "second");
    // Deleting a snapshot waits for those running in the repository: `third`, held as it
    // commits and reusing `second`'s new segment, is recorded before `second` goes, and keeps it.
    let (arrived, release) = (Arc::new(tokio::sync::Notify::new()), Arc::new(tokio::sync::Notify::new()));
    *bucket.hold_index.lock().unwrap() = Some((arrived.clone(), release.clone()));
    let third = es(reqwest::Method::PUT, "/_snapshot/backup/third?wait_for_completion=true", Some(json!({"indices": "docs"})));
    let deleting = async {
        arrived.notified().await;
        let released = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            release.notify_one();
        };
        tokio::join!(es(reqwest::Method::DELETE, "/_snapshot/backup/second", None), released).0
    };
    let (third, deleted) = tokio::join!(third, deleting);
    expect("taken while a deletion waited", third, 200, "SUCCESS");
    expect("deleted after it", deleted, 200, "acknowledged");
    expect("restores what it reused", e.es(&u, &p, reqwest::Method::POST, "/_snapshot/backup/third/_restore?wait_for_completion=true", Some(json!({"rename_pattern": "docs", "rename_replacement": "third"}))).await, 200, "third");
    // The other way round: a snapshot starting while a deletion runs waits for it. `fourth`
    // alone holds a new segment; with its DELETE held as it commits, `fifth` starts, and doesn't
    // take `fourth` as its base (it would reuse that segment's chunks as they go).
    assert_eq!(es(reqwest::Method::PUT, "/docs/_doc/fresher?refresh=true", Some(json!({"n": 3}))).await.0, 201);
    expect("fourth", es(reqwest::Method::PUT, "/_snapshot/backup/fourth?wait_for_completion=true", Some(json!({"indices": "docs"}))).await, 200, "SUCCESS");
    let (arrived, release) = (Arc::new(tokio::sync::Notify::new()), Arc::new(tokio::sync::Notify::new()));
    *bucket.hold_index.lock().unwrap() = Some((arrived.clone(), release.clone()));
    let deleting = es(reqwest::Method::DELETE, "/_snapshot/backup/fourth", None);
    let starting = async {
        arrived.notified().await;
        let released = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            release.notify_one();
        };
        tokio::join!(es(reqwest::Method::PUT, "/_snapshot/backup/fifth?wait_for_completion=true", Some(json!({"indices": "docs"}))), released).0
    };
    let (deleted, fifth) = tokio::join!(deleting, starting);
    expect("deleted while a snapshot waited", deleted, 200, "acknowledged");
    expect("taken after it", fifth, 200, "SUCCESS");
    expect("restores without the deleted base", e.es(&u, &p, reqwest::Method::POST, "/_snapshot/backup/fifth/_restore?wait_for_completion=true", Some(json!({"rename_pattern": "docs", "rename_replacement": "fifth"}))).await, 200, "fifth");
    assert!(problems.is_empty(), "{problems:#?}");
}

/// The host of a URL (its cluster's name on the edge, a node's address otherwise).
fn host_of(url: &str) -> String {
    reqwest::Url::parse(url).unwrap().host_str().unwrap_or_default().to_string()
}

/// Deleted clusters are kept for the node's window (`deleted_retention`, 7 days) and restorable by
/// their owner, without the links removed meanwhile; the sweep purges them after it.
#[tokio::test]
async fn deleted_clusters_are_kept_for_their_window() {
    let e = env().await;

    // Deleted clusters are kept for the node's window (`deleted_retention`, 7 days): gone from the
    // list and the REST port at once, with their name free for their owner, listed under `?deleted=true`, and
    // restorable by their owner (or the operator) with their data, settings, owner and password;
    // under another name when someone took theirs.
    {
        let (s, c) = e.call_as("ann", reqwest::Method::POST, "/v1/search/clusters", Some(json!({"name": "keep", "max_in_flight": 8}))).await;
        assert_eq!(s, 200, "{c}");
        let id = c["id"].as_str().unwrap().to_string();
        let (_, pw) = creds(&c);
        let (s, v) = e.es("keep", &pw, reqwest::Method::PUT, "/notes/_doc/1?refresh=true", Some(json!({"text": "kept"}))).await;
        assert_eq!(s, 201, "{v}");
        let path = format!("/v1/search/clusters/{id}");
        let delete = || e.call_as("ann", reqwest::Method::DELETE, &path, None);
        let deleted = |who: &'static str| {
            let e = &e;
            async move {
                let (s, v) = e.call_as(who, reqwest::Method::GET, "/v1/search/clusters?deleted=true", None).await;
                assert_eq!(s, 200, "{v}");
                v.as_array().unwrap().clone()
            }
        };

        // Deleted: gone from the list and the REST port, listed as deleted with its purge date.
        assert_eq!(delete().await.0, 200);
        let (_, list) = e.call_as("ann", reqwest::Method::GET, "/v1/search/clusters", None).await;
        assert!(list.as_array().unwrap().is_empty(), "{list}");
        assert_eq!(e.es("keep", &pw, reqwest::Method::GET, "/", None).await.0, 401);
        let gone = deleted("ann").await;
        assert_eq!((gone.len(), gone[0]["id"].as_str(), gone[0]["name"].as_str()), (1, Some(id.as_str()), Some("keep")), "{gone:?}");
        let (at, purge) = (gone[0]["deleted_at"].as_i64().unwrap(), gone[0]["purge_at"].as_i64().unwrap());
        assert_eq!(purge - at, 7 * 86_400);
        assert!(gone[0].get("password").is_none());
        // Someone else neither sees nor restores it.
        assert!(deleted("bob").await.is_empty());
        let (s, _) = e.call_as("bob", reqwest::Method::POST, &format!("/v1/search/clusters/{id}/restore"), Some(json!({}))).await;
        assert_eq!(s, 404);

        // Restored under its own name: its data, settings, owner and password are back.
        let (s, r) = e.call_as("ann", reqwest::Method::POST, &format!("/v1/search/clusters/{id}/restore"), None).await;
        assert_eq!(s, 200, "{r}");
        assert_eq!((r["id"].as_str(), r["name"].as_str(), r["owner"].as_str(), r["max_in_flight"].as_i64()), (Some(id.as_str()), Some("keep"), Some("usr_ann"), Some(8)), "{r}");
        assert!(r.get("password").is_none());
        let (s, v) = e.es("keep", &pw, reqwest::Method::GET, "/notes/_doc/1", None).await;
        assert_eq!((s, v["_source"]["text"].as_str()), (200, Some("kept")), "{v}");
        assert!(deleted("ann").await.is_empty());
        let (s, _) = e.call_as("ann", reqwest::Method::POST, &format!("/v1/search/clusters/{id}/restore"), None).await;
        assert_eq!(s, 404, "a live cluster has nothing to restore");

        // Deleted again: the name is held for ann, and reads to bob as a live one's does. Only the
        // operator lets it go.
        assert_eq!(delete().await.0, 200);
        let bobs = || e.call_as("bob", reqwest::Method::POST, "/v1/search/clusters", Some(json!({"name": "keep"})));
        let free = |who: Option<&'static str>| {
            let e = &e;
            async move {
                let path = "/v1/search/held-names/keep";
                match who {
                    Some(who) => e.call_as(who, reqwest::Method::DELETE, path, None).await.0,
                    None => e.call(reqwest::Method::DELETE, path, None).await.0,
                }
            }
        };
        assert_eq!(bobs().await, (409, json!({ "error": "That name isn't free" })));
        assert_eq!((free(Some("bob")).await, free(None).await, free(None).await), (403, 204, 404));

        // Someone takes the name: restoring under it is a conflict, under another name it works,
        // with the same password and the new name as the user.
        let (s, other) = e.call_as("bob", reqwest::Method::POST, "/v1/search/clusters", Some(json!({"name": "keep"}))).await;
        assert_eq!(s, 200, "{other}");
        let (s, v) = e.call_as("ann", reqwest::Method::POST, &format!("/v1/search/clusters/{id}/restore"), None).await;
        assert_eq!(s, 409, "{v}");
        assert!(v["error"].as_str().unwrap().contains("\"name\""), "{v}");
        let (s, r) = e.call_as("ann", reqwest::Method::POST, &format!("/v1/search/clusters/{id}/restore"), Some(json!({"name": "keep-2"}))).await;
        assert_eq!(s, 200, "{r}");
        assert_eq!((r["name"].as_str(), r["username"].as_str()), (Some("keep-2"), Some("keep-2")), "{r}");
        let (s, v) = e.es("keep-2", &pw, reqwest::Method::GET, "/notes/_doc/1", None).await;
        assert_eq!((s, v["_source"]["text"].as_str()), (200, Some("kept")), "{v}");
        // Bob's cluster of that name is his own, empty one.
        let (bu, bp) = creds(&other);
        let (s, v) = e.es(&bu, &bp, reqwest::Method::GET, "/_mapping", None).await;
        assert_eq!((s, index_names(&v)), (200, Vec::<String>::new()));
    }

    // A project's cluster's name is the project's to take again, at once and whoever of it asks;
    // not another project's, nor its maker's outside it. A branch's name is its parent's project's,
    // and a cluster restored under another name leaves its old one held.
    {
        let make = |who: &'static str, project: Option<&'static str>, body: Value| {
            let mut req = e.http.post(format!("{}/v1/search/clusters", e.api)).header("x-test-as", who).json(&body);
            if let Some(p) = project {
                req = req.header("x-test-project", p);
            }
            async move {
                let r = req.send().await.unwrap();
                (r.status().as_u16(), r.json::<Value>().await.unwrap())
            }
        };
        // What rolld does once a cluster made in a project has its home there.
        let home = |v: &Value| {
            let id = v["id"].as_str().unwrap().to_string();
            e.control.store.disown(&id).unwrap();
            e.control.store.set_project(&id, Some("prj_a")).unwrap();
            id
        };
        let delete = |id: String| {
            let e = &e;
            async move { assert_eq!(e.call(reqwest::Method::DELETE, &format!("/v1/search/clusters/{id}"), None).await.0, 200) }
        };
        let named = |n: &str| json!({ "name": n });
        let (s, v) = make("ann", Some("prj_a"), named("shared")).await;
        assert_eq!(s, 200, "{v}");
        let first = home(&v);
        let branch = e.post(&format!("/v1/search/clusters/{first}/branches"), named("shared-b")).await["id"].as_str().unwrap().to_string();
        delete(branch).await;
        delete(first.clone()).await;
        for (who, project, name) in [("bob", Some("prj_b"), "shared"), ("bob", None, "shared"), ("ann", None, "shared"), ("bob", Some("prj_b"), "shared-b")] {
            assert_eq!(make(who, project, named(name)).await, (409, json!({ "error": "That name isn't free" })), "{who} in {project:?}: {name}");
        }
        let (s, v) = make("bob", Some("prj_a"), named("shared-b")).await;
        assert_eq!(s, 200, "{v}");
        delete(home(&v)).await;

        let restored = e.post(&format!("/v1/search/clusters/{first}/restore"), named("shared-2")).await;
        assert_eq!(restored["name"], "shared-2");
        assert_eq!(make("bob", Some("prj_b"), named("shared")).await.0, 409, "its old address");
        let (s, v) = make("bob", Some("prj_a"), named("shared")).await;
        assert_eq!(s, 200, "{v}");
        // One restored under its own name frees nothing and holds nothing: it's live.
        let second = home(&v);
        delete(second.clone()).await;
        assert_eq!(e.post(&format!("/v1/search/clusters/{second}/restore"), json!({})).await["name"], "shared");
        assert_eq!(e.call(reqwest::Method::DELETE, "/v1/search/held-names/shared", None).await.0, 404);

        // One whose home isn't in the catalog yet: the name of the operator's branch of it is the
        // operator's to take again, as a preview does that makes its branch anew.
        let unsaid = e.post("/v1/search/clusters", named("unsaid")).await["id"].as_str().unwrap().to_string();
        let its = unsaid.clone();
        e.control.set_home_of(Box::new(move |id| Ok((id == its).then(|| "prj_a".to_string()))));
        let branches = format!("/v1/search/clusters/{unsaid}/branches");
        delete(e.post(&branches, named("unsaid-b")).await["id"].as_str().unwrap().to_string()).await;
        assert_eq!(e.post(&branches, named("unsaid-b")).await["name"], "unsaid-b");
        // The three still deleted go now, so what's purged below is counted alone.
        assert_eq!(e.control.purge_deleted(search_control::control::now() + 8 * 86_400).await.unwrap(), 3);
    }

    // A link removed while its cluster is deleted stays removed after a restore: roll secrets'
    // unlink (the keys route) and an app's (`revoke_link`) reach a kept cluster, and the restore
    // revokes what they named before it answers. A key still linked works again.
    {
        let c = e.post("/v1/search/clusters", json!({"name": "relink"})).await;
        let id = c["id"].as_str().unwrap().to_string();
        let unlinked = e.post(&format!("/v1/search/clusters/{id}/keys"), json!({"name": "roll secrets prod ES_KEY", "access": "data"})).await;
        let linked = e.post(&format!("/v1/search/clusters/{id}/keys"), json!({"name": "roll secrets dev ES_KEY", "access": "data"})).await;
        let app = e.control.mint_link(&id, "svc_1").await.unwrap();
        let app_key = app.vars.iter().find(|(k, _)| k == "ELASTICSEARCH_API_KEY").unwrap().1.clone();
        let count = |key: &str| {
            let r = e.http.get(format!("{}/notes/_count", e.es)).header("Authorization", format!("ApiKey {key}")).send();
            async move { r.await.unwrap().status().as_u16() }
        };
        let (s, _) = e.call(reqwest::Method::PUT, &format!("/v1/search/clusters/{id}/indices/notes"), Some(json!({}))).await;
        assert_eq!(s, 200);
        for k in [unlinked["api_key"].as_str().unwrap(), linked["api_key"].as_str().unwrap(), &app_key] {
            assert_eq!(count(k).await, 200);
        }

        // Deleted, then unlinked as roll secrets and roll apps do it.
        assert_eq!(e.call(reqwest::Method::DELETE, &format!("/v1/search/clusters/{id}"), None).await.0, 200);
        let (s, v) = e.call(reqwest::Method::DELETE, &format!("/v1/search/clusters/{id}/keys/{}", unlinked["id"].as_str().unwrap()), None).await;
        // Kept with the cluster for its restore (204). Someone who can't see it, or a cluster
        // that isn't there, is still 404.
        assert_eq!(s, 204, "{v}");
        assert_eq!(e.call_as("bob", reqwest::Method::DELETE, &format!("/v1/search/clusters/{id}/keys/k1"), None).await.0, 404);
        assert_eq!(e.call(reqwest::Method::DELETE, "/v1/search/clusters/srch_nothere/keys/k1", None).await.0, 404);
        e.control.revoke_link(&id, &app.kept).await.unwrap();

        // Restored: the unlinked keys stay dead, the linked one works.
        let (s, r) = e.call(reqwest::Method::POST, &format!("/v1/search/clusters/{id}/restore"), None).await;
        assert_eq!(s, 200, "{r}");
        assert_eq!(count(unlinked["api_key"].as_str().unwrap()).await, 401, "roll secrets' unlinked key");
        assert_eq!(count(&app_key).await, 401, "an app's unlinked key");
        assert_eq!(count(linked["api_key"].as_str().unwrap()).await, 200, "a key still linked");
    }

    // After the window the sweep purges a deleted cluster's kept storage as a delete without a
    // window does, and its row; a branch of it keeps the data it shares, through garbage
    // collection too.
    {
        let c = e.post("/v1/search/clusters", json!({"name": "swept"})).await;
        let id = c["id"].as_str().unwrap().to_string();
        let (user, pw) = creds(&c);
        let (s, v) = e.es(&user, &pw, reqwest::Method::PUT, "/notes/_doc/1?refresh=true", Some(json!({"text": "shared"}))).await;
        assert_eq!(s, 201, "{v}");
        let b = e.post("/v1/search/clusters/swept/branches", json!({"name": "swept-b"})).await;
        let (bu, bp) = creds(&b);
        let (s, _) = e.call(reqwest::Method::DELETE, &format!("/v1/search/clusters/{id}"), None).await;
        assert_eq!(s, 200);
        let kept = || async {
            e.objects.list("search/c").await.unwrap().into_iter().filter(|(k, _)| k.contains("/deleted_")).count()
        };
        assert!(kept().await > 0, "the deleted cluster's storage is kept");

        let now = search_control::control::now();
        assert_eq!(e.control.purge_deleted(now).await.unwrap(), 0, "inside the window nothing is purged");
        assert_eq!(e.control.purge_deleted(now + 8 * 86_400).await.unwrap(), 1);
        assert_eq!(kept().await, 0, "its kept storage is gone");
        assert!(e.get("/v1/search/clusters?deleted=true").await.as_array().unwrap().is_empty());
        let (s, _) = e.call(reqwest::Method::POST, &format!("/v1/search/clusters/{id}/restore"), None).await;
        assert_eq!(s, 404);

        // The branch reads the segments it shares from storage, before and after garbage collection.
        for _ in 0..2 {
            assert!(e.post("/v1/search/clusters/swept-b/unload", json!({})).await["unloaded"].as_bool().unwrap());
            e.control.data.collect_garbage(Duration::ZERO).await.unwrap();
            let (s, v) = e.es(&bu, &bp, reqwest::Method::GET, "/notes/_doc/1", None).await;
            assert_eq!((s, v["_source"]["text"].as_str()), (200, Some("shared")), "{v}");
        }
    }
    e.control.shutdown().await.unwrap();
}

/// Cross-cluster search (docs/search/README.md, "Cross-cluster search") over links roll keeps:
/// a person's own clusters, a sleeping remote, a pattern over a link and a loopback, and a link
/// whose maker may no longer administer its target (last: it decides every link's maker).
#[tokio::test]
async fn cross_cluster_search_between_linked_clusters() {
    let e = env().await;

    // Cross-cluster search between one person's clusters (docs/search/README.md, "Cross-cluster
    // search"): linked through roll's API with a cross-cluster key of the remote, which roll keeps
    // sealed and never shows; a search, `_msearch`, `_field_caps`, `_resolve/cluster` and
    // `_resolve/index` reach the remote's indices as `alias:index`, within the key's access; another
    // person's cluster can't be named, and answers as a missing one; revoking the key cuts the link.
    {
        use reqwest::Method;
        let mk = |name: &'static str, who: &'static str| {
            let e = &e;
            async move {
                let (s, c) = e.call_as(who, Method::POST, "/v1/search/clusters", Some(json!({ "name": name }))).await;
                assert_eq!(s, 200, "{c}");
                creds(&c)
            }
        };
        let (app, app_pw) = mk("ann-app", "ann").await;
        let (logs, logs_pw) = mk("ann-logs", "ann").await;
        mk("bob-vault", "bob").await;
        for (u, p, path, doc) in [
            (&app, &app_pw, "/app/_doc/1", json!({ "level": "info", "msg": "app up" })),
            (&logs, &logs_pw, "/logs-1/_doc/1", json!({ "level": "error", "msg": "disk full" })),
            (&logs, &logs_pw, "/logs-1/_doc/2", json!({ "level": "info", "msg": "disk ok" })),
            (&logs, &logs_pw, "/private/_doc/1", json!({ "level": "secret" })),
        ] {
            let (s, v) = e.es(u, p, Method::PUT, &format!("{path}?refresh=true"), Some(doc)).await;
            assert_eq!(s, 201, "{v}");
        }

        // Another person's cluster can't be linked, and answers like one that doesn't exist; so does
        // naming it in the settings.
        for target in ["bob-vault", "nope"] {
            let (s, v) = e.call_as("ann", Method::PUT, "/v1/search/clusters/ann-app/remotes/r", Some(json!({ "cluster": target }))).await;
            assert_eq!((s, v["error"].as_str()), (404, Some(&*format!("no search cluster {target}"))), "{v}");
        }
        let refused: Vec<(u16, Value)> = futures::future::join_all(["bob-vault", "nope"].map(|t| {
            e.es(&app, &app_pw, Method::PUT, "/_cluster/settings", Some(json!({ "persistent": { "cluster.remote.r.mode": "proxy", "cluster.remote.r.proxy_address": t } })))
        }))
        .await;
        assert_eq!(refused[0].0, 400, "{:?}", refused[0]);
        assert_eq!(refused[0].1["error"]["reason"].as_str().map(|r| r.replace("bob-vault", "X")), refused[1].1["error"]["reason"].as_str().map(|r| r.replace("nope", "X")));

        // Her own: linked with a key that may search `logs-*` only.
        let (s, link) = e.call_as("ann", Method::PUT, "/v1/search/clusters/ann-app/remotes/logs", Some(json!({ "cluster": "ann-logs", "access": { "search": [{ "names": ["logs-*"] }] } }))).await;
        assert_eq!((s, link["cluster"].as_str(), link["minted"].as_bool()), (200, Some("ann-logs"), Some(true)), "{link}");
        let key_id = link["key_id"].as_str().unwrap().to_string();
        let (_, listed) = e.call_as("ann", Method::GET, "/v1/search/clusters/ann-app/remotes", None).await;
        assert_eq!(listed["remotes"][0]["alias"], "logs", "{listed}");
        assert!(!listed.to_string().contains("encoded") && !link.to_string().contains("api_key"), "credentials never shown: {listed} {link}");
        let (_, info) = e.es(&app, &app_pw, Method::GET, "/_remote/info", None).await;
        assert_eq!((info["logs"]["connected"].as_bool(), info["logs"]["cluster_credentials"].as_str()), (Some(true), Some("::es_redacted::")), "{info}");

        // One search over both: hits named by cluster, aggregations merged, a `_clusters` section.
        let q = json!({ "query": { "match_all": {} }, "aggs": { "levels": { "terms": { "field": "level.keyword" } } }, "sort": [{ "_index": "asc" }] });
        let (s, v) = e.es(&app, &app_pw, Method::POST, "/app,logs:logs-*/_search", Some(q.clone())).await;
        assert_eq!(s, 200, "{v}");
        let indices: Vec<&str> = v["hits"]["hits"].as_array().unwrap().iter().map(|h| h["_index"].as_str().unwrap()).collect();
        assert_eq!(indices, ["app", "logs:logs-1", "logs:logs-1"], "{v}");
        assert_eq!(v["hits"]["total"]["value"], 3, "{v}");
        let buckets: Vec<(String, i64)> = v["aggregations"]["levels"]["buckets"].as_array().unwrap().iter().map(|b| (b["key"].as_str().unwrap().into(), b["doc_count"].as_i64().unwrap())).collect();
        assert_eq!(buckets, [("info".to_string(), 2), ("error".to_string(), 1)], "{v}");
        assert_eq!((v["_clusters"]["total"].as_i64(), v["_clusters"]["successful"].as_i64()), (Some(2), Some(2)), "{v}");
        assert_eq!(v["_clusters"]["details"]["logs"]["indices"], "logs-*", "{v}");
        // `_msearch` items too.
        let r = e.http.post(format!("{}/_msearch", e.es)).basic_auth(&app, Some(&app_pw)).header("content-type", "application/x-ndjson").body("{\"index\":\"logs:logs-1\"}\n{\"query\":{\"match\":{\"msg\":\"disk\"}}}\n").send().await.unwrap();
        let m: Value = r.json().await.unwrap();
        assert_eq!(m["responses"][0]["hits"]["total"]["value"], 2, "{m}");

        // The key's access is all the link reaches: `private` isn't in it (skipped, the default).
        let (s, v) = e.es(&app, &app_pw, Method::GET, "/logs:private/_search", None).await;
        assert_eq!((s, v["_clusters"]["details"]["logs"]["status"].as_str()), (200, Some("skipped")), "{v}");
        assert_eq!(v["_clusters"]["details"]["logs"]["failures"][0]["reason"]["type"], "security_exception", "{v}");
        assert_eq!(v["hits"]["total"]["value"], 0, "{v}");

        // Field capabilities, `_resolve/cluster` and `_resolve/index` across the link.
        let (_, fc) = e.es(&app, &app_pw, Method::GET, "/app,logs:*/_field_caps?fields=level", None).await;
        assert_eq!(fc["indices"], json!(["app", "logs:logs-1"]), "{fc}");
        assert_eq!(fc["fields"]["level"]["text"]["searchable"], true, "{fc}");
        let (_, rc) = e.es(&app, &app_pw, Method::GET, "/_resolve/cluster/app,logs:logs-*", None).await;
        assert_eq!((rc["(local)"]["matching_indices"].as_bool(), rc["logs"]["connected"].as_bool(), rc["logs"]["matching_indices"].as_bool()), (Some(true), Some(true), Some(true)), "{rc}");
        let (_, ri) = e.es(&app, &app_pw, Method::GET, "/_resolve/index/logs:logs-*", None).await;
        assert_eq!(ri["indices"][0]["name"], "logs:logs-1", "{ri}");

        // A user of the local cluster reaches the remote only through `remote_indices` naming it.
        let role = json!({ "indices": [{ "names": ["app"], "privileges": ["read"] }], "remote_indices": [{ "clusters": ["logs"], "names": ["logs-*"], "privileges": ["read"] }] });
        assert_eq!(e.es(&app, &app_pw, Method::PUT, "/_security/role/reader", Some(role)).await.0, 200);
        assert_eq!(e.es(&app, &app_pw, Method::PUT, "/_security/role/local_only", Some(json!({ "indices": [{ "names": ["*"], "privileges": ["read"] }] }))).await.0, 200);
        for (user, role) in [("reader", "reader"), ("local", "local_only")] {
            let u = json!({ "password": "pass-word-1", "roles": [role] });
            assert_eq!(e.es(&app, &app_pw, Method::PUT, &format!("/_security/user/{user}"), Some(u)).await.0, 200);
        }
        let (s, v) = e.es(&format!("reader@{app}"), "pass-word-1", Method::GET, "/app,logs:logs-1/_search", None).await;
        assert_eq!((s, v["hits"]["total"]["value"].as_i64()), (200, Some(3)), "{v}");
        let (s, v) = e.es(&format!("local@{app}"), "pass-word-1", Method::GET, "/logs:logs-1/_search", None).await;
        assert_eq!((s, v["_clusters"]["details"]["logs"]["failures"][0]["reason"]["type"].as_str()), (200, Some("security_exception")), "{v}");

        // A cross-cluster key is no REST credential, also with the header only roll's own calls
        // may carry.
        let (s, k) = e.es(&logs, &logs_pw, Method::POST, "/_security/cross_cluster/api_key", Some(json!({ "name": "mine", "access": { "search": [{ "names": ["*"] }] } }))).await;
        assert_eq!(s, 200, "{k}");
        use base64::Engine;
        let key = base64::engine::general_purpose::STANDARD.encode(format!("{}@{logs}:{}", k["id"].as_str().unwrap(), k["api_key"].as_str().unwrap()));
        let r = e.http.get(format!("{}/logs-1/_search", e.es)).header("Authorization", format!("ApiKey {key}")).header("x-roll-remote-access", r#"{"cluster":"ann-app","roles":[{"x":{"indices":[{"names":["*"],"privileges":["all"]}]}}]}"#).send().await.unwrap();
        assert_eq!(r.status(), 401, "{}", r.text().await.unwrap());

        // Revoking the key on the remote cuts the link: skipped, or an error once it may not be.
        let (s, v) = e.es(&logs, &logs_pw, Method::DELETE, "/_security/api_key", Some(json!({ "ids": [key_id] }))).await;
        assert_eq!(s, 200, "{v}");
        let (_, v) = e.es(&app, &app_pw, Method::GET, "/app,logs:logs-1/_search", None).await;
        assert_eq!((v["hits"]["total"]["value"].as_i64(), v["_clusters"]["details"]["logs"]["status"].as_str()), (Some(1), Some("skipped")), "{v}");
        assert_eq!(e.es(&app, &app_pw, Method::PUT, "/_cluster/settings", Some(json!({ "persistent": { "cluster.remote.logs.skip_unavailable": false } }))).await.0, 200);
        let (s, v) = e.es(&app, &app_pw, Method::GET, "/app,logs:logs-1/_search", None).await;
        assert_eq!((s, v["error"]["type"].as_str()), (401, Some("security_exception")), "{v}");

        // Unlinked: the remote's settings and credentials go.
        assert_eq!(e.call_as("ann", Method::DELETE, "/v1/search/clusters/ann-app/remotes/logs", None).await.0, 204);
        let (_, info) = e.es(&app, &app_pw, Method::GET, "/_remote/info", None).await;
        assert!(info.get("logs").is_none(), "{info}");
    }

    // A linked remote that sleeps wakes for the search; one that's gone is skipped (the default),
    // or fails the search when it may not be.
    {
        use reqwest::Method;
        let (near, near_pw) = creds(&e.post("/v1/search/clusters", json!({ "name": "near" })).await);
        let (far, far_pw) = creds(&e.post("/v1/search/clusters", json!({ "name": "far" })).await);
        let (s, v) = e.es(&far, &far_pw, Method::PUT, "/items/_doc/1?refresh=true", Some(json!({ "n": 1 }))).await;
        assert_eq!(s, 201, "{v}");
        let (s, v) = e.call(Method::PUT, "/v1/search/clusters/near/remotes/far", Some(json!({ "cluster": "far" }))).await;
        assert_eq!(s, 200, "{v}");
        e.post("/v1/search/clusters/far/unload", json!({})).await;
        assert!(!e.control.node.loaded().iter().any(|n| &**n == "far"), "asleep");
        let (s, v) = e.es(&near, &near_pw, Method::GET, "/far:items/_search", None).await;
        assert_eq!((s, v["hits"]["total"]["value"].as_i64()), (200, Some(1)), "{v}");
        assert!(e.control.node.loaded().iter().any(|n| &**n == "far"), "woken for it");

        assert_eq!(e.call(Method::DELETE, "/v1/search/clusters/far", None).await.0, 200);
        let (s, v) = e.es(&near, &near_pw, Method::GET, "/far:items/_search", None).await;
        assert_eq!((s, v["_clusters"]["skipped"].as_i64(), v["_clusters"]["details"]["far"]["failures"][0]["reason"]["type"].as_str()), (200, Some(1), Some("connect_transport_exception")), "{v}");
        assert_eq!(e.es(&near, &near_pw, Method::PUT, "/_cluster/settings", Some(json!({ "persistent": { "cluster.remote.far.skip_unavailable": false } }))).await.0, 200);
        let (s, v) = e.es(&near, &near_pw, Method::GET, "/far:items/_search", None).await;
        assert_eq!((s, v["error"]["type"].as_str()), (500, Some("connect_transport_exception")), "{v}");
    }

    // `_search/template` and `_count` cross a link as the searches they are, answering what two
    // linked Elasticsearch 9.5.5 nodes answer (run there with these documents and readers): the
    // remote's part under the reader's `remote_indices` (their role query and field security
    // too), a reader without any there skipped, never refused.
    {
        use reqwest::Method;
        let e = &e;
        let (near, near_pw) = creds(&e.post("/v1/search/clusters", json!({ "name": "tc-near" })).await);
        let (far, far_pw) = creds(&e.post("/v1/search/clusters", json!({ "name": "tc-far" })).await);
        let mapping = json!({ "settings": { "number_of_shards": 1 }, "mappings": { "properties": { "tenant": { "type": "keyword" }, "tag": { "type": "keyword" }, "n": { "type": "integer" }, "body": { "type": "text" }, "loc": { "type": "geo_point" } } } });
        for (c, pw, who) in [(&far, &far_pw, "far"), (&near, &near_pw, "near")] {
            assert_eq!(e.es(c, pw, Method::PUT, "/items", Some(mapping.clone())).await.0, 200);
            for i in 1..=4 {
                let doc = json!({ "tenant": if i <= 2 { "a" } else { "b" }, "tag": format!("{who}{i}"), "n": if who == "far" { i } else { 10 + i }, "body": format!("quick {who} fox"), "loc": { "lat": 1, "lon": 1 } });
                assert_eq!(e.es(c, pw, Method::PUT, &format!("/items/_doc/{}{i}?refresh=true", &who[..1]), Some(doc)).await.0, 201);
            }
        }
        let (s, v) = e.call(Method::PUT, "/v1/search/clusters/tc-near/remotes/far", Some(json!({ "cluster": "tc-far", "access": { "search": [{ "names": ["items*"] }] } }))).await;
        assert_eq!(s, 200, "{v}");
        let read = |extra: Value| {
            let mut entry = json!({ "names": ["items"], "privileges": ["read"] });
            for (k, x) in extra.as_object().cloned().unwrap_or_default() {
                entry[k] = x;
            }
            entry
        };
        let far_too = |entry: &Value| {
            let mut remote = entry.clone();
            remote["clusters"] = json!(["far"]);
            json!({ "indices": [entry], "remote_indices": [remote] })
        };
        let roles = [
            ("full", far_too(&read(json!({})))),
            ("dls", far_too(&read(json!({ "query": { "term": { "tenant": "a" } } })))),
            ("fls", far_too(&read(json!({ "field_security": { "grant": ["tenant", "n", "body", "loc"] } })))),
            ("norem", json!({ "indices": [read(json!({}))] })),
        ];
        for (name, role) in roles {
            assert_eq!(e.es(&near, &near_pw, Method::PUT, &format!("/_security/role/{name}"), Some(role)).await.0, 200, "{name}");
            assert_eq!(e.es(&near, &near_pw, Method::PUT, &format!("/_security/user/{name}"), Some(json!({ "password": "pass-word-9", "roles": [name] }))).await.0, 200, "{name}");
        }
        let as_user = |user: &'static str, method: Method, path: &'static str, body: Option<Value>| {
            let who = format!("{user}@{near}");
            async move { e.es(&who, "pass-word-9", method, path, body).await }
        };
        let ids = |v: &Value| v["hits"]["hits"].as_array().map(|h| h.iter().filter_map(|x| x["_id"].as_str().map(str::to_string)).collect::<Vec<_>>()).unwrap_or_default();
        let template = json!({ "source": { "query": { "match_all": {} }, "sort": [{ "n": "asc" }], "size": 10 }, "params": {} });
        // Reader, the remote alone, the local index beside it, and the remote's clusters line.
        for (user, remote, both, skipped) in [
            ("full", vec!["f1", "f2", "f3", "f4"], vec!["f1", "f2", "f3", "f4", "n1", "n2", "n3", "n4"], 0),
            ("dls", vec!["f1", "f2"], vec!["f1", "f2", "n1", "n2"], 0),
            ("fls", vec!["f1", "f2", "f3", "f4"], vec!["f1", "f2", "f3", "f4", "n1", "n2", "n3", "n4"], 0),
            ("norem", vec![], vec!["n1", "n2", "n3", "n4"], 1),
        ] {
            let (s, v) = as_user(user, Method::POST, "/far:items/_search/template", Some(template.clone())).await;
            assert_eq!((s, ids(&v), v["_clusters"]["total"].as_i64(), v["_clusters"]["skipped"].as_i64()), (200, remote.iter().map(|x| x.to_string()).collect(), Some(1), Some(skipped)), "{user}, a template over the link: {v}");
            assert!(v["hits"]["hits"].as_array().into_iter().flatten().all(|h| h["_index"] == "far:items" && (user != "fls" || h["_source"].get("tag").is_none())), "{user}: {v}");
            let (s, v) = as_user(user, Method::POST, "/items,far:items/_search/template", Some(template.clone())).await;
            assert_eq!((s, ids(&v), v["_clusters"]["total"].as_i64(), v["_clusters"]["skipped"].as_i64()), (200, both.iter().map(|x| x.to_string()).collect(), Some(2), Some(skipped)), "{user}, a template over both: {v}");
            // The count, with its shards: the remote's one shard, or none when it is skipped.
            let shards = |n: i64| json!({ "total": n, "successful": n, "skipped": 0, "failed": 0 });
            let n = remote.len() as i64;
            let (s, v) = as_user(user, Method::POST, "/far:items/_count", Some(json!({ "query": { "match_all": {} } }))).await;
            assert_eq!((s, &v), (200, &json!({ "count": n, "_shards": shards(if skipped == 0 { 1 } else { 0 }) })), "{user}, a count over the link");
            let (s, v) = as_user(user, Method::POST, "/items,far:items/_count", Some(json!({ "query": { "term": { "tenant": "a" } } }))).await;
            assert_eq!((s, &v), (200, &json!({ "count": if skipped == 0 { 4 } else { 2 }, "_shards": shards(if skipped == 0 { 2 } else { 1 }) })), "{user}, a count over both");
            // A count's own parameters: `q` (on a field field security may hide) and `min_score`.
            let (s, v) = as_user(user, Method::GET, "/far:items/_count?q=tag:far1", None).await;
            assert_eq!((s, v["count"].as_i64()), (200, Some(if user == "full" || user == "dls" { 1 } else { 0 })), "{user}, a count by q: {v}");
            let (s, v) = as_user(user, Method::POST, "/far:items/_count?min_score=0.5", Some(json!({ "query": { "match": { "body": "fox" } } }))).await;
            assert_eq!((s, v["count"].as_i64()), (200, Some(0)), "{user}, a count over a min_score: {v}");
        }
        let (s, v) = as_user("full", Method::POST, "/far:items/_count?min_score=0.5&terminate_after=1", Some(json!({ "query": { "match": { "body": "fox" } } }))).await;
        assert_eq!((s, &v["terminated_early"], v["count"].as_i64()), (200, &json!(false), Some(0)), "terminate_after over the link: {v}");
        // An index the remote doesn't have is its part skipped, as on Elasticsearch.
        let (s, v) = as_user("full", Method::POST, "/far:nosuch/_count", Some(json!({}))).await;
        assert_eq!((s, v["count"].as_i64(), v["_shards"]["total"].as_i64()), (200, Some(0), Some(0)), "a count of an index the remote lacks: {v}");

        // `_terms_enum` asks each linked remote itself, and the lists merge in term order, as
        // on the two linked nodes. The remote decides what its part holds: under the reader's
        // role query there its shard isn't enumerated at all (no term of a document it
        // hides, and none in `_shards`); with the field hidden there the shard is asked and
        // has no term of it; with no `remote_indices` the remote is skipped, not refused.
        let far_terms = ["far1", "far2", "far3", "far4"];
        let near_terms = ["near1", "near2", "near3", "near4"];
        let all_terms: Vec<&str> = far_terms.iter().chain(&near_terms).copied().collect();
        let enumerate = |user: &'static str, path: &'static str, body: Value| async move {
            let (s, v) = as_user(user, Method::POST, path, Some(body)).await;
            let terms: Vec<String> = v["terms"].as_array().map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).collect()).unwrap_or_default();
            (s, terms, v["_shards"]["total"].as_i64(), v)
        };
        let tag = || json!({ "field": "tag", "size": 20 });
        for (user, remote, remote_shards, both, both_shards) in [
            ("full", &far_terms[..], 1, &all_terms[..], 2),
            ("dls", &[][..], 0, &[][..], 0),
            ("fls", &[][..], 1, &[][..], 2),
            ("norem", &[][..], 0, &near_terms[..], 1),
        ] {
            for path in ["/far:items/_terms_enum", "/far:it*/_terms_enum"] {
                let (s, terms, shards, v) = enumerate(user, path, tag()).await;
                assert_eq!((s, terms.iter().map(String::as_str).collect::<Vec<_>>(), shards), (200, remote.to_vec(), Some(remote_shards)), "{user}, {path}: {v}");
            }
            let (s, terms, shards, v) = enumerate(user, "/items,far:items/_terms_enum", tag()).await;
            assert_eq!((s, terms.iter().map(String::as_str).collect::<Vec<_>>(), shards), (200, both.to_vec(), Some(both_shards)), "{user}, the local index and the link: {v}");
        }
        // (No terms under a role query is the remote's answer, not a leg that broke: the same
        // reader counts its two documents there through the same link.)
        let (s, v) = as_user("dls", Method::POST, "/far:items/_count", Some(json!({}))).await;
        assert_eq!((s, v["count"].as_i64()), (200, Some(2)), "a count through the link under a role query: {v}");
        // The merge is one list: `size` cuts it, `search_after` and `string` hold on both sides.
        for (body, want) in [
            (json!({ "field": "tag", "size": 3 }), vec!["far1", "far2", "far3"]),
            (json!({ "field": "tag", "size": 3, "search_after": "far3" }), vec!["far4", "near1", "near2"]),
            (json!({ "field": "tag", "string": "nea" }), near_terms.to_vec()),
        ] {
            let (s, terms, _, v) = enumerate("full", "/items,far:items/_terms_enum", body).await;
            assert_eq!((s, terms.iter().map(String::as_str).collect::<Vec<_>>()), (200, want), "{v}");
        }
        let (s, terms, shards, v) = enumerate("full", "/far:nosuch/_terms_enum", tag()).await;
        assert_eq!((s, terms.len(), shards), (200, 0, Some(0)), "terms of an index the remote lacks: {v}");
        // The link's own ceiling bounds it too: a second link to the same cluster whose key's
        // access carries a role query enumerates nothing there, and counts only what the
        // query shows.
        let (s, v) = e.call(Method::PUT, "/v1/search/clusters/tc-near/remotes/farq", Some(json!({ "cluster": "tc-far", "access": { "search": [{ "names": ["items*"], "query": { "term": { "tenant": "a" } } }] } }))).await;
        assert_eq!(s, 200, "{v}");
        let through_farq = json!({ "indices": [], "remote_indices": [{ "clusters": ["farq"], "names": ["items"], "privileges": ["read"] }] });
        assert_eq!(e.es(&near, &near_pw, Method::PUT, "/_security/role/farq", Some(through_farq)).await.0, 200);
        assert_eq!(e.es(&near, &near_pw, Method::PUT, "/_security/user/farq", Some(json!({ "password": "pass-word-9", "roles": ["farq"] }))).await.0, 200);
        let (s, terms, shards, v) = enumerate("farq", "/farq:items/_terms_enum", tag()).await;
        assert_eq!((s, terms.len(), shards), (200, 0, Some(0)), "terms through a link whose key has a role query: {v}");
        let (s, v) = as_user("farq", Method::POST, "/farq:items/_count", Some(json!({}))).await;
        assert_eq!((s, v["count"].as_i64()), (200, Some(2)), "a count through that link: {v}");

        // A vector tile is a search of its indices, across a link too: the remote's hits are
        // in it for a reader with `remote_indices` there, and nothing of the remote for one
        // without (its internal calls are that reader's own requests).
        // (Each tile asks for `tag`, so which documents and fields a reader sees are in its bytes.)
        let tile = |user: &'static str, path: &'static str| {
            let req = e.http.post(format!("{}{path}", e.es)).basic_auth(format!("{user}@{near}"), Some("pass-word-9")).json(&json!({ "fields": ["tag"] }));
            async move {
                let r = req.send().await.unwrap();
                (r.status().as_u16(), String::from_utf8_lossy(&r.bytes().await.unwrap()).into_owned())
            }
        };
        // What a tile shows of: the remote's two tenants (`far1`, `far3`), the local index
        // (`near1`), and the remote at all (its hits' `_index`).
        let shows = |bytes: &str| (bytes.contains("far1"), bytes.contains("far3"), bytes.contains("near1"), bytes.contains("far:items") || bytes.contains("farq:items"));
        for (user, path, want) in [
            ("full", "/far:items/_mvt/loc/0/0/0", (true, true, false, true)),
            ("full", "/items,far:items/_mvt/loc/0/0/0", (true, true, true, true)),
            // The reader's role query holds on the remote's hits.
            ("dls", "/far:items/_mvt/loc/0/0/0", (true, false, false, true)),
            // No privilege on the remote: nothing of it, beside the local index's own hits.
            ("norem", "/far:items/_mvt/loc/0/0/0", (false, false, false, false)),
            ("norem", "/items,far:items/_mvt/loc/0/0/0", (false, false, true, false)),
            // The link's key with a role query shows what the query shows; that reader has
            // no privilege on the other link to the same cluster.
            ("farq", "/farq:items/_mvt/loc/0/0/0", (true, false, false, true)),
            ("farq", "/far:items/_mvt/loc/0/0/0", (false, false, false, false)),
        ] {
            let (s, bytes) = tile(user, path).await;
            assert!(s == 200 && shows(&bytes) == want, "a tile, {user}, {path}: {s}, {:?} of {} bytes", shows(&bytes), bytes.len());
        }

        // A remote that refuses its leg, or can't be asked, is left out of `_terms_enum` and
        // nothing says so, whatever its `skip_unavailable` says (Elasticsearch 9.5.5's answer;
        // a search fails on it when it may not be skipped). A reader who may see an index's
        // metadata there and not enumerate it; a leg one name of which the reader may not
        // read (the remote refuses it whole: the terms of the name it may read aren't there
        // either); a reader with no privilege there. `full` reads `far:items` through the
        // same link each time, so the link itself answers.
        let metadata_only = json!({ "indices": [read(json!({}))], "remote_indices": [{ "clusters": ["far"], "names": ["items"], "privileges": ["view_index_metadata"] }] });
        assert_eq!(e.es(&near, &near_pw, Method::PUT, "/_security/role/meta", Some(metadata_only)).await.0, 200);
        assert_eq!(e.es(&near, &near_pw, Method::PUT, "/_security/user/meta", Some(json!({ "password": "pass-word-9", "roles": ["meta"] }))).await.0, 200);
        assert_eq!(e.es(&far, &far_pw, Method::PUT, "/items-x", Some(mapping.clone())).await.0, 200);
        assert_eq!(e.es(&far, &far_pw, Method::PUT, "/items-x/_doc/x1?refresh=true", Some(json!({ "tenant": "a", "tag": "x1" }))).await.0, 201);
        for skip in [Value::Null, json!(false)] {
            assert_eq!(e.es(&near, &near_pw, Method::PUT, "/_cluster/settings", Some(json!({ "persistent": { "cluster.remote.far.skip_unavailable": skip } }))).await.0, 200);
            for (user, path, want, want_shards) in [
                ("full", "/items,far:items/_terms_enum", &all_terms[..], 2),
                ("meta", "/items,far:items/_terms_enum", &near_terms[..], 1),
                ("full", "/items,far:items,far:items-x/_terms_enum", &near_terms[..], 1),
                ("full", "/far:items,far:items-x/_terms_enum", &[][..], 0),
                ("norem", "/items,far:items/_terms_enum", &near_terms[..], 1),
                ("norem", "/far:items/_terms_enum", &[][..], 0),
            ] {
                let (s, terms, shards, v) = enumerate(user, path, tag()).await;
                assert_eq!((s, terms.iter().map(String::as_str).collect::<Vec<_>>(), shards), (200, want.to_vec(), Some(want_shards)), "{user}, {path}, skip_unavailable {skip}: {v}");
                assert!(v["complete"] == true && v["_shards"]["failed"] == 0, "{user}, {path}, skip_unavailable {skip}: {v}");
            }
        }
        // An exclusion on the link is the link's own: its index is left out there.
        let (s, v) = e.es(&near, &near_pw, Method::POST, "/far:items*,-far:items/_terms_enum", Some(tag())).await;
        assert_eq!((s, &v["terms"]), (200, &json!(["x1"])), "an exclusion on a link, the owner: {v}");
        let (s, terms, _, v) = enumerate("full", "/far:items,-far:items-x/_terms_enum", tag()).await;
        assert_eq!((s, terms.iter().map(String::as_str).collect::<Vec<_>>()), (200, far_terms.to_vec()), "an exclusion on a link, a reader: {v}");

        // A remote that is gone is left out the same way, whether or not it may be skipped.
        assert_eq!(e.call(Method::DELETE, "/v1/search/clusters/tc-far", None).await.0, 200);
        for skip in [Value::Null, json!(false)] {
            assert_eq!(e.es(&near, &near_pw, Method::PUT, "/_cluster/settings", Some(json!({ "persistent": { "cluster.remote.far.skip_unavailable": skip } }))).await.0, 200);
            let (s, terms, shards, v) = enumerate("full", "/items,far:items/_terms_enum", tag()).await;
            assert_eq!((s, terms.iter().map(String::as_str).collect::<Vec<_>>(), shards), (200, near_terms.to_vec(), Some(1)), "terms beside a link that is gone, skip_unavailable {skip}: {v}");
        }
    }

    // An alias pattern matching a link and a loopback remote (whose seed is the node's own address,
    // which any tenant may set) is authorized locally, whole: a user who may read `app` alone gets
    // nothing of `secret` through `*:secret`, as through `secret` and `me:secret` (the review of
    // #347 found `*:secret` skipped the local check while the loopback searched it).
    {
        use reqwest::Method;
        let (app, app_pw) = creds(&e.post("/v1/search/clusters", json!({ "name": "wild-app" })).await);
        e.post("/v1/search/clusters", json!({ "name": "wild-logs" })).await;
        for path in ["/app/_doc/1", "/secret/_doc/1"] {
            let (s, v) = e.es(&app, &app_pw, Method::PUT, &format!("{path}?refresh=true"), Some(json!({ "msg": "secret doc" }))).await;
            assert_eq!(s, 201, "{v}");
        }
        let (s, v) = e.call(Method::PUT, "/v1/search/clusters/wild-app/remotes/logs", Some(json!({ "cluster": "wild-logs" }))).await;
        assert_eq!(s, 200, "{v}");
        let (_, nodes) = e.es(&app, &app_pw, Method::GET, "/_nodes/_local", None).await;
        let me = nodes["nodes"].as_object().unwrap().values().next().unwrap()["transport_address"].as_str().unwrap().to_string();
        let (s, v) = e.es(&app, &app_pw, Method::PUT, "/_cluster/settings", Some(json!({ "persistent": { "cluster.remote.me.seeds": me } }))).await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(e.es(&app, &app_pw, Method::PUT, "/_security/role/app_only", Some(json!({ "indices": [{ "names": ["app"], "privileges": ["read"] }] }))).await.0, 200);
        assert_eq!(e.es(&app, &app_pw, Method::PUT, "/_security/user/u", Some(json!({ "password": "pass-word-1", "roles": ["app_only"] }))).await.0, 200);
        let user = format!("u@{app}");
        for path in ["/secret/_search", "/me:secret/_search"] {
            assert_eq!(e.es(&user, "pass-word-1", Method::GET, path, None).await.0, 403, "{path}");
        }
        let (s, v) = e.es(&user, "pass-word-1", Method::GET, "/*:secret/_search", None).await;
        assert!(s != 200 || v["hits"]["hits"].as_array().is_some_and(|h| h.is_empty()), "{s} {v}");
        assert!(!v.to_string().contains("secret doc"), "{v}");
        let r = e.http.post(format!("{}/_msearch", e.es)).basic_auth(&user, Some("pass-word-1")).header("content-type", "application/x-ndjson").body("{\"index\":\"*:secret\"}\n{}\n").send().await.unwrap();
        let m = r.text().await.unwrap();
        assert!(!m.contains("secret doc"), "{m}");
        // A loopback's part is authorized as local names where the search plans it (the request's
        // own check leaves remote expressions as written), never as the literal `me:secret` a
        // role on `me*` would match; a wildcard there is narrowed to what the user may read.
        let (s, v) = e.es(&user, "pass-word-1", Method::GET, "/me:*/_search", None).await;
        let shown: Vec<&str> = v["hits"]["hits"].as_array().map(|h| h.iter().filter_map(|h| h["_index"].as_str()).collect()).unwrap_or_default();
        assert_eq!((s, shown), (200, vec!["me:app"]), "{v}");
        // A local group beside a loopback's, an exclusion in the loopback's applying after it's
        // narrowed (Elasticsearch's `-alias:index`).
        let (s, v) = e.es(&user, "pass-word-1", Method::GET, "/app*,me:*,-me:app/_search", None).await;
        let shown: Vec<&str> = v["hits"]["hits"].as_array().map(|h| h.iter().filter_map(|h| h["_index"].as_str()).collect()).unwrap_or_default();
        assert_eq!((s, shown), (200, vec!["app"]), "{v}");
        // A `_count` and a scroll read a loopback under the same check as its search: an index
        // the user may not read is refused, a wildcard is narrowed to what it may. An API that
        // doesn't plan remotes (a by-query write) refuses a loopback, as written, before
        // reading it.
        for (method, path, body) in [
            (Method::GET, "/me:secret/_count", None),
            (Method::GET, "/me:secret/_search?scroll=1m", None),
            (Method::POST, "/me:secret/_delete_by_query", Some(json!({ "query": { "match_all": {} } }))),
        ] {
            let (s, v) = e.es(&user, "pass-word-1", method, path, body).await;
            assert!(!(200..300).contains(&s) && !v.to_string().contains("secret doc"), "{path}: {s} {v}");
        }
        let (s, v) = e.es(&user, "pass-word-1", Method::GET, "/me:*/_search?scroll=1m", None).await;
        let shown: Vec<&str> = v["hits"]["hits"].as_array().map(|h| h.iter().filter_map(|h| h["_index"].as_str()).collect()).unwrap_or_default();
        // (Both indices hold the same text: the hits' index says which was read.)
        assert!(s == 200 && !shown.is_empty() && shown.iter().all(|i| *i == "me:app"), "a scroll over a loopback's wildcard: {s} {v}");
        let (local, looped) = (e.es(&user, "pass-word-1", Method::GET, "/app/_count", None).await, e.es(&user, "pass-word-1", Method::GET, "/me:*/_count", None).await);
        assert_eq!((local.0, &local.1["count"]), (looped.0, &looped.1["count"]), "a count over a loopback's wildcard: {} {}", local.1, looped.1);
        assert_eq!(local.0, 200, "{}", local.1);
        // A loopback is authorized as the request's own action: a role that may only search
        // `app` searches it through `me` and renders a template there (a raw action name is a
        // prefix, so `…/search` grants `…/search/template`, as on Elasticsearch 9.5.5), but
        // doesn't evaluate there.
        assert_eq!(e.es(&app, &app_pw, Method::PUT, "/_security/role/search_only", Some(json!({ "indices": [{ "names": ["app"], "privileges": ["indices:data/read/search"] }] }))).await.0, 200);
        assert_eq!(e.es(&app, &app_pw, Method::PUT, "/_security/user/s", Some(json!({ "password": "pass-word-3", "roles": ["search_only"] }))).await.0, 200);
        let searcher = format!("s@{app}");
        let eval = json!({ "requests": [{ "id": "q", "request": { "query": { "match_all": {} } }, "ratings": [] }], "metric": { "precision": {} } });
        for (path, body, status) in [
            ("/me:app/_search", json!({}), 200),
            ("/me:app/_search/template", json!({ "source": { "query": { "match_all": {} } } }), 200),
            ("/me:app/_rank_eval", eval.clone(), 403),
            ("/app/_rank_eval", eval, 403),
        ] {
            let (s, v) = e.es(&searcher, "pass-word-3", Method::POST, path, Some(body)).await;
            assert_eq!(s, status, "{path}: {v}");
        }
        assert_eq!(e.es(&app, &app_pw, Method::PUT, "/_security/role/me_star", Some(json!({ "indices": [{ "names": ["me*"], "privileges": ["read"] }] }))).await.0, 200);
        assert_eq!(e.es(&app, &app_pw, Method::PUT, "/_security/user/m", Some(json!({ "password": "pass-word-2", "roles": ["me_star"] }))).await.0, 200);
        assert_eq!(e.es(&format!("m@{app}"), "pass-word-2", Method::GET, "/me:secret/_search", None).await.0, 403);
    }

    // A remote link holds by its maker's rights: once roll-access says they may no longer administer
    // its target (removed from the project, demoted), searches across it are skipped and it shows as
    // not connected, though the link is still there.
    {
        use reqwest::Method;
        use std::sync::atomic::{AtomicBool, Ordering};
        let still = Arc::new(AtomicBool::new(true));
        let s2 = still.clone();
        e.control.set_link_makers(Arc::new(move |maker: &str, _target: &str| Ok(maker == "usr_ann" && s2.load(Ordering::SeqCst))));
        let mut made = Vec::new();
        for name in ["mk-app", "mk-logs"] {
            let (s, c) = e.call_as("ann", Method::POST, "/v1/search/clusters", Some(json!({ "name": name }))).await;
            assert_eq!(s, 200, "{c}");
            made.push(creds(&c));
        }
        let ((app, app_pw), (logs, logs_pw)) = (made[0].clone(), made[1].clone());
        assert_eq!(e.es(&logs, &logs_pw, Method::PUT, "/logs-1/_doc/1?refresh=true", Some(json!({ "m": "x" }))).await.0, 201);
        let (s, v) = e.call_as("ann", Method::PUT, "/v1/search/clusters/mk-app/remotes/logs", Some(json!({ "cluster": "mk-logs" }))).await;
        assert_eq!(s, 200, "{v}");
        let (_, v) = e.es(&app, &app_pw, Method::GET, "/logs:logs-1/_search", None).await;
        assert_eq!(v["hits"]["total"]["value"], 1, "{v}");
        still.store(false, Ordering::SeqCst);
        let (_, v) = e.es(&app, &app_pw, Method::GET, "/logs:logs-1/_search", None).await;
        assert_eq!((v["hits"]["total"]["value"].as_i64(), v["_clusters"]["details"]["logs"]["status"].as_str()), (Some(0), Some("skipped")), "{v}");
        let (_, listed) = e.call_as("ann", Method::GET, "/v1/search/clusters/mk-app/remotes", None).await;
        assert_eq!((listed["remotes"][0]["alias"].as_str(), listed["remotes"][0]["connected"].as_bool()), (Some("logs"), Some(false)), "{listed}");
    }
}


/// Cross-cluster tests' data: `items` documents `0..n`, with values whose sums are exact in
/// binary, so every reduce order gives the same numbers.
fn ccs_doc(i: i64) -> Value {
    let tag = ["a", "b", "c", "d"][(i % 4) as usize];
    json!({ "n": i, "price": i as f64 * 1.5, "w": 1 + i % 4, "tag": tag, "at": 1_704_067_200_000i64 + i * 86_400_000 * 3, "loc": { "lat": (i % 40) as f64 - 20.0, "lon": (i % 90) as f64 * 2.0 - 90.0 } })
}

/// Creates `items` on a cluster and indexes the documents `ids` names.
async fn ccs_items(e: &Env, user: &str, pw: &str, ids: impl Iterator<Item = i64>) {
    let mapping = json!({ "settings": { "number_of_shards": 2 }, "mappings": { "properties": { "n": { "type": "long" }, "price": { "type": "double" }, "w": { "type": "long" }, "tag": { "type": "keyword" }, "at": { "type": "date" }, "loc": { "type": "geo_point" } } } });
    let (s, v) = e.es(user, pw, reqwest::Method::PUT, "/items", Some(mapping)).await;
    assert_eq!(s, 200, "{v}");
    let mut bulk = String::new();
    for i in ids {
        bulk.push_str(&format!("{{\"index\":{{\"_id\":\"{i}\"}}}}\n{}\n", ccs_doc(i)));
    }
    let r = e.http.post(format!("{}/items/_bulk?refresh=true", e.es)).basic_auth(user, Some(pw)).header("content-type", "application/x-ndjson").body(bulk).send().await.unwrap();
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["errors"], false, "{v}");
}

/// A search's answer with remote index names (`far:items`) as local ones, for comparing a
/// cross-cluster answer with one cluster's.
fn ccs_local_names(v: &Value) -> Value {
    serde_json::from_str(&v.to_string().replace("\"far:items\"", "\"items\"")).unwrap()
}

/// What a search, ES|QL, a scroll or a point in time answers across linked clusters is what one
/// cluster holding all the data answers, read as the link allows.
#[tokio::test]
async fn results_across_clusters_equal_one_clusters() {
    let e = env().await;

    // Aggregations across linked clusters reduce as one cluster's do (Elasticsearch's
    // `ccs_minimize_roundtrips`): each cluster reduces its part partially and the coordinating one
    // does the final reduce from their internal state (sketches, digests, sums and counts, top
    // hits), so `avg`, `cardinality`, percentiles, `top_hits`, geo and pipeline aggregations over
    // an index split across two clusters equal one cluster holding all of it.
    {
        use reqwest::Method;
        let (all, all_pw) = creds(&e.post("/v1/search/clusters", json!({ "name": "agg-all" })).await);
        let (near, near_pw) = creds(&e.post("/v1/search/clusters", json!({ "name": "agg-near" })).await);
        let (far, far_pw) = creds(&e.post("/v1/search/clusters", json!({ "name": "agg-far" })).await);
        ccs_items(&e, &all, &all_pw, 0..90).await;
        ccs_items(&e, &near, &near_pw, (0..90).filter(|i| i % 3 != 0)).await;
        ccs_items(&e, &far, &far_pw, (0..90).filter(|i| i % 3 == 0)).await;
        let (s, v) = e.call(Method::PUT, "/v1/search/clusters/agg-near/remotes/far", Some(json!({ "cluster": "agg-far" }))).await;
        assert_eq!(s, 200, "{v}");
        let aggs = json!({
            "avg_n": { "avg": { "field": "n" } },
            "tags": { "cardinality": { "field": "tag" } },
            "pct": { "percentiles": { "field": "price", "percents": [1, 25, 50, 75, 99] } },
            "ranks": { "percentile_ranks": { "field": "price", "values": [10, 60.5, 120] } },
            "hdr": { "percentiles": { "field": "n", "hdr": { "number_of_significant_value_digits": 3 } } },
            "mad": { "median_absolute_deviation": { "field": "n" } },
            "ext": { "extended_stats": { "field": "price" } },
            "wavg": { "weighted_avg": { "value": { "field": "n" }, "weight": { "field": "w" } } },
            "top": { "top_hits": { "size": 4, "sort": [{ "n": "desc" }], "_source": ["n", "tag"] } },
            "last": { "top_metrics": { "metrics": [{ "field": "price" }, { "field": "w" }], "sort": { "n": "desc" }, "size": 2 } },
            "box": { "geo_bounds": { "field": "loc" } },
            "mid": { "geo_centroid": { "field": "loc" } },
            "by_tag": { "terms": { "field": "tag", "order": { "avg_n": "desc" } }, "aggs": {
                "avg_n": { "avg": { "field": "n" } },
                "best": { "top_hits": { "size": 1, "sort": [{ "price": "desc" }], "_source": ["n"] } },
                "kinds": { "cardinality": { "field": "w" } }
            } },
            "best_tag": { "max_bucket": { "buckets_path": "by_tag>avg_n" } },
            "monthly": { "date_histogram": { "field": "at", "calendar_interval": "month" }, "aggs": {
                "sum_n": { "sum": { "field": "n" } },
                "change": { "derivative": { "buckets_path": "sum_n" } },
                "running": { "cumulative_sum": { "buckets_path": "sum_n" } },
                "avg_p": { "avg": { "field": "price" } }
            } },
            "monthly_avg": { "avg_bucket": { "buckets_path": "monthly>avg_p" } },
            "stats_tags": { "stats_bucket": { "buckets_path": "by_tag>_count" } }
        });
        for typed in [false, true] {
            let q = if typed { "?typed_keys=true" } else { "" };
            let body = json!({ "size": 0, "aggs": aggs });
            let (s, one) = e.es(&all, &all_pw, Method::POST, &format!("/items/_search{q}"), Some(body.clone())).await;
            assert_eq!(s, 200, "{one}");
            let (s, two) = e.es(&near, &near_pw, Method::POST, &format!("/items,far:items/_search{q}"), Some(body.clone())).await;
            assert_eq!(s, 200, "{two}");
            assert_eq!((two["_clusters"]["successful"].as_i64(), two["hits"]["total"]["value"].as_i64()), (Some(2), Some(90)), "{two}");
            // A centroid's sums add up in another order (Elasticsearch's own differ in the last
            // digit the same way): equal within rounding; everything else exactly.
            let (mut two_aggs, mut one_aggs) = (ccs_local_names(&two["aggregations"]), one["aggregations"].clone());
            let mid = if typed { "geo_centroid#mid" } else { "mid" };
            let (a, b) = (two_aggs.as_object_mut().unwrap().remove(mid).unwrap(), one_aggs.as_object_mut().unwrap().remove(mid).unwrap());
            assert_eq!(a["count"], b["count"]);
            for k in ["lat", "lon"] {
                let (x, y) = (a["location"][k].as_f64().unwrap(), b["location"][k].as_f64().unwrap());
                assert!((x - y).abs() <= 1e-12 * y.abs().max(1.0), "{mid}.{k}: {x} vs {y}");
            }
            assert_eq!(two_aggs, one_aggs, "typed_keys {typed}: across clusters\n{two_aggs}\none cluster\n{one_aggs}");
            // Only the remote's part: the same reduce.
            let (s, remote) = e.es(&near, &near_pw, Method::POST, &format!("/far:items/_search{q}"), Some(body)).await;
            let (_, alone) = e.es(&far, &far_pw, Method::POST, &format!("/items/_search{q}"), Some(json!({ "size": 0, "aggs": aggs }))).await;
            assert_eq!((s, ccs_local_names(&remote["aggregations"])), (200, alone["aggregations"].clone()), "{remote}");
        }
        // The partial state is the link's only: a client asking for it gets the public answer.
        let r = e.http.post(format!("{}/items/_search", e.es)).basic_auth(&far, Some(&far_pw)).header("x-roll-partial-aggs", "1").json(&json!({ "size": 0, "aggs": { "a": { "avg": { "field": "n" } } } })).send().await.unwrap();
        let v: Value = r.json().await.unwrap();
        assert!(v.get("__roll_partial_aggs").is_none() && v["aggregations"]["a"]["value"].is_number(), "{v}");
    }

    // ES|QL over linked clusters (`FROM items,far:items`) answers what one cluster holding all the
    // data answers, as Elasticsearch 9.5.5 does: each cluster runs the query up to its first
    // breaker and `STATS` states merge exactly; `_index` names remote indices `far:items`;
    // `_clusters` with `include_ccs_metadata` (`_query/async` too); a missing remote is a 404 and
    // a missing remote index skips that cluster (`skip_unavailable`) or fails the query; `ENRICH`
    // runs with each cluster's policy in `_remote` mode, the coordinator's in `_coordinator` mode,
    // and where it lands in `_any` mode, refused after `STATS` and when a cluster lacks the policy;
    // the query's own errors and a remote's views are errors, never a skipped remote; and the
    // remote reduces `STATS` itself (its rows wouldn't fit the breaker its answer is held on).
    {
        use reqwest::Method;
        let (all, all_pw) = creds(&e.post("/v1/search/clusters", json!({ "name": "esql-all" })).await);
        let (near, near_pw) = creds(&e.post("/v1/search/clusters", json!({ "name": "esql-near" })).await);
        let (far, far_pw) = creds(&e.post("/v1/search/clusters", json!({ "name": "esql-far" })).await);
        ccs_items(&e, &all, &all_pw, 0..90).await;
        ccs_items(&e, &near, &near_pw, (0..90).filter(|i| i % 3 != 0)).await;
        ccs_items(&e, &far, &far_pw, (0..90).filter(|i| i % 3 == 0)).await;
        let bulk: String = (0..3000).map(|i| format!("{{\"index\":{{}}}}\n{{\"k\":{}}}\n", i % 7)).collect();
        let r = e.http.post(format!("{}/many/_bulk?refresh=true", e.es)).basic_auth(&far, Some(&far_pw)).header("content-type", "application/x-ndjson").body(bulk).send().await.unwrap();
        assert_eq!(r.json::<Value>().await.unwrap()["errors"], false);
        let (s, v) = e.call(Method::PUT, "/v1/search/clusters/esql-near/remotes/far", Some(json!({ "cluster": "esql-far" }))).await;
        assert_eq!(s, 200, "{v}");
        let query = |user: &str, pw: &str, body: Value| {
            let (user, pw) = (user.to_string(), pw.to_string());
            let e = &e;
            async move { e.es(&user, &pw, Method::POST, "/_query", Some(body)).await }
        };

        // Partial `STATS`, `SORT | LIMIT`, `LIMIT` and the commands after the breaker: one cluster's
        // answers.
        for tail in [
            "| STATS c = COUNT(*), s = SUM(n), a = AVG(price), cd = COUNT_DISTINCT(w), lo = MIN(at), hi = MAX(price), med = MEDIAN(n), p90 = PERCENTILE(price, 90), ws = MV_SORT(VALUES(w)) BY tag | SORT tag",
            "| STATS c = COUNT(*), s = SUM(price) | EVAL mean = s / c",
            "| WHERE n > 40 | STATS c = COUNT(*) BY b = BUCKET(at, 1 month) | SORT b",
            "| EVAL x = n % 5 | STATS c = COUNT(*) BY x, tag | SORT x, tag | LIMIT 5",
            "| SORT price DESC, n | LIMIT 7 | KEEP n, price, tag",
            "| WHERE tag == \"b\" | EVAL d = n * 2 | SORT d | LIMIT 4 | KEEP d, tag",
            "| INLINE STATS m = MAX(n) BY tag | WHERE n == m | KEEP n, tag | SORT n",
        ] {
            let (s, one) = query(&all, &all_pw, json!({ "query": format!("FROM items {tail}") })).await;
            assert_eq!(s, 200, "{one}");
            let (s, two) = query(&near, &near_pw, json!({ "query": format!("FROM items,far:items {tail}") })).await;
            assert_eq!(s, 200, "{tail}: {two}");
            assert_eq!(esql_answer(&two), esql_answer(&one), "{tail}");
            assert!(two.get("_clusters").is_none(), "only with include_ccs_metadata: {two}");
        }
        // `*:items` is every remote's, not the local cluster's.
        let (_, only) = query(&near, &near_pw, json!({ "query": "FROM *:items | STATS c = COUNT(*), s = SUM(n)" })).await;
        let (_, one) = query(&all, &all_pw, json!({ "query": "FROM items | WHERE n % 3 == 0 | STATS c = COUNT(*), s = SUM(n)" })).await;
        assert_eq!(esql_answer(&only), esql_answer(&one), "{only}");
        // An exclusion of a remote's is that remote's own (`-many` there).
        let (s, v) = query(&near, &near_pw, json!({ "query": "FROM far:*,-far:many | STATS c = COUNT(*)" })).await;
        assert_eq!((s, v["values"].clone()), (200, json!([[30]])), "{v}");

        // `_index` names the cluster; `_clusters` reports every cluster's part.
        let (s, v) = query(&near, &near_pw, json!({ "query": "FROM items,far:items METADATA _index | WHERE n < 4 | KEEP n, _index | SORT n", "include_ccs_metadata": true })).await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(v["values"], json!([[0, "far:items"], [1, "items"], [2, "items"], [3, "far:items"]]), "{v}");
        let c = &v["_clusters"];
        assert_eq!((c["total"].as_i64(), c["successful"].as_i64(), c["skipped"].as_i64(), v["is_partial"].as_bool()), (Some(2), Some(2), Some(0), Some(false)), "{v}");
        for name in ["(local)", "far"] {
            let d = &c["details"][name];
            assert_eq!((d["status"].as_str(), d["indices"].as_str(), d["_shards"]["total"].as_i64(), d["_shards"]["successful"].as_i64()), (Some("successful"), Some("items"), Some(2), Some(2)), "{name}: {v}");
        }
        // `_query/async` answers the same.
        let (s, a) = e.es(&near, &near_pw, Method::POST, "/_query/async", Some(json!({ "query": "FROM items,far:items | STATS c = COUNT(*)", "include_ccs_metadata": true, "keep_on_completion": true }))).await;
        assert_eq!((s, a["values"].clone(), a["_clusters"]["successful"].as_i64()), (200, json!([[90]]), Some(2)), "{a}");
        let (_, got) = e.es(&near, &near_pw, Method::GET, &format!("/_query/async/{}", a["id"].as_str().unwrap()), None).await;
        assert_eq!((got["values"].clone(), got["_clusters"]["total"].as_i64()), (json!([[90]]), Some(2)), "{got}");

        // A remote that isn't configured is a 404; a remote's missing index skips it (the default)
        // or fails the query.
        let (s, v) = query(&near, &near_pw, json!({ "query": "FROM nope:items | LIMIT 1" })).await;
        assert_eq!((s, v["error"]["type"].as_str(), v["error"]["reason"].as_str()), (404, Some("no_such_remote_cluster_exception"), Some("no such remote cluster: [nope]")), "{v}");
        // A quoted `METADATA` name is no metadata field, whatever it holds (here the text of a
        // command): the query's error, before any cluster runs anything.
        let (s, v) = query(&near, &near_pw, json!({ "query": "FROM far:items METADATA `_index | ENRICH _remote:tag_label ON tag WITH tag = label` | LIMIT 5" })).await;
        assert!(s == 400 && v["error"]["reason"].as_str().is_some_and(|r| r.starts_with("Found 2 problems\nline 1:1: unresolved metadata fields: [?`_index |")), "{v}");
        // The query's own error is the query's, never a skipped remote.
        let (s, v) = query(&near, &near_pw, json!({ "query": "FROM far:items | WHERE nosuch > 1" })).await;
        assert_eq!((s, v["error"]["reason"].as_str()), (400, Some("Found 1 problem\nline 1:24: Unknown column [nosuch]")), "{v}");
        // A remote's ES|QL view isn't read across clusters (Elasticsearch's 400).
        let (s, v) = e.es(&far, &far_pw, Method::PUT, "/_query/view/itemsview", Some(json!({ "query": "FROM items" }))).await;
        assert_eq!(s, 200, "{v}");
        let (s, v) = query(&near, &near_pw, json!({ "query": "FROM far:itemsview | STATS c = COUNT(*)" })).await;
        assert_eq!((s, v["error"]["type"].as_str(), v["error"]["reason"].as_str()), (400, Some("remote_view_not_supported_exception"), Some("ES|QL queries with remote views are not supported. Matched [far:itemsview]. Remove them from the query pattern or exclude them with [far:-itemsview] if matched by a wildcard.")), "{v}");
        let (s, v) = query(&near, &near_pw, json!({ "query": "FROM items,far:missing | STATS c = COUNT(*)", "include_ccs_metadata": true })).await;
        assert_eq!((s, v["values"].clone(), v["is_partial"].as_bool()), (200, json!([[60]]), Some(true)), "{v}");
        let far_part = &v["_clusters"]["details"]["far"];
        assert_eq!((far_part["status"].as_str(), far_part["failures"][0]["reason"]["type"].as_str(), far_part["failures"][0]["reason"]["reason"].as_str()), (Some("skipped"), Some("verification_exception"), Some("Unknown index [far:missing]")), "{v}");
        // With that remote skipped, another one mapping fields this cluster doesn't still merges:
        // each part reduces over just the columns the STATS reads.
        let (s, v) = e.es(&all, &all_pw, Method::PUT, "/logs/_doc/1?refresh=true", Some(json!({ "msg": "a", "code": 1 }))).await;
        assert_eq!(s, 201, "{v}");
        assert_eq!(e.call(Method::PUT, "/v1/search/clusters/esql-near/remotes/far2", Some(json!({ "cluster": "esql-all" }))).await.0, 200);
        let (s, v) = query(&near, &near_pw, json!({ "query": "FROM items,far:missing,far2:logs | STATS c = COUNT(*), m = MAX(code)" })).await;
        assert_eq!((s, v["values"].clone()), (200, json!([[61, 1]])), "only far2 maps `code`: {v}");
        assert_eq!(e.es(&near, &near_pw, Method::PUT, "/_cluster/settings", Some(json!({ "persistent": { "cluster.remote.far.skip_unavailable": false } }))).await.0, 200);
        let (s, v) = query(&near, &near_pw, json!({ "query": "FROM items,far:missing | LIMIT 1" })).await;
        assert_eq!((s, v["error"]["reason"].as_str()), (400, Some("Unknown index [far:missing]")), "{v}");

        // ENRICH: each cluster's own policy (`_remote`, `_any` before a breaker), the coordinator's
        // (`_coordinator`, `_any` after one).
        ccs_policy(&e, &near, &near_pw, "tag_label", "N").await;
        ccs_policy(&e, &far, &far_pw, "tag_label", "F").await;
        ccs_policy(&e, &near, &near_pw, "only_near", "N").await;
        for (q, want) in [
            ("FROM items,far:items | WHERE n < 2 | ENRICH _remote:tag_label | KEEP n, label | SORT n", json!([[0, "F-a"], [1, "N-b"]])),
            ("FROM items,far:items | WHERE n < 2 | ENRICH tag_label | KEEP n, label | SORT n", json!([[0, "F-a"], [1, "N-b"]])),
            ("FROM items,far:items | WHERE n < 2 | ENRICH _coordinator:tag_label | KEEP n, label | SORT n", json!([[0, "N-a"], [1, "N-b"]])),
            ("FROM items,far:items | SORT n | LIMIT 2 | ENRICH _remote:tag_label | KEEP n, label", json!([[0, "F-a"], [1, "N-b"]])),
            ("FROM items,far:items | SORT n | LIMIT 2 | ENRICH tag_label | KEEP n, label", json!([[0, "N-a"], [1, "N-b"]])),
            // Sorted on the parts' `n`, which the policy then overwrites.
            ("FROM items,far:items | WHERE n > 0 | SORT n | LIMIT 3 | ENRICH _remote:tag_label WITH n = label | KEEP n", json!([["N-b"], ["N-c"], ["F-d"]])),
            // Each cluster's policy also after the commands between `SORT` and `LIMIT`.
            ("FROM items,far:items | SORT n | KEEP n, tag | LIMIT 3 | ENRICH _remote:tag_label | KEEP n, label", json!([[0, "F-a"], [1, "N-b"], [2, "N-c"]])),
            // After a `FORK` (whose remote rows are read here), `_any` is this cluster's policy.
            ("FROM far:items | FORK (WHERE n < 4) (WHERE n > 86) | ENRICH tag_label | KEEP n, label | SORT n", json!([[0, "N-a"], [3, "N-d"], [87, "N-d"]])),
        ] {
            let (s, v) = query(&near, &near_pw, json!({ "query": q })).await;
            assert_eq!((s, v["values"].clone()), (200, want), "{q}: {v}");
        }
        for (q, reason) in [
            ("FROM items,far:items | STATS c=COUNT(*) BY tag | ENRICH _remote:tag_label | SORT tag", "Found 1 problem\nline 1:50: ENRICH with remote policy can't be executed after [STATS c=COUNT(*) BY tag]@1:24"),
            ("FROM items,far:items | ENRICH only_near | LIMIT 1", "Found 1 problem\nline 1:31: cannot find enrich policy [only_near] on clusters [far]"),
            // Never this cluster's lookup index or policy where Elasticsearch reads each cluster's.
            ("FROM far:items | ENRICH _coordinator:tag_label | LOOKUP JOIN lk ON tag", "Found 1 problem\nline 1:50: LOOKUP JOIN with remote indices can't be executed after [ENRICH _coordinator:tag_label]@1:18"),
            ("FROM far:items | INLINE STATS m = MAX(n) | ENRICH _remote:tag_label | KEEP n, m, label", "Found 1 problem\nline 1:44: ENRICH with remote policy can't be executed after [INLINE STATS m = MAX(n)]@1:18"),
            // A remote missing the policy its `_any` use needs, reported there, not at this cluster's
            // `_coordinator` use of the same name.
            ("FROM items,far:items | ENRICH _coordinator:only_near | ENRICH only_near", "Found 1 problem\nline 1:63: cannot find enrich policy [only_near] on clusters [far]"),
            // Shapes not cut into parts read the remotes' rows here (FORK, subqueries, `SET
            // unmapped_fields`): Elasticsearch's placement errors, FORK branches included...
            ("FROM far:items | STATS c = COUNT(*) BY tag | ENRICH _remote:tag_label | FORK (WHERE c > 0) (WHERE c <= 0)", "Found 1 problem\nline 1:46: ENRICH with remote policy can't be executed after [STATS c = COUNT(*) BY tag]@1:18"),
            ("FROM far:items | FORK (STATS c = COUNT(*) BY tag | ENRICH _remote:tag_label) (WHERE n <= 0)", "Found 1 problem\nline 1:52: ENRICH with remote policy can't be executed after [STATS c = COUNT(*) BY tag]@1:24"),
        ] {
            let (s, v) = query(&near, &near_pw, json!({ "query": q })).await;
            assert_eq!((s, v["error"]["reason"].as_str()), (400, Some(reason)), "{q}: {v}");
        }
        // ...and a refusal where Elasticsearch would read each cluster's own policy or lookup index.
        let why = "roll reads the remote clusters' rows here in a query with FORK, subqueries, views, TS or SET unmapped_fields";
        for (q, reason) in [
            ("FROM far:items | LOOKUP JOIN lk ON tag | FORK (WHERE n > 0) (WHERE n <= 0)", format!("Found 1 problem\nline 1:30: LOOKUP JOIN can't use each cluster's own lookup index: {why}")),
            ("SET unmapped_fields=\"nullify\"; FROM far:items | SORT n | LIMIT 5 | ENRICH _remote:tag_label", format!("Found 1 problem\nline 1:68: ENRICH [_remote:tag_label] can't use each cluster's own policy: {why}")),
            ("FROM (FROM far:items | ENRICH _remote:tag_label)", format!("Found 1 problem\nline 1:24: ENRICH [_remote:tag_label] can't use each cluster's own policy: {why}")),
        ] {
            let (s, v) = query(&near, &near_pw, json!({ "query": q })).await;
            assert_eq!((s, v["error"]["reason"].as_str()), (400, Some(reason.as_str())), "{q}: {v}");
        }

        // Clusters' own resources may differ: a policy's enrich fields must be the same everywhere
        // (Elasticsearch's 400), a lookup index's mappings needn't be (a union type).
        for (user, pw, label, fields) in [(&near, &near_pw, "N", json!(["label"])), (&far, &far_pw, "F", json!(["label", "extra"]))] {
            let (s, v) = e.es(user, pw, Method::PUT, "/tags2/_doc/a?refresh=true", Some(json!({ "tag": "a", "label": format!("{label}-a"), "extra": "x" }))).await;
            assert!(s < 300, "{v}");
            assert_eq!(e.es(user, pw, Method::PUT, "/_enrich/policy/wide", Some(json!({ "match": { "indices": "tags2", "match_field": "tag", "enrich_fields": fields } }))).await.0, 200);
            assert_eq!(e.es(user, pw, Method::POST, "/_enrich/policy/wide/_execute", None).await.0, 200);
            let ty = if label == "N" { "keyword" } else { "text" };
            let (s, v) = e.es(user, pw, Method::PUT, "/lk", Some(json!({ "settings": { "index.mode": "lookup" }, "mappings": { "properties": { "tag": { "type": "keyword" }, "lab": { "type": ty } } } }))).await;
            assert_eq!(s, 200, "{v}");
            assert!(e.es(user, pw, Method::PUT, "/lk/_doc/a?refresh=true", Some(json!({ "tag": "a", "lab": label }))).await.0 < 300);
        }
        let (s, v) = query(&near, &near_pw, json!({ "query": "FROM items,far:items | ENRICH wide | LIMIT 1" })).await;
        assert_eq!((s, v["error"]["reason"].as_str()), (400, Some("Found 1 problem\nline 1:31: enrich policy [wide] has different enrich fields across clusters; these fields are missing in some policies: [extra]")), "{v}");
        let (s, v) = query(&near, &near_pw, json!({ "query": "FROM items,far:items | LOOKUP JOIN lk ON tag | KEEP n, lab | SORT n | LIMIT 2" })).await;
        assert_eq!((s, v["columns"][1].clone(), v["values"].clone()), (200, json!({ "name": "lab", "type": "unsupported", "original_types": ["keyword", "text"], "suggested_cast": "keyword" }), json!([[0, null], [1, null]])), "{v}");
        // Using such a field is Elasticsearch's 400: a lookup field's before any part runs, an
        // enrich field's (its policy index mapped its own way per cluster) once the parts answer.
        for (user, pw, label) in [(&near, &near_pw, "N"), (&far, &far_pw, "F")] {
            let ty = if label == "N" { "keyword" } else { "text" };
            assert_eq!(e.es(user, pw, Method::PUT, "/tags3", Some(json!({ "mappings": { "properties": { "tag": { "type": "keyword" }, "label": { "type": ty } } } }))).await.0, 200);
            assert!(e.es(user, pw, Method::PUT, "/tags3/_doc/a?refresh=true", Some(json!({ "tag": "a", "label": format!("{label}-a") }))).await.0 < 300);
            assert_eq!(e.es(user, pw, Method::PUT, "/_enrich/policy/typed", Some(json!({ "match": { "indices": "tags3", "match_field": "tag", "enrich_fields": ["label"] } }))).await.0, 200);
            assert_eq!(e.es(user, pw, Method::POST, "/_enrich/policy/typed/_execute", None).await.0, 200);
        }
        for (q, reason) in [
            ("FROM items,far:items | LOOKUP JOIN lk ON tag | SORT lab | LIMIT 2", "Found 1 problem\nline 1:53: Cannot use field [lab] due to ambiguities being mapped as [2] incompatible types: [keyword] in [lk], [text] in [far:lk]"),
            ("FROM items,far:items | ENRICH typed | SORT label | LIMIT 2", "Found 1 problem\nline 1:44: Cannot use field [label] due to ambiguities being mapped as [2] incompatible types: [keyword] in [typed], [text] in [far:typed]"),
        ] {
            let (s, v) = query(&near, &near_pw, json!({ "query": q })).await;
            assert_eq!((s, v["error"]["reason"].as_str()), (400, Some(reason)), "{q}: {v}");
        }

        // The implicit limit runs in the parts wherever it commutes: 1,000 of the remote's 3,000
        // rows, read there, for the ENRICH that runs here.
        let (s, v) = query(&near, &near_pw, json!({ "query": "FROM far:many | EVAL tag = \"a\" | ENRICH _coordinator:tag_label | KEEP k, label" })).await;
        assert_eq!((s, v["values"].as_array().map(Vec::len), v["values"][0][1].as_str()), (200, Some(1000), Some("N-a")), "{}", v["error"]);
        assert!(v["documents_found"].as_i64().is_some_and(|d| d <= 1000), "{}", v["documents_found"]);

        // `STATS` merges each cluster's partial states: 3,000 remote rows wouldn't fit the request
        // breaker this cluster holds remote answers on, the remote's states do.
        assert_eq!(e.es(&near, &near_pw, Method::PUT, "/_cluster/settings", Some(json!({ "transient": { "indices.breaker.request.limit": "100kb" } }))).await.0, 200);
        let (s, v) = query(&near, &near_pw, json!({ "query": "FROM far:many | STATS c = COUNT(*), s = SUM(k), d = COUNT_DISTINCT(k)" })).await;
        assert_eq!((s, v["values"].clone()), (200, json!([[3000, 8994, 7]])), "{v}");
        let (s, v) = query(&near, &near_pw, json!({ "query": "FROM far:many | KEEP k | LIMIT 3000" })).await;
        assert_eq!((s, v["error"]["type"].as_str()), (429, Some("circuit_breaking_exception")), "{v}");
        // Parts nothing bounds share what the breaker has left: one remote's 429 rows fit, two
        // remotes' don't, though each sends what one sent alone.
        let rows = search_es::xpack::esql::ccs::row_bytes(&[search_es::xpack::esql::value::V::Long(0)]) * 429;
        assert_eq!(e.es(&near, &near_pw, Method::PUT, "/_cluster/settings", Some(json!({ "transient": { "indices.breaker.request.limit": format!("{}b", rows * 3 / 2) } }))).await.0, 200);
        assert_eq!(e.call(Method::PUT, "/v1/search/clusters/esql-near/remotes/far3", Some(json!({ "cluster": "esql-far" }))).await.0, 200);
        let (s, v) = query(&near, &near_pw, json!({ "query": "FROM far:many | WHERE k == 0 | INLINE STATS m = MAX(k) | STATS c = COUNT(*)" })).await;
        assert_eq!((s, v["values"].clone()), (200, json!([[429]])), "{v}");
        let (s, v) = query(&near, &near_pw, json!({ "query": "FROM far:many,far3:many | WHERE k == 0 | INLINE STATS m = MAX(k) | STATS c = COUNT(*)" })).await;
        let reason = v["error"]["reason"].as_str().unwrap_or_default();
        assert!(s == 429 && reason.contains("this cluster's part of the query would answer more than"), "a remote stopped at its share: {v}");
    }

    // ES|QL's part on a linked remote reads as the link allows, as `_search` across clusters does:
    // the `cross_cluster` key's access (its document and field level security included)
    // intersected with the caller's `remote_indices` (a field the key hides reads null); a caller
    // without them for the remote is refused (403), a remote's `ENRICH` needs `monitor_enrich` there
    // (`remote_cluster`), and a client can't ask a cluster for a part's internal answer.
    {
        use reqwest::Method;
        let (near, near_pw) = creds(&e.post("/v1/search/clusters", json!({ "name": "esql-sec-near" })).await);
        let (far, far_pw) = creds(&e.post("/v1/search/clusters", json!({ "name": "esql-sec-far" })).await);
        ccs_items(&e, &far, &far_pw, 0..20).await;
        let (s, v) = e.es(&far, &far_pw, Method::PUT, "/secret/_doc/1?refresh=true", Some(json!({ "n": 1 }))).await;
        assert_eq!(s, 201, "{v}");
        let access = json!({ "search": [{ "names": ["items"], "query": { "term": { "tag": "a" } }, "field_security": { "grant": ["n", "tag"] } }] });
        let (s, v) = e.call(Method::PUT, "/v1/search/clusters/esql-sec-near/remotes/far", Some(json!({ "cluster": "esql-sec-far", "access": access }))).await;
        assert_eq!(s, 200, "{v}");

        // Only the key's documents (tag `a`: 0, 4, 8, 12, 16) and fields.
        let (s, v) = e.es(&near, &near_pw, Method::POST, "/_query", Some(json!({ "query": "FROM far:items | STATS c = COUNT(*), s = SUM(n)" }))).await;
        assert_eq!((s, v["values"].clone()), (200, json!([[5, 40]])), "{v}");
        let (s, v) = e.es(&near, &near_pw, Method::POST, "/_query", Some(json!({ "query": "FROM far:items | SORT n | LIMIT 2" }))).await;
        let names: Vec<&str> = v["columns"].as_array().map(|c| c.iter().filter_map(|c| c["name"].as_str()).collect()).unwrap_or_default();
        assert_eq!((s, names, v["values"].clone()), (200, vec!["n", "tag"], json!([[0, "a"], [4, "a"]])), "{v}");
        // A field this cluster maps that the key hides on the remote reads null there.
        let (s, v) = e.es(&near, &near_pw, Method::PUT, "/items/_doc/1?refresh=true", Some(json!({ "n": 100, "price": 7.5, "tag": "a" }))).await;
        assert_eq!(s, 201, "{v}");
        let (s, v) = e.es(&near, &near_pw, Method::POST, "/_query", Some(json!({ "query": "FROM items,far:items | STATS p = MAX(price), c = COUNT(*)" }))).await;
        assert_eq!((s, v["values"].clone()), (200, json!([[7.5, 6]])), "{v}");
        let (s, v) = e.es(&near, &near_pw, Method::POST, "/_query", Some(json!({ "query": "FROM far:secret | LIMIT 1", "include_ccs_metadata": true }))).await;
        assert_eq!((s, v["_clusters"]["details"]["far"]["status"].as_str()), (200, Some("skipped")), "{v}");

        // A user reaches the remote only through `remote_indices` naming it.
        let reader = json!({ "indices": [{ "names": ["*"], "privileges": ["read"] }], "remote_indices": [{ "clusters": ["far"], "names": ["items"], "privileges": ["read"] }] });
        assert_eq!(e.es(&near, &near_pw, Method::PUT, "/_security/role/reader", Some(reader)).await.0, 200);
        assert_eq!(e.es(&near, &near_pw, Method::PUT, "/_security/role/local_only", Some(json!({ "indices": [{ "names": ["*"], "privileges": ["read"] }] }))).await.0, 200);
        for (user, role) in [("reader", "reader"), ("local", "local_only")] {
            assert_eq!(e.es(&near, &near_pw, Method::PUT, &format!("/_security/user/{user}"), Some(json!({ "password": "pass-word-1", "roles": [role] }))).await.0, 200);
        }
        let body = json!({ "query": "FROM far:items | STATS c = COUNT(*)", "include_ccs_metadata": true });
        let (s, v) = e.es(&format!("reader@{near}"), "pass-word-1", Method::POST, "/_query", Some(body.clone())).await;
        assert_eq!((s, v["values"].clone()), (200, json!([[5]])), "{v}");
        let (s, v) = e.es(&format!("local@{near}"), "pass-word-1", Method::POST, "/_query", Some(body)).await;
        let reason = v["error"]["reason"].as_str().unwrap_or_default();
        assert!(s == 403 && reason.starts_with("action [indices:data/read/esql/resolve_fields] towards remote cluster [far] is unauthorized for user [local]"), "{v}");

        // `remote_cluster` grants only Elasticsearch's remote cluster privileges.
        let (s, v) = e.es(&near, &near_pw, Method::PUT, "/_security/role/bad", Some(json!({ "remote_cluster": [{ "clusters": ["far"], "privileges": ["all"] }] }))).await;
        assert_eq!((s, v["error"]["reason"].as_str()), (400, Some("failed to parse remote_cluster for role [bad]. [monitor_enrich, monitor_stats] are the only values allowed for [privileges] within [remote_cluster]. Found [all]")), "{v}");
        let (s, v) = e.es(&near, &near_pw, Method::PUT, "/_security/role/bad", Some(json!({ "remote_cluster": [{ "clusters": ["far"] }] }))).await;
        assert_eq!((s, v["error"]["reason"].as_str()), (400, Some("failed to parse remote_cluster for role [bad]. [privileges] must be defined when [clusters] are defined ")), "{v}");
        // A remote's ENRICH needs `monitor_enrich` there (`remote_cluster`), whatever the key's own.
        ccs_policy(&e, &far, &far_pw, "tag_label", "F").await;
        let enrich = json!({ "query": "FROM far:items | ENRICH _remote:tag_label | KEEP n, label | SORT n | LIMIT 1" });
        let (s, v) = e.es(&format!("reader@{near}"), "pass-word-1", Method::POST, "/_query", Some(enrich.clone())).await;
        let reason = v["error"]["reason"].as_str().unwrap_or_default();
        assert!(s == 403 && reason.starts_with("action [cluster:monitor/xpack/enrich/esql/resolve_policy] towards remote cluster is unauthorized for user [reader]"), "{v}");
        let reader = json!({ "indices": [{ "names": ["*"], "privileges": ["read"] }], "remote_indices": [{ "clusters": ["far"], "names": ["items"], "privileges": ["read"] }], "remote_cluster": [{ "clusters": ["far"], "privileges": ["monitor_enrich"] }] });
        assert_eq!(e.es(&near, &near_pw, Method::PUT, "/_security/role/reader", Some(reader)).await.0, 200);
        let (s, v) = e.es(&format!("reader@{near}"), "pass-word-1", Method::POST, "/_query", Some(enrich)).await;
        assert_eq!((s, v["values"].clone()), (200, json!([[0, "F-a"]])), "{v}");

        // A remote runs only what it parses a part to be: a STATS part whose text is no STATS, or a
        // part naming no alias, is refused whatever the request says.
        {
            let links = e.control.node.cfg.links.clone().unwrap();
            let near_id = e.get("/v1/search/clusters/esql-sec-near").await["id"].as_str().unwrap().to_string();
            let roles = json!([{ "r0": { "cluster": [], "indices": [{ "names": ["*"], "privileges": ["read"] }] } }]);
            for (alias, mode, want) in [(json!("far"), "stats", "an ES|QL part this cluster won't run: its commands aren't a STATS part"), (Value::Null, "rows", "an ES|QL part roll can't read")] {
                let body = json!({ "query": "FROM \"items\" | LIMIT 5", "__roll_esql_part": { "alias": alias, "mode": mode, "schema": [], "policies": [] } });
                let mut req = search_es::rest::EsRequest::json("POST", "/_query", body.to_string().into_bytes());
                req.headers.push(("x-roll-remote-access".into(), json!({ "cluster": "esql-sec-near", "who": "user [t]", "roles": roles }).to_string()));
                req.headers.push(("x-roll-esql-part".into(), "1".into()));
                let r = links.send(&near_id, "far", "esql-sec-far", req).await.unwrap();
                let v: Value = serde_json::from_slice(&r.body).unwrap();
                assert_eq!((r.status, v["error"]["reason"].as_str()), (400, Some(want)), "{v}");
            }
        }

        // A part's answer is a link's only: a client asking gets an ordinary one.
        let part = r#"{"mode":"rows","schema":[],"policies":[]}"#;
        let r = e.http.post(format!("{}/_query", e.es)).basic_auth(&far, Some(&far_pw)).header("x-roll-esql-part", part).json(&json!({ "query": "FROM items | STATS c = COUNT(*)" })).send().await.unwrap();
        let v: Value = r.json().await.unwrap();
        assert!(v.get("__roll_esql_part").is_none() && v["values"] == json!([[20]]), "{v}");
    }

    // Scrolls and points in time over linked clusters: one opaque id holds each cluster's own
    // scroll or point in time, pages go through every document once and in order (aggregations on
    // the first page), `search_after` pages a point in time exactly, clearing and closing fan out
    // to the parts, and the id answers only on the cluster that made it, to the caller that made it.
    {
        use reqwest::Method;
        let (near, near_pw) = creds(&e.post("/v1/search/clusters", json!({ "name": "pg-near" })).await);
        let (far, far_pw) = creds(&e.post("/v1/search/clusters", json!({ "name": "pg-far" })).await);
        ccs_items(&e, &near, &near_pw, (0..90).filter(|i| i % 3 != 0)).await;
        ccs_items(&e, &far, &far_pw, (0..90).filter(|i| i % 3 == 0)).await;
        let (s, v) = e.call(Method::PUT, "/v1/search/clusters/pg-near/remotes/far", Some(json!({ "cluster": "pg-far" }))).await;
        assert_eq!(s, 200, "{v}");
        // Another user of the same cluster, who may read both: still not the scroll's caller.
        let role = json!({ "indices": [{ "names": ["*"], "privileges": ["read"] }], "remote_indices": [{ "clusters": ["far"], "names": ["*"], "privileges": ["read"] }] });
        assert_eq!(e.es(&near, &near_pw, Method::PUT, "/_security/role/all_reader", Some(role)).await.0, 200);
        assert_eq!(e.es(&near, &near_pw, Method::PUT, "/_security/user/other", Some(json!({ "password": "pass-word-1", "roles": ["all_reader"] }))).await.0, 200);
        let other = format!("other@{near}");
        let missing = |s: u16, v: &Value| s == 404 && v.to_string().contains("search_context_missing_exception");

        // Scroll: every document once, in order, 7 a page.
        let body = json!({ "size": 7, "sort": [{ "n": "asc" }], "_source": false, "aggs": { "a": { "avg": { "field": "n" } } } });
        let (s, v) = e.es(&near, &near_pw, Method::POST, "/items,far:items/_search?scroll=1m", Some(body.clone())).await;
        assert_eq!((s, v["aggregations"]["a"]["value"].as_f64(), v["hits"]["total"]["value"].as_i64()), (200, Some(44.5), Some(90)), "{v}");
        let id = v["_scroll_id"].as_str().unwrap().to_string();
        assert!(!id.contains("far") && !id.contains("pg-"), "opaque: {id}");
        let mut seen: Vec<i64> = v["hits"]["hits"].as_array().unwrap().iter().map(|h| h["sort"][0].as_i64().unwrap()).collect();
        let mut indices: Vec<String> = Vec::new();
        let mut pages = 1;
        loop {
            let (s, v) = e.es(&near, &near_pw, Method::POST, "/_search/scroll", Some(json!({ "scroll_id": id, "scroll": "1m" }))).await;
            assert_eq!((s, v["hits"]["total"]["value"].as_i64()), (200, Some(90)), "{v}");
            let hits = v["hits"]["hits"].as_array().unwrap();
            if hits.is_empty() {
                break;
            }
            assert!(hits.len() <= 7, "{v}");
            seen.extend(hits.iter().map(|h| h["sort"][0].as_i64().unwrap()));
            indices.extend(hits.iter().map(|h| h["_index"].as_str().unwrap().to_string()));
            pages += 1;
            // Bound to its caller and its cluster.
            if pages == 2 {
                let (s, v) = e.es(&other, "pass-word-1", Method::POST, "/_search/scroll", Some(json!({ "scroll_id": id }))).await;
                assert!(missing(s, &v), "another caller: {s} {v}");
                let (s, v) = e.es(&far, &far_pw, Method::POST, "/_search/scroll", Some(json!({ "scroll_id": id }))).await;
                assert!(missing(s, &v), "another cluster: {s} {v}");
            }
        }
        assert_eq!(seen, (0..90).collect::<Vec<i64>>());
        assert_eq!(pages, 13);
        indices.sort();
        indices.dedup();
        assert_eq!(indices, ["far:items", "items"]);
        // Clearing frees each cluster's contexts (two shards each); the id is gone after.
        let (_, v) = e.es(&near, &near_pw, Method::POST, "/items,far:items/_search?scroll=1m", Some(body)).await;
        let id = v["_scroll_id"].as_str().unwrap().to_string();
        let (s, v) = e.es(&near, &near_pw, Method::DELETE, "/_search/scroll", Some(json!({ "scroll_id": id }))).await;
        assert_eq!((s, v["num_freed"].as_i64()), (200, Some(4)), "{v}");
        let (s, v) = e.es(&near, &near_pw, Method::POST, "/_search/scroll", Some(json!({ "scroll_id": id, "scroll": "1m" }))).await;
        assert!(missing(s, &v), "{s} {v}");

        // A point in time on each cluster: later writes don't show, `search_after` pages exactly.
        let (s, v) = e.es(&near, &near_pw, Method::POST, "/items,far:items/_pit?keep_alive=1m", None).await;
        assert_eq!((s, v["_shards"]["total"].as_i64(), v["_clusters"]["successful"].as_i64()), (200, Some(4), Some(2)), "{v}");
        let pit = v["id"].as_str().unwrap().to_string();
        for (u, p) in [(&near, &near_pw), (&far, &far_pw)] {
            assert_eq!(e.es(u, p, Method::PUT, "/items/_doc/late?refresh=true", Some(ccs_doc(1000))).await.0, 201);
        }
        let mut hits: Vec<(String, String, i64)> = Vec::new();
        let mut after: Option<Value> = None;
        loop {
            let mut q = json!({ "size": 7, "pit": { "id": pit, "keep_alive": "1m" }, "sort": [{ "w": "desc" }], "_source": false });
            if let Some(a) = &after {
                q["search_after"] = a.clone();
            }
            let (s, v) = e.es(&near, &near_pw, Method::POST, "/_search", Some(q)).await;
            assert_eq!((s, v["pit_id"].as_str()), (200, Some(pit.as_str())), "{v}");
            let page = v["hits"]["hits"].as_array().unwrap();
            let Some(last) = page.last() else { break };
            after = Some(last["sort"].clone());
            hits.extend(page.iter().map(|h| (h["_index"].as_str().unwrap().to_string(), h["_id"].as_str().unwrap().to_string(), h["sort"][0].as_i64().unwrap())));
        }
        assert_eq!(hits.len(), 90, "every document once, none written later");
        let mut ids: Vec<(String, String)> = hits.iter().map(|(i, d, _)| (i.clone(), d.clone())).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 90);
        assert!(hits.windows(2).all(|w| w[0].2 >= w[1].2), "sorted by w, descending");
        let (s, v) = e.es(&other, "pass-word-1", Method::POST, "/_search", Some(json!({ "pit": { "id": pit } }))).await;
        assert!(missing(s, &v), "another caller: {s} {v}");
        let (s, v) = e.es(&near, &near_pw, Method::DELETE, "/_pit", Some(json!({ "id": pit }))).await;
        assert_eq!((s, v["num_freed"].as_i64()), (200, Some(4)), "{v}");
        let (s, v) = e.es(&near, &near_pw, Method::DELETE, "/_pit", Some(json!({ "id": pit }))).await;
        assert_eq!((s, v["succeeded"].as_bool()), (404, Some(false)), "{v}");

        // Every search on a point in time is authorized for its caller: one who lost the local
        // index loses it there too, as on a point in time of one cluster.
        let role = |names: &[&str]| json!({ "indices": [{ "names": names, "privileges": ["read"] }], "remote_indices": [{ "clusters": ["far"], "names": ["*"], "privileges": ["read"] }] });
        assert_eq!(e.es(&near, &near_pw, Method::PUT, "/_security/role/shrinking", Some(role(&["items"]))).await.0, 200);
        assert_eq!(e.es(&near, &near_pw, Method::PUT, "/_security/user/shrinks", Some(json!({ "password": "pass-word-1", "roles": ["shrinking"] }))).await.0, 200);
        let shrinks = format!("shrinks@{near}");
        let (s, v) = e.es(&shrinks, "pass-word-1", Method::POST, "/items,far:items/_pit?keep_alive=1m", None).await;
        assert_eq!(s, 200, "{v}");
        let pit = v["id"].as_str().unwrap().to_string();
        let (s, v) = e.es(&shrinks, "pass-word-1", Method::POST, "/_search", Some(json!({ "pit": { "id": pit }, "size": 0 }))).await;
        assert_eq!((s, v["hits"]["total"]["value"].as_i64()), (200, Some(92)), "{v}");
        // `_msearch` items on a point in time are authorized the same way.
        let msearch = |pit: &str| {
            let body = format!("{{}}\n{}\n", json!({ "pit": { "id": pit }, "size": 0 }));
            e.http.post(format!("{}/_msearch", e.es)).basic_auth(&shrinks, Some("pass-word-1")).header("content-type", "application/x-ndjson").body(body).send()
        };
        let m: Value = msearch(&pit).await.unwrap().json().await.unwrap();
        assert_eq!(m["responses"][0]["hits"]["total"]["value"].as_i64(), Some(92), "{m}");
        assert_eq!(e.es(&near, &near_pw, Method::PUT, "/_security/role/shrinking", Some(role(&["other-*"]))).await.0, 200);
        let (s, v) = e.es(&shrinks, "pass-word-1", Method::POST, "/_search", Some(json!({ "pit": { "id": pit }, "size": 0 }))).await;
        assert_eq!((s, v["error"]["type"].as_str()), (403, Some("security_exception")), "{v}");
        let m: Value = msearch(&pit).await.unwrap().json().await.unwrap();
        assert_eq!((m["responses"][0]["status"].as_i64(), m["responses"][0]["error"]["type"].as_str()), (Some(403), Some("security_exception")), "{m}");
        // A point in time names its own indices: naming others is refused before anything reads them.
        let (s, v) = e.es(&shrinks, "pass-word-1", Method::POST, "/items/_search", Some(json!({ "pit": { "id": pit } }))).await;
        assert_eq!((s, v["error"]["type"].as_str()), (400, Some("action_request_validation_exception")), "{v}");

        // One cluster's point in time is searched by whoever holds its id and may read its
        // index, under their own roles, as Elasticsearch's is (a point in time over linked
        // clusters stays its opener's: above). Another user still can't close it.
        let (_, v) = e.es(&near, &near_pw, Method::POST, "/items/_pit?keep_alive=1m", None).await;
        let local = v["id"].as_str().unwrap().to_string();
        let (s, v) = e.es(&near, &near_pw, Method::POST, "/_search", Some(json!({ "pit": { "id": local }, "size": 0 }))).await;
        let total = v["hits"]["total"]["value"].as_i64();
        assert!(s == 200 && total.is_some_and(|n| n > 0), "its opener's search: {s} {v}");
        let (s, v) = e.es(&other, "pass-word-1", Method::POST, "/_search", Some(json!({ "pit": { "id": local }, "size": 0 }))).await;
        assert_eq!((s, v["hits"]["total"]["value"].as_i64()), (200, total), "another reader of its index: {v}");
        let (s, v) = e.es(&other, "pass-word-1", Method::DELETE, "/_pit", Some(json!({ "id": local }))).await;
        assert_eq!((s, v["num_freed"].as_i64()), (404, Some(0)), "{v}");
        let (s, v) = e.es(&near, &near_pw, Method::POST, "/_search", Some(json!({ "pit": { "id": local }, "size": 0 }))).await;
        assert_eq!(s, 200, "still open: {v}");
    }
}

/// An ES|QL query's answer, for comparing clusters: its columns and values, remote index names
/// (`far:items`) as local ones.
fn esql_answer(v: &Value) -> Value {
    ccs_local_names(&json!({ "columns": v["columns"], "values": v["values"] }))
}

/// Creates enrich policy `name` (`tag` to `label`) over a cluster's `tags`, labelled `prefix-tag`.
async fn ccs_policy(e: &Env, user: &str, pw: &str, name: &str, prefix: &str) {
    use reqwest::Method;
    for t in ["a", "b", "c", "d"] {
        let (s, v) = e.es(user, pw, Method::PUT, &format!("/tags/_doc/{t}?refresh=true"), Some(json!({ "tag": t, "label": format!("{prefix}-{t}") }))).await;
        assert!(s < 300, "{v}");
    }
    let (s, v) = e.es(user, pw, Method::PUT, &format!("/_enrich/policy/{name}"), Some(json!({ "match": { "indices": "tags", "match_field": "tag", "enrich_fields": ["label"] } }))).await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = e.es(user, pw, Method::POST, &format!("/_enrich/policy/{name}/_execute"), None).await;
    assert_eq!(s, 200, "{v}");
}

/// Search analytics, and the suggestions built from them touching only their own names.
#[tokio::test]
async fn search_analytics() {
    let e = env().await;

    // Search analytics: off until an index turns them on; then searches (with and without results)
    // and `search_click` events come back as top queries, no-result queries and click-through,
    // before and after the metering pass; turning them off deletes what's kept; another person's
    // cluster answers 404.
    {
        use reqwest::Method;
        let c = e.post("/v1/search/clusters", json!({"name": "shop"})).await;
        let (user, pw) = creds(&c);
        let es = |m: Method, p: &str, b: Option<Value>| {
            let (user, pw, p, e) = (user.clone(), pw.clone(), p.to_string(), &e);
            async move {
                let (s, v) = e.es(&user, &pw, m, &p, b).await;
                assert!(s < 300, "{p}: {s} {v}");
                v
            }
        };
        es(Method::PUT, "/products", Some(json!({"mappings": {"properties": {"title": {"type": "text"}}}}))).await;
        for (id, t) in [("1", "red shoes"), ("2", "blue shoes"), ("3", "red hat")] {
            es(Method::PUT, &format!("/products/_doc/{id}?refresh=true"), Some(json!({ "title": t }))).await;
        }
        let search = |q: &str| es(Method::POST, "/products/_search", Some(json!({"query": {"match": {"title": q}}})));
        let analytics = async |range: &str| e.get(&format!("/v1/search/clusters/shop/analytics?index=products&range={range}")).await;

        // Off by default: nothing is recorded.
        search("shoes").await;
        e.control.sample().await.unwrap();
        let a = analytics("24h").await;
        assert_eq!((a["totals"]["searches"].as_u64(), a["top"].as_array().unwrap().len()), (Some(0), 0), "{a}");

        es(Method::PUT, "/products/_settings", Some(json!({"index.roll.analytics.enabled": true}))).await;
        for _ in 0..3 {
            search("Shoes").await;
        }
        search("red").await;
        search("sandals").await;
        search("sandals").await;
        // A header names a search's text, whatever its body; `_msearch` items count one by one.
        let r = e.http.post(format!("{}/products/_search", e.es)).basic_auth(&user, Some(&pw)).header("x-roll-search-query", "Hat").json(&json!({"query": {"term": {"title": "hat"}}})).send().await.unwrap();
        assert_eq!(r.status().as_u16(), 200);
        let msearch = "{\"index\":\"products\"}\n{\"query\":{\"match\":{\"title\":\"red\"}}}\n";
        let r = e.http.post(format!("{}/_msearch", e.es)).basic_auth(&user, Some(&pw)).header("content-type", "application/x-ndjson").body(msearch).send().await.unwrap();
        assert_eq!(r.status().as_u16(), 200);
        // Clicks: Elasticsearch's own behavioral analytics events.
        es(Method::PUT, "/_application/analytics/web", None).await;
        let click = |query: &str, id: &str| {
            json!({
                "session": {"id": "s1"}, "user": {"id": "u1"},
                "document": {"index": "products", "id": id},
                "search": {"query": query, "results": {"items": [{"document": {"index": "products", "id": "1"}}, {"document": {"index": "products", "id": "2"}}]}},
            })
        };
        es(Method::POST, "/_application/analytics/web/event/search_click", Some(click("shoes", "2"))).await;
        // The app's own `data` key records its clicks too: no second key for them.
        let app = e.post("/v1/search/clusters/shop/keys", json!({"name": "app", "access": "data"})).await["api_key"].as_str().unwrap().to_string();
        let r = e.http.post(format!("{}/_application/analytics/web/event/search_click", e.es)).header("authorization", format!("ApiKey {app}")).json(&click("shoes", "1")).send().await.unwrap();
        assert!(r.status().is_success(), "a data key's click: {}", r.text().await.unwrap());

        let check = |a: &Value| {
            assert_eq!(a["totals"]["searches"].as_u64(), Some(8), "{a}");
            assert_eq!(a["totals"]["no_hits"].as_u64(), Some(2), "{a}");
            assert_eq!(a["totals"]["clicks"].as_u64(), Some(2), "{a}");
            let top = a["top"].as_array().unwrap();
            assert_eq!(top.iter().map(|q| (q["query"].as_str().unwrap(), q["searches"].as_u64().unwrap())).collect::<Vec<_>>(), [("shoes", 3), ("red", 2), ("sandals", 2), ("hat", 1)], "{a}");
            assert_eq!((top[0]["clicks"].as_u64(), top[0]["ctr"].as_f64(), top[0]["avg_position"].as_f64()), (Some(2), Some(0.6667), Some(1.5)), "{a}");
            assert_eq!(a["no_results"].as_array().unwrap().iter().map(|q| q["query"].as_str().unwrap()).collect::<Vec<_>>(), ["sandals"], "{a}");
            // Clicked never: red and hat (with results) are low click-through; sandals found nothing.
            assert_eq!(a["low_ctr"].as_array().unwrap().iter().map(|q| q["query"].as_str().unwrap()).collect::<Vec<_>>(), ["red"], "{a}");
            assert_eq!(a["indices"], json!(["products"]), "{a}");
        };
        check(&analytics("24h").await);
        e.control.sample().await.unwrap();
        check(&analytics("24h").await);
        check(&analytics("30d").await);
        // Nothing kept anywhere holds a credential or a document.
        let all = analytics("7d").await.to_string();
        assert!(!all.contains(&pw) && !all.contains("blue shoes"), "{all}");

        // Another person's cluster: no such cluster.
        let (s, _) = e.call_as("mallory", Method::GET, "/v1/search/clusters/shop/analytics", None).await;
        assert_eq!(s, 404);

        // Turning it off deletes what's kept, at once for reads and from the catalog on the next pass.
        es(Method::PUT, "/products/_settings", Some(json!({"index.roll.analytics.enabled": null}))).await;
        assert_eq!(analytics("24h").await["totals"]["searches"].as_u64(), Some(0));
        e.control.sample().await.unwrap();
        let id = c["id"].as_str().unwrap();
        assert!(e.control.store.analytics_indices(id).await.unwrap().is_empty());
        search("shoes").await;
        assert_eq!(analytics("24h").await["totals"]["searches"].as_u64(), Some(0));
    }

    // A suggestions build touches only its own names: the alias is always `<index>-suggestions`
    // (no setting names another), only roll's build can mark an index as one (the mark's settings
    // are private: refused on a user's create and update), and when that name is already someone else's index, or an alias
    // over an index roll didn't build from this source, the build records the error and writes
    // nothing: the index keeps its documents, the alias keeps pointing where it did, and no build
    // is left behind.
    {
        use reqwest::Method;
        let c = e.post("/v1/search/clusters", json!({"name": "mall"})).await;
        let (user, pw) = creds(&c);
        let es = |m: Method, p: &str, b: Option<Value>| {
            let (user, pw, p, e) = (user.clone(), pw.clone(), p.to_string(), &e);
            async move { e.es(&user, &pw, m, &p, b).await }
        };
        let ok = async |m: Method, p: &str, b: Option<Value>| {
            let (s, v) = es(m, p, b).await;
            assert!(s < 300, "{p}: {s} {v}");
            v
        };
        // The alias can't be set to another name.
        ok(Method::PUT, "/orders", Some(json!({"mappings": {"properties": {"title": {"type": "text"}}}}))).await;
        let (s, v) = es(Method::PUT, "/orders/_settings", Some(json!({"index.roll.suggestions.index": "accounts"}))).await;
        assert_eq!(s, 400, "{v}");
        // Nor can anyone mark an index as a build: the mark is private, refused on create and update.
        let uuid = ok(Method::GET, "/orders/_settings/index.uuid?flat_settings=true", None).await["orders"]["settings"]["index.uuid"].as_str().unwrap().to_string();
        let mark = json!({"index.roll.suggestions.source": "orders", "index.roll.suggestions.source_uuid": uuid});
        let (s, v) = es(Method::PUT, "/fake-build", Some(json!({ "settings": mark }))).await;
        assert!(s == 400 && v.to_string().contains("private index setting [index.roll.suggestions.source"), "{s} {v}");
        let (s, v) = es(Method::GET, "/fake-build", None).await;
        assert_eq!(s, 404, "{v}");
        let (s, v) = es(Method::PUT, "/orders/_settings", Some(mark.clone())).await;
        assert!(s == 400 && v.to_string().contains("can not update private setting [index.roll.suggestions.source"), "{s} {v}");
        // Someone else's index under `orders-suggestions`, and an alias `crm-suggestions` over theirs.
        ok(Method::PUT, "/orders-suggestions/_doc/1?refresh=true", Some(json!({"theirs": true}))).await;
        ok(Method::PUT, "/accounts/_doc/1?refresh=true", Some(json!({"theirs": true}))).await;
        ok(Method::POST, "/_aliases", Some(json!({"actions": [{"add": {"index": "accounts", "alias": "crm-suggestions"}}]}))).await;
        for index in ["orders", "crm"] {
            ok(Method::PUT, &format!("/{index}/_doc/1?refresh=true"), Some(json!({"title": "blue bag"}))).await;
            ok(Method::PUT, &format!("/{index}/_settings"), Some(json!({"index.roll.analytics.enabled": true, "index.roll.suggestions.enabled": true}))).await;
            for _ in 0..5 {
                ok(Method::POST, &format!("/{index}/_search"), Some(json!({"query": {"match": {"title": "blue bag"}}}))).await;
            }
        }
        // The scheduled build and a rebuild both refuse, and say why.
        e.control.sample().await.unwrap();
        for (index, why) in [("orders", "[orders-suggestions] is an index roll didn't build"), ("crm", "the alias [crm-suggestions] points at [accounts]")] {
            let st = e.get(&format!("/v1/search/clusters/mall/indices/{index}/suggestions")).await;
            assert!(st["last_build"]["error"].as_str().is_some_and(|m| m.contains(why)), "{st}");
            assert!(st["last_build"]["at"].is_null(), "{st}");
            let (s, v) = e.call(Method::POST, &format!("/v1/search/clusters/mall/indices/{index}/suggestions/rebuild"), None).await;
            assert!(s == 409 && v["error"].as_str().is_some_and(|m| m.contains(why)), "{s} {v}");
        }
        // Untouched: their documents, where the alias points, and no build left behind.
        for index in ["orders-suggestions", "accounts"] {
            let v = ok(Method::GET, &format!("/{index}/_doc/1"), None).await;
            assert_eq!(v["_source"], json!({"theirs": true}), "{v}");
        }
        let v = ok(Method::GET, "/_alias/crm-suggestions", None).await;
        assert_eq!(v.as_object().unwrap().keys().collect::<Vec<_>>(), ["accounts"], "{v}");
        let v = ok(Method::GET, "/orders-suggestions/_alias", None).await;
        assert_eq!(v["orders-suggestions"]["aliases"], json!({}), "{v}");
        let v = ok(Method::GET, "/_cat/indices?format=json&h=index", None).await;
        let names: Vec<&str> = v.as_array().unwrap().iter().filter_map(|r| r["index"].as_str()).collect();
        assert!(!names.iter().any(|n| n.starts_with("orders-suggestions-") || n.starts_with("crm-suggestions-")), "{names:?}");
    }
}

/// A migration from another Elasticsearch-compatible cluster (here another roll cluster on this
/// node, reached by its REST address as an outside cluster would be): the remote's indices are
/// listed through roll, the picked one's mappings, settings and aliases copied with what roll
/// doesn't take dropped and said why, its documents reindexed by a task the console follows;
/// the remote's password is in no answer, error or task. An alias roll already has is never
/// joined, and the cluster's reindex whitelist gains exactly the remote's host (nothing else is
/// readable).
#[tokio::test]
async fn migrating_from_another_cluster() {
    use reqwest::Method;
    let e = env_with(|c| c.node_settings.push((search_control::REINDEX_ALLOW_PRIVATE.into(), "true".into()))).await;
    let (old, old_pw) = creds(&e.post("/v1/search/clusters", json!({ "name": "old" })).await);
    e.post("/v1/search/clusters", json!({ "name": "new" })).await;
    let index = json!({
        "settings": { "number_of_shards": 2, "refresh_interval": "5s", "routing": { "allocation": { "include": { "_tier_preference": "data_hot" } } } },
        "mappings": { "properties": { "name": { "type": "text" }, "sku": { "type": "keyword" }, "price": { "type": "double" } } },
        "aliases": { "catalog": {}, "shop": { "is_write_index": true } },
    });
    let (s, v) = e.es(&old, &old_pw, Method::PUT, "/products", Some(index)).await;
    assert_eq!(s, 200, "{v}");
    for (i, name) in ["kettle", "teapot", "mug"].iter().enumerate() {
        let (s, v) = e.es(&old, &old_pw, Method::PUT, &format!("/products/_doc/{i}?refresh=true"), Some(json!({ "name": name, "sku": format!("s{i}"), "price": i as f64 + 0.5 }))).await;
        assert_eq!(s, 201, "{v}");
    }
    // A write block on the source is the remote's business: it isn't copied.
    let (s, v) = e.es(&old, &old_pw, Method::PUT, "/products/_settings", Some(json!({ "index.blocks.write": true }))).await;
    assert_eq!(s, 200, "{v}");
    let source = json!({ "host": e.es, "username": old, "password": old_pw });
    // On roll, `shop` already names another index's alias.
    let (_, made) = e.call(Method::POST, "/v1/search/clusters/new/request", Some(json!({ "method": "PUT", "path": "/other", "body": { "aliases": { "shop": {} } } }))).await;
    assert_eq!(made["status"], 200, "{made}");

    // A wrong password: the remote's 401, never the password.
    let (s, v) = e.call(Method::POST, "/v1/search/clusters/new/migrate/inspect", Some(json!({ "source": { "host": e.es, "username": old, "password": "wrong-pass-123" } }))).await;
    assert_eq!(s, 400, "{v}");
    // Its status and error type only, never its body.
    let msg = v["error"].as_str().unwrap_or_default();
    assert!(msg.contains("answered 401") && msg.contains("error type [security_exception]") && !msg.contains("unable to authenticate") && !v.to_string().contains("wrong-pass-123"), "{v}");

    let listed = e.post("/v1/search/clusters/new/migrate/inspect", json!({ "source": source })).await;
    let row = listed["indices"].as_array().unwrap().iter().find(|r| r["index"] == "products").cloned().unwrap_or_default();
    let mut aliases: Vec<&str> = row["aliases"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    aliases.sort();
    assert_eq!((row["docs"].as_i64(), aliases, row["aliases_on_roll"].clone(), row["exists"].as_bool()), (Some(3), vec!["catalog", "shop"], json!(["shop"]), Some(false)), "{listed}");
    assert!(listed["remote"]["version"].as_str().is_some() && !listed.to_string().contains(&old_pw), "{listed}");

    let started = e.post("/v1/search/clusters/new/migrate", json!({ "source": source, "indices": [{ "index": "products" }], "size": 2 })).await;
    let r = &started["indices"][0];
    let task = r["task"].as_str().unwrap_or_else(|| panic!("{started}")).to_string();
    let dropped: Vec<&str> = r["dropped"].as_array().unwrap().iter().filter_map(|d| d["setting"].as_str()).collect();
    for s in ["index.uuid", "index.creation_date", "index.blocks.write", "index.routing.allocation.include._tier_preference", "aliases.shop"] {
        assert!(dropped.contains(&s), "{s} dropped: {started}");
    }
    assert_eq!(r["aliases"], json!(["catalog"]), "{started}");
    assert!(!started.to_string().contains(&old_pw), "{started}");
    // The cluster may now read exactly that host, and no other.
    let port = e.es.rsplit(':').next().unwrap();
    assert_eq!(e.get("/v1/search/clusters/new").await["reindex_whitelist"], json!([format!("127.0.0.1:{port}")]));
    let other = json!({ "source": { "remote": { "host": "http://127.0.0.1:1" }, "index": "products" }, "dest": { "index": "x" } });
    let (_, refused) = e.call(Method::POST, "/v1/search/clusters/new/request", Some(json!({ "method": "POST", "path": "/_reindex", "body": other }))).await;
    assert_eq!(body(&refused)["error"]["reason"], "[127.0.0.1:1] not whitelisted in reindex.remote.whitelist", "{refused}");

    // The console follows the task to its end; nothing it shows holds the password.
    let (_, done) = e.call(Method::POST, "/v1/search/clusters/new/request", Some(json!({ "method": "GET", "path": format!("/_tasks/{task}?wait_for_completion=true&timeout=30s") }))).await;
    let t = body(&done);
    assert_eq!((t["completed"].as_bool(), t["response"]["created"].as_i64(), t["response"]["batches"].as_i64()), (Some(true), Some(3), Some(2)), "{t}");
    let desc = t["task"]["description"].as_str().unwrap_or_default();
    assert!(desc.starts_with("reindex from [host=127.0.0.1 port=") && desc.ends_with("][products] to [products]"), "{desc}");
    assert!(!done.to_string().contains(&old_pw), "{done}");

    // The task refreshed its copy: no refresh needed before searching it.
    let (_, found) = e.call(Method::POST, "/v1/search/clusters/new/request", Some(json!({ "method": "POST", "path": "/catalog/_search", "body": { "query": { "term": { "sku": "s1" } } } }))).await;
    let found = body(&found);
    assert_eq!(found["hits"]["hits"][0]["_source"]["name"], "teapot", "{found}");
    let (_, settings) = e.call(Method::POST, "/v1/search/clusters/new/request", Some(json!({ "method": "GET", "path": "/products/_settings?flat_settings=true" }))).await;
    let settings = body(&settings);
    assert_eq!(settings["products"]["settings"]["index.number_of_shards"], "2", "{settings}");
    assert!(settings["products"]["settings"]["index.blocks.write"].is_null(), "{settings}");
    // `shop` still names `other` alone.
    let (_, shop) = e.call(Method::POST, "/v1/search/clusters/new/request", Some(json!({ "method": "GET", "path": "/_alias/shop" }))).await;
    assert_eq!(index_names(&body(&shop)), ["other"], "{shop}");

    // Again: the index is there now, so it isn't overwritten.
    let again = e.post("/v1/search/clusters/new/migrate", json!({ "source": source, "indices": [{ "index": "products" }] })).await;
    assert!(again["indices"][0]["error"].as_str().is_some_and(|m| m.contains("already exists")), "{again}");
}

/// Query suggestions from search analytics: with analytics and suggestions on, the metering
/// pass builds `<index>-suggestions` from the index's searches (weighted by count, raised by
/// click-through), which the completion suggester and `search_as_you_type` serve; a rare query,
/// a blocked one and one that finds nothing are never suggested. A rebuild swaps the alias in
/// one step (searches during it see the old build or the new, never none) and writes nothing
/// when nothing changed. A sleeping cluster is woken only when its suggestions are due and
/// would change. Turning analytics off deletes the suggestions index.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn query_suggestions_from_search_analytics() {
    use reqwest::Method;
    let e = env_with(|c| c.job_wake_interval = Some(Duration::from_millis(200))).await;
    let c = e.post("/v1/search/clusters", json!({"name": "shop"})).await;
    let id = c["id"].as_str().unwrap().to_string();
    let (user, pw) = creds(&c);
    let es = |m: Method, p: &str, b: Option<Value>| {
        let (user, pw, p, e) = (user.clone(), pw.clone(), p.to_string(), &e);
        async move {
            let (s, v) = e.es(&user, &pw, m, &p, b).await;
            assert!(s < 300, "{p}: {s} {v}");
            v
        }
    };
    es(Method::PUT, "/products", Some(json!({"mappings": {"properties": {"title": {"type": "text"}}}}))).await;
    for (i, t) in ["red shoes", "blue shoes", "rare query", "blocked one", "secret sale", "green shoes", "purple hat"].iter().enumerate() {
        es(Method::PUT, &format!("/products/_doc/{i}?refresh=true"), Some(json!({ "title": t }))).await;
    }
    let status = async || e.get("/v1/search/clusters/shop/indices/products/suggestions").await;
    let search = |q: &str| es(Method::POST, "/products/_search", Some(json!({"query": {"match_phrase": {"title": q}}})));
    let complete = async |prefix: &str| {
        let v = es(Method::POST, "/products-suggestions/_search", Some(json!({"suggest": {"s": {"prefix": prefix, "completion": {"field": "suggest", "size": 10}}}}))).await;
        v["suggest"]["s"][0]["options"].as_array().unwrap().iter().map(|o| (o["text"].as_str().unwrap().to_string(), o["_score"].as_f64().unwrap() as u64)).collect::<Vec<_>>()
    };

    // Off: nothing to rebuild.
    let (s, v) = e.call(Method::POST, "/v1/search/clusters/shop/indices/products/suggestions/rebuild", None).await;
    assert_eq!(s, 400, "{v}");
    es(Method::PUT, "/products/_settings", Some(json!({"index.roll.analytics.enabled": true, "index.roll.suggestions": {"enabled": true, "block": ["Blocked One"], "block_prefix": ["secret"]}}))).await;
    for (q, n) in [("red shoes", 6), ("blue shoes", 5), ("rare query", 2), ("blocked one", 6), ("secret sale", 6), ("sandals", 6)] {
        for _ in 0..n {
            search(q).await;
        }
    }
    // Every search for blue shoes was clicked through: its weight doubles past red shoes'.
    es(Method::PUT, "/_application/analytics/web", None).await;
    for _ in 0..5 {
        let click = json!({"session": {"id": "s"}, "user": {"id": "u"}, "document": {"index": "products", "id": "1"}, "search": {"query": "blue shoes"}});
        es(Method::POST, "/_application/analytics/web/event/search_click", Some(click)).await;
    }
    // The metering pass stores the analytics and builds what's due: these never were.
    e.control.sample().await.unwrap();
    let st = status().await;
    assert_eq!((st["enabled"].as_bool(), st["analytics"].as_bool(), st["last_build"]["count"].as_i64()), (Some(true), Some(true), Some(2)), "{st}");
    assert_eq!(st["suggestions"].as_array().unwrap().iter().map(|s| s["query"].as_str().unwrap()).collect::<Vec<_>>(), ["blue shoes", "red shoes"], "{st}");
    assert_eq!(complete("b").await, [("blue shoes".to_string(), 10)]);
    assert_eq!(complete("r").await, [("red shoes".to_string(), 6)], "the rare query isn't suggested");
    assert!(complete("s").await.is_empty(), "blocked by prefix, and a query that found nothing");
    let v = es(Method::POST, "/products-suggestions/_search", Some(json!({"query": {"multi_match": {"query": "sho", "type": "bool_prefix", "fields": ["query", "query._2gram", "query._3gram"]}}}))).await;
    assert_eq!(v["hits"]["total"]["value"].as_u64(), Some(2), "{v}");
    let first = st["last_build"]["index"].as_str().unwrap().to_string();

    // Nothing changed: a rebuild writes nothing.
    let v = e.post("/v1/search/clusters/shop/indices/products/suggestions/rebuild", json!({})).await;
    assert_eq!((v["changed"].as_bool(), v["last_build"]["index"].as_str()), (Some(false), Some(first.as_str())), "{v}");

    // New searches: a rebuild swaps the alias while clients search it.
    for _ in 0..5 {
        search("green shoes").await;
    }
    e.control.sample().await.unwrap();
    assert_eq!(status().await["last_build"]["index"].as_str(), Some(first.as_str()), "not due again yet");
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reader = {
        let (stop, url, user, pw) = (stop.clone(), format!("{}/products-suggestions/_search", e.es), user.clone(), pw.clone());
        tokio::spawn(async move {
            let http = reqwest::Client::new();
            let mut seen = 0;
            // At least one search, even when the rebuild returns before this task first runs.
            loop {
                let r = http.post(&url).basic_auth(&user, Some(&pw)).json(&json!({"size": 0, "query": {"match_all": {}}})).send().await.unwrap();
                assert_eq!(r.status().as_u16(), 200);
                let v: Value = r.json().await.unwrap();
                let n = v["hits"]["total"]["value"].as_u64().unwrap();
                assert!(n == 2 || n == 3, "a reader saw {n} suggestions: {v}");
                seen += 1;
                if stop.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
            }
            seen
        })
    };
    let v = e.post("/v1/search/clusters/shop/indices/products/suggestions/rebuild", json!({})).await;
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(reader.await.unwrap() > 0);
    let second = v["last_build"]["index"].as_str().unwrap().to_string();
    assert!(v["changed"] == true && second != first, "{v}");
    let aliases = es(Method::GET, "/_alias/products-suggestions", None).await;
    assert_eq!(aliases.as_object().unwrap().keys().collect::<Vec<_>>(), [&second], "{aliases}");
    let (s, _) = e.es(&user, &pw, Method::GET, &format!("/{first}"), None).await;
    assert_eq!(s, 404, "the previous build is gone");
    assert_eq!(complete("g").await, [("green shoes".to_string(), 5)]);

    // Blocking a term (the dashboard's one click: the setting, then a rebuild).
    es(Method::PUT, "/products/_settings", Some(json!({"index.roll.suggestions.block": ["blocked one", "red shoes"]}))).await;
    e.control.sample().await.unwrap();
    assert!(complete("r").await.is_empty(), "a changed setting rebuilds on the next pass");

    // Asleep: not woken before it's due, nor when due with nothing new to suggest.
    let unload = async || {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let v = e.post("/v1/search/clusters/shop/unload", json!({})).await;
            if v["unloaded"] == true || !e.control.node.loaded().iter().any(|n| &**n == "shop") {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "never unloaded: {v}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let loaded = || e.control.node.loaded().iter().any(|n| &**n == "shop");
    e.control.sample().await.unwrap();
    unload().await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(!loaded(), "woken before its suggestions were due");
    let row = e.control.store.suggestion(&id, "products").await.unwrap().unwrap();
    assert!(row.due_at > search_control::meter::now_ms() + 3_600_000, "{row:?}");
    e.control.store.set_suggestion_due(&id, "products", 0, None).await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while e.control.store.suggestion(&id, "products").await.unwrap().unwrap().due_at == 0 {
        assert!(tokio::time::Instant::now() < deadline, "the due check never ran");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(!loaded(), "woken though its suggestions wouldn't change");
    // Due with something new (searches another node handed on): woken, and rebuilt.
    let mut b = search_es::analytics::Bucket::new(100, 50);
    b.searches = 9;
    b.top.add("purple hat", &search_es::analytics::QueryStats { searches: 9, hits: 9, ..Default::default() });
    let hour = (search_control::meter::now_ms() / 3_600_000) as u64;
    e.control.store.record_analytics(&id, &[], None, &[("products".to_string(), hour, b)]).await.unwrap();
    e.control.store.set_suggestion_due(&id, "products", 0, None).await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while !status().await["suggestions"].as_array().unwrap().iter().any(|s| s["query"] == "purple hat") {
        assert!(tokio::time::Instant::now() < deadline, "the due rebuild never woke its cluster");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(loaded());
    assert_eq!(complete("p").await, [("purple hat".to_string(), 9)]);

    // Another person's cluster: no such cluster.
    let (s, _) = e.call_as("mallory", Method::GET, "/v1/search/clusters/shop/indices/products/suggestions", None).await;
    assert_eq!(s, 404);
    // Analytics off: the suggestions (query text) go with them.
    es(Method::PUT, "/products/_settings", Some(json!({"index.roll.analytics.enabled": null}))).await;
    e.control.sample().await.unwrap();
    let (s, v) = e.es(&user, &pw, Method::GET, "/products-suggestions", None).await;
    assert_eq!(s, 404, "{v}");
    assert!(e.control.store.suggestion(&id, "products").await.unwrap().is_none());
}

/// The node's embedding pool across tenants, on the tiny made-up model (`search_embed::tiny`):
/// `semantic_text` with the E5 endpoint end to end, a reindex into it on two workers (a smoke
/// test: the batches of 10 with no deadline are search-es's `tests/e5.rs`), each cluster's queue capped with Elasticsearch's 429, the per-call cap, an input
/// with no spaces cut instead of refused, the CPU each cluster's inputs took metered to it, and
/// the model dropped once idle. (The order of turns is `search_server::embed`'s unit tests'.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_embedding_pool_takes_turns_caps_queues_and_meters_cpu() {
    use search_server::embed::{EmbedConfig, ModelSource};
    let model = std::env::temp_dir().join(format!("roll-search-e5-tiny-{}", std::process::id()));
    search_embed::tiny::write(&model).unwrap();
    let dir = model.clone();
    let e = env_with(move |c| {
        let mut ec = EmbedConfig::new(ModelSource::Dir(dir), c.home.join("models"));
        ec.unchecked = true;
        ec.workers = 2;
        ec.queue_inputs = 72;
        ec.max_inputs = 100;
        ec.idle_unload = Duration::from_secs(2);
        c.embed = Some(ec);
    })
    .await;
    let mut clusters = Vec::new();
    for name in ["a", "b"] {
        let c = e.post("/v1/search/clusters", json!({"name": name})).await;
        clusters.push((c["id"].as_str().unwrap().to_string(), creds(&c)));
    }
    let ((a_id, (au, ap)), (b_id, (bu, bp))) = (clusters[0].clone(), clusters[1].clone());
    let e5 = "/_inference/text_embedding/.multilingual-e5-small-elasticsearch?timeout=120s";

    // semantic_text on the preconfigured endpoint, no key anywhere.
    let mapping = json!({"mappings": {"properties": {"body": {"type": "semantic_text", "inference_id": ".multilingual-e5-small-elasticsearch"}}}});
    let (s, v) = e.es(&au, &ap, reqwest::Method::PUT, "/docs", Some(mapping)).await;
    assert_eq!(s, 200, "{v}");
    let mut bulk = String::new();
    for i in 0..20 {
        bulk.push_str(&format!("{{\"index\":{{\"_id\":\"{i}\"}}}}\n{{\"body\":\"document number {i} about foxes and dogs\"}}\n"));
    }
    let r = e.http.post(format!("{}/docs/_bulk?refresh=true", e.es)).basic_auth(&au, Some(&ap)).header("content-type", "application/x-ndjson").body(bulk).send().await.unwrap();
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["errors"], false, "{v}");
    let (s, v) = e.es(&au, &ap, reqwest::Method::POST, "/docs/_search", Some(json!({"query": {"semantic": {"field": "body", "query": "foxes"}}}))).await;
    assert_eq!(s, 200, "{v}");
    assert!(v["hits"]["total"]["value"].as_i64().unwrap() >= 10, "{v}");

    // A reindex into semantic_text through the pool (smoke test).
    let mut bulk = String::new();
    for i in 0..200 {
        bulk.push_str(&format!("{{\"index\":{{\"_id\":\"{i}\"}}}}\n{{\"body\":\"source document {i} on reindexing\"}}\n"));
    }
    let r = e.http.post(format!("{}/src/_bulk?refresh=true", e.es)).basic_auth(&au, Some(&ap)).header("content-type", "application/x-ndjson").body(bulk).send().await.unwrap();
    assert_eq!(r.json::<Value>().await.unwrap()["errors"], false);
    let (s, v) = e.es(&au, &ap, reqwest::Method::PUT, "/docs2", Some(json!({"mappings": {"properties": {"body": {"type": "semantic_text", "inference_id": ".multilingual-e5-small-elasticsearch"}}}}))).await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = e.es(&au, &ap, reqwest::Method::POST, "/_reindex?refresh=true", Some(json!({"source": {"index": "src"}, "dest": {"index": "docs2"}}))).await;
    assert_eq!((s, v["created"].as_i64(), v["failures"].as_array().map(Vec::len)), (200, Some(200), Some(0)), "{v}");
    let (s, v) = e.es(&bu, &bp, reqwest::Method::POST, e5, Some(json!({"input": "short"}))).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["text_embedding"][0]["embedding"].as_array().unwrap().len(), 384);
    // Past a cluster's queue (72 inputs) a call is refused whole, as a full deployment refuses.
    let many: Vec<String> = (0..73).map(|i| format!("more {i}")).collect();
    let (s, v) = e.es(&au, &ap, reqwest::Method::POST, e5, Some(json!({"input": many}))).await;
    assert_eq!((s, v["error"]["type"].as_str(), v["error"]["reason"].as_str()), (429, Some("es_rejected_execution_exception"), Some("inference process queue is full. Unable to execute command")), "{v}");
    let (s, v) = e.es(&bu, &bp, reqwest::Method::POST, e5, Some(json!({"input": many[..72]}))).await;
    assert_eq!(s, 200, "{v}");
    // The model is held on the node's memory while loaded.
    let pool = e.control.node.cfg.embedder.clone().unwrap();
    assert!(pool.resident_bytes() > 0);

    // The per-call cap; a long input without a space is cut to its first 512 tokens, not
    // refused.
    let many: Vec<String> = (0..101).map(|i| i.to_string()).collect();
    let (s, v) = e.es(&bu, &bp, reqwest::Method::POST, e5, Some(json!({"input": many}))).await;
    assert_eq!(s, 400, "{v}");
    let (s, v) = e.es(&au, &ap, reqwest::Method::POST, e5, Some(json!({"input": "x".repeat(300_000)}))).await;
    assert_eq!(s, 200, "{v}");

    // Each cluster is billed the CPU its inputs took: a's 220 documents and a 512-token input
    // more than b's 74 short inputs.
    e.control.sample().await.unwrap();
    let ua = e.get(&format!("/v1/search/clusters/{a_id}/usage?days=1")).await;
    let ub = e.get(&format!("/v1/search/clusters/{b_id}/usage?days=1")).await;
    let (ca, cb) = (ua["inference_cpu_seconds"].as_f64().unwrap(), ub["inference_cpu_seconds"].as_f64().unwrap());
    assert!(ca > cb && cb > 0.0, "a {ca}, b {cb}");
    assert!(ua["cost"]["inference_usd"].as_f64().unwrap() > 0.0, "{ua}");

    // Idle: the model leaves memory.
    tokio::time::timeout(Duration::from_secs(10), async {
        while pool.loaded() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the model stays loaded while idle");
    assert_eq!(pool.resident_bytes(), 0);
    let _ = std::fs::remove_dir_all(&model);
}

/// Health alerts: a rule fires and recovers once each, delivered to a signed webhook and a chat
/// channel of the maker's own install (never another's), each change once whatever the passes,
/// and a change still owed superseded by the newer one (the webhook refused its first try, so
/// only the recovery is sent again, with the newer `seq`); every send asks again whether the
/// rule's maker (a person, an operator's token, each asked as what it is) may still read the
/// cluster, a rule whose maker may not stops and says so, and a chat send asks whether the
/// install is still theirs (its line saying when its state began); test sends are limited; and with private addresses
/// refused, a webhook at one is refused when made.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn health_alerts_fire_and_recover_once_each() {
    use roll_crypto::hmac::Mac;
    use reqwest::Method;
    use std::sync::Mutex;
    type Seen = Arc<Mutex<Vec<(axum::http::HeaderMap, String)>>>;
    async fn receiver() -> (u16, Seen) {
        let seen: Seen = Arc::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let keep = seen.clone();
        // The first POST is refused, so the change it carried is still owed when the next comes.
        let router = axum::Router::new().fallback(move |headers: axum::http::HeaderMap, body: String| {
            let mut seen = keep.lock().unwrap();
            seen.push((headers, body));
            let status = if seen.len() == 1 { axum::http::StatusCode::INTERNAL_SERVER_ERROR } else { axum::http::StatusCode::OK };
            async move { status }
        });
        tokio::spawn(async move { axum::serve(listener, router).await });
        (port, seen)
    }
    #[derive(Default)]
    struct Chat(Mutex<Vec<(String, String)>>, std::sync::atomic::AtomicBool);
    #[async_trait::async_trait]
    impl search_control::alerts::AlertChat for Chat {
        async fn may_use(&self, _made_by: &str, platform: &str, install: &str) -> Result<bool, String> {
            Ok(platform == "slack" && install == "chi_mine" && !self.1.load(std::sync::atomic::Ordering::SeqCst))
        }
        async fn post(&self, _install: &str, channel: &str, text: &str) -> Result<(), String> {
            self.0.lock().unwrap().push((channel.to_string(), text.to_string()));
            Ok(())
        }
    }
    let (port, seen) = receiver().await;
    // Tries again an hour on: nothing here is retried by the clock.
    let e = env_with(|c| {
        c.alerts_allow_private = true;
        c.alert_retry = Duration::from_secs(3600);
    })
    .await;
    let chat = Arc::new(Chat::default());
    e.control.set_alert_chat(chat.clone());
    // Who may still read the cluster: rolld asks roll-access (a person's rights, a token's); here a
    // list of makers as the hook is told them.
    let readers = Arc::new(Mutex::new(vec!["Person(\"usr_pat\")".to_string(), "Token(\"tok_ci\")".to_string()]));
    let reads = readers.clone();
    let unread = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let down = unread.clone();
    e.control.set_alert_makers(Arc::new(move |maker: search_control::alerts::Maker<'_>, _cluster: &str| {
        if down.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("unread".to_string());
        }
        Ok(reads.lock().unwrap().contains(&format!("{maker:?}")))
    }));
    let c = e.post("/v1/search/clusters", json!({"name": "watched"})).await;
    let id = c["id"].as_str().unwrap().to_string();
    let (u, p) = creds(&c);
    let secret = "a-receivers-secret-0123";
    let webhook = json!({"type": "webhook", "url": format!("http://127.0.0.1:{port}/hooks/roll"), "secret": secret});
    let rule = json!({"name": "traffic stopped", "metric": "request_rate", "op": "<", "threshold": 0.05, "window": "2m", "targets": [webhook, {"type": "slack", "install": "chi_mine", "channel": "C1"}]});
    // Someone else's install, a copied URL as a chat target, a bad window, a reference as a
    // webhook's secret: refused.
    let theirs = json!({"metric": "request_rate", "op": "<", "threshold": 1, "window": "2m", "targets": [{"type": "slack", "install": "chi_theirs", "channel": "C1"}]});
    for bad in [theirs, json!({"metric": "p99_ms", "op": ">", "threshold": 1, "window": "5s", "targets": [webhook.clone()]}), json!({"metric": "p99_ms", "op": ">", "threshold": 1, "window": "5m", "targets": [{"type": "slack", "url": "https://hooks.slack.com/x"}]}), json!({"metric": "p99_ms", "op": ">", "threshold": 1, "window": "5m", "targets": [{"type": "webhook", "url": format!("http://127.0.0.1:{port}/hooks/roll"), "secret": "roll://production/ALERT_SECRET"}]})] {
        let (s, v) = e.call(Method::POST, &format!("/v1/search/clusters/{id}/alerts"), Some(bad)).await;
        assert_eq!(s, 400, "{v}");
    }
    let (s, r) = e.call(Method::POST, &format!("/v1/search/clusters/{id}/alerts"), Some(rule)).await;
    assert_eq!(s, 201, "{r}");
    assert_eq!((&r["state"], &r["targets"][0]["url"]), (&json!("ok"), &json!(format!("http://127.0.0.1:{port}/…"))), "the path and secret never shown: {r}");
    assert!(!r.to_string().contains(secret));
    let rule_id = r["id"].as_str().unwrap().to_string();

    // No requests yet: it fires, once (the passes start the worker; waiting for it here).
    for _ in 0..2 {
        e.control.sample().await.unwrap();
        e.control.deliver_alerts().await;
    }
    let state = |v: &Value| v["rules"][0]["state"].as_str().unwrap_or_default().to_string();
    assert_eq!(state(&e.get(&format!("/v1/search/clusters/{id}/alerts")).await), "firing");
    // Traffic again: it recovers, once.
    for _ in 0..10 {
        assert_eq!(e.es(&u, &p, Method::GET, "/", None).await.0, 200);
    }
    for _ in 0..2 {
        e.control.sample().await.unwrap();
        e.control.deliver_alerts().await;
    }
    assert_eq!(state(&e.get(&format!("/v1/search/clusters/{id}/alerts")).await), "ok");

    // The webhook refused the firing; the recovery superseded it, so only the recovery came after.
    let got = seen.lock().unwrap().clone();
    let events: Vec<(String, i64)> = got.iter().map(|(_, b)| serde_json::from_str::<Value>(b).unwrap()).map(|v| (v["event"].as_str().unwrap().to_string(), v["seq"].as_i64().unwrap())).collect();
    assert_eq!(events, [("search.alert.firing".to_string(), 1), ("search.alert.resolved".to_string(), 2)]);
    for (h, body) in &got {
        let ts = h["x-roll-timestamp"].to_str().unwrap();
        let mut mac = roll_crypto::hmac::Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(format!("{ts}.{body}").as_bytes());
        assert_eq!(h["x-roll-signature-256"].to_str().unwrap(), format!("sha256={}", hex::encode(mac.finalize().into_bytes())));
        let v: Value = serde_json::from_str(body).unwrap();
        assert_eq!((&v["cluster"]["id"], &v["rule"]["id"], &v["rule"]["window"]), (&json!(id), &json!(rule_id), &json!("2m")), "{v}");
    }
    let posted = chat.0.lock().unwrap().clone();
    assert_eq!(posted.len(), 2, "{posted:?}");
    // Each line says when its state began (chat has no `seq`: a late line reads as the older one).
    assert!(posted[0].1.contains("firing at ") && posted[1].1.contains("resolved at ") && posted.iter().all(|(ch, t)| ch == "C1" && t.contains("watched") && t.contains(" UTC")), "{posted:?}");
    let d = e.get(&format!("/v1/search/clusters/{id}/alerts/{rule_id}/deliveries")).await;
    let count = |status: &str| d["deliveries"].as_array().unwrap().iter().filter(|d| d["status"] == status).count();
    assert_eq!((count("delivered"), count("superseded")), (3, 1), "{d}");

    // The install no longer the maker's: a test send posts nothing and says why; another test
    // send right after is refused.
    chat.1.store(true, std::sync::atomic::Ordering::SeqCst);
    let (s, v) = e.call(Method::POST, &format!("/v1/search/clusters/{id}/alerts/{rule_id}/test"), Some(json!({}))).await;
    assert_eq!(s, 202, "{v}");
    let (s, v) = e.call(Method::POST, &format!("/v1/search/clusters/{id}/alerts/{rule_id}/test"), Some(json!({}))).await;
    assert_eq!(s, 429, "{v}");
    e.control.deliver_alerts().await;
    assert_eq!(chat.0.lock().unwrap().len(), 2, "posted through an install that isn't the maker's any more");
    let d = e.get(&format!("/v1/search/clusters/{id}/alerts/{rule_id}/deliveries")).await;
    let chat_test = d["deliveries"].as_array().unwrap().iter().find(|d| d["event"] == "search.alert.test" && d["target"] == 1).cloned().unwrap_or_default();
    assert!(chat_test["last_error"].as_str().is_some_and(|e| e.contains("no longer")), "{d}");

    // A person's rule and an operator token's send while their maker may read the cluster, each
    // asked as who they are; once one may not (a person removed, a token revoked), its rules send
    // nothing, and say they stopped.
    let rule_by = |maker: &'static str| {
        let (e, id) = (&e, id.clone());
        let body = json!({"metric": "month_cost_usd", "op": ">", "threshold": 1000, "targets": [{"type": "webhook", "url": format!("http://127.0.0.1:{port}/hooks/roll"), "secret": secret}]});
        async move { e.control.create_alert(&id, maker, serde_json::from_value(body).unwrap()).await.unwrap()["id"].as_str().unwrap().to_string() }
    };
    let sent = |rule: String| {
        let (e, id, seen) = (&e, id.clone(), seen.clone());
        async move {
            let before = seen.lock().unwrap().len();
            assert_eq!(e.call(Method::POST, &format!("/v1/search/clusters/{id}/alerts/{rule}/test"), Some(json!({}))).await.0, 202);
            e.control.deliver_alerts().await;
            let d = e.get(&format!("/v1/search/clusters/{id}/alerts/{rule}/deliveries")).await;
            let sent = seen.lock().unwrap().len() > before;
            assert!(sent || d["deliveries"][0]["last_error"].as_str().is_some_and(|e| e.contains("may no longer read")), "{d}");
            sent
        }
    };
    assert!(sent(rule_by("usr_pat").await).await, "a person who may read the cluster");
    // Theirs too, firing (any cost is >= 0).
    let fires = json!({"metric": "month_cost_usd", "op": ">=", "threshold": 0, "targets": [{"type": "webhook", "url": format!("http://127.0.0.1:{port}/hooks/roll"), "secret": secret}]});
    let fires = e.control.create_alert(&id, "usr_pat", serde_json::from_value(fires).unwrap()).await.unwrap()["id"].as_str().unwrap().to_string();
    let before = seen.lock().unwrap().len();
    e.control.sample().await.unwrap();
    e.control.deliver_alerts().await;
    assert_eq!(seen.lock().unwrap().len(), before + 1, "it fires");
    // While that can't be looked up nothing is sent, the message stays owed with all its tries, and
    // the rules run on, however many passes it lasts.
    unread.store(true, std::sync::atomic::Ordering::SeqCst);
    let waits = rule_by("usr_pat").await;
    let before = seen.lock().unwrap().len();
    assert_eq!(e.call(Method::POST, &format!("/v1/search/clusters/{id}/alerts/{waits}/test"), Some(json!({}))).await.0, 202);
    e.control.deliver_alerts().await;
    let d = e.get(&format!("/v1/search/clusters/{id}/alerts/{waits}/deliveries")).await;
    assert_eq!((seen.lock().unwrap().len(), &d["deliveries"][0]["status"], &d["deliveries"][0]["attempts"]), (before, &json!("pending"), &json!(0)), "{d}");
    for _ in 0..3 {
        e.control.sample().await.unwrap();
    }
    let rules = e.get(&format!("/v1/search/clusters/{id}/alerts")).await;
    assert!(rules["rules"].as_array().unwrap().iter().all(|r| r["state"] != "maker_lost"), "{rules}");
    unread.store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(e.call(Method::DELETE, &format!("/v1/search/clusters/{id}/alerts/{waits}"), None).await.0, 204);
    readers.lock().unwrap().retain(|m| m != "Person(\"usr_pat\")");
    assert!(!sent(rule_by("usr_pat").await).await, "a person who may no longer");
    assert!(sent(rule_by("operator-token:tok_ci").await).await, "a token, asked as a token, that may");
    readers.lock().unwrap().clear();
    assert!(!sent(rule_by("operator-token:tok_ci").await).await, "a token that may no longer");
    // One pass that finds a maker may not only skips their rules (a lookup that failed reads the
    // same); the second in a row stops them.
    e.control.sample().await.unwrap();
    let rules = e.get(&format!("/v1/search/clusters/{id}/alerts")).await;
    assert!(rules["rules"].as_array().unwrap().iter().all(|r| r["state"] != "maker_lost"), "{rules}");
    e.control.sample().await.unwrap();
    let rules = e.get(&format!("/v1/search/clusters/{id}/alerts")).await;
    let all = rules["rules"].as_array().unwrap();
    assert_eq!(all.iter().filter(|r| r["state"] == "maker_lost" && r["reason"].as_str().is_some_and(|why| why.contains("may no longer read"))).count(), 5, "{rules}");
    assert_eq!(all.iter().find(|r| r["id"] == rule_id.as_str()).map(|r| r["state"].clone()), Some(json!("ok")), "the operator's rule runs on: {rules}");
    // The person may read the cluster again: their rules start again, and the one that fires says
    // so again (what it owed while stopped was never sent).
    readers.lock().unwrap().push("Person(\"usr_pat\")".to_string());
    let before = seen.lock().unwrap().len();
    e.control.sample().await.unwrap();
    e.control.deliver_alerts().await;
    let rules = e.get(&format!("/v1/search/clusters/{id}/alerts")).await;
    let state = |rule: &str| rules["rules"].as_array().unwrap().iter().find(|r| r["id"] == rule).map(|r| r["state"].clone());
    assert_eq!((state(&fires), rules["rules"].as_array().unwrap().iter().filter(|r| r["state"] == "maker_lost").count()), (Some(json!("firing")), 2), "only the token's stay stopped: {rules}");
    let got = seen.lock().unwrap()[before..].iter().map(|(_, b)| serde_json::from_str::<Value>(b).unwrap()).collect::<Vec<_>>();
    assert!(got.len() == 1 && got[0]["event"] == "search.alert.firing" && got[0]["rule"]["id"] == fires.as_str() && got[0]["seq"] == 2, "{got:?}");

    // Private addresses refused when made, written as an address or a name that is one.
    let e = env().await;
    let c = e.post("/v1/search/clusters", json!({"name": "guarded"})).await;
    let id = c["id"].as_str().unwrap().to_string();
    for host in ["127.0.0.1", "localhost."] {
        let rule = json!({"metric": "month_cost_usd", "op": ">", "threshold": 1000, "targets": [{"type": "webhook", "url": format!("http://{host}:9/"), "secret": secret}]});
        let (s, v) = e.call(Method::POST, &format!("/v1/search/clusters/{id}/alerts"), Some(rule)).await;
        assert!(s == 400 && v.to_string().contains("private"), "{host}: {s} {v}");
    }
}

/// Provider tokens are metered per cluster (not priced: the provider bills them): an answered
/// completion's and a streamed one's, the provider's own figures, reach the cluster's usage on
/// the next metering pass, the first's although the cluster unloaded in between, each once.
/// With `ROLL_CODE_TEST_DATABASE` the catalog is a fresh Postgres schema (`Store::open`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn completion_tokens_are_metered() {
    use axum::response::IntoResponse;
    use reqwest::Method;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let router = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(|axum::Json(b): axum::Json<Value>| async move {
            if b["stream"] == true {
                let sse = [
                    json!({"choices": [{"index": 0, "delta": {"content": "Hel"}}]}),
                    json!({"choices": [{"index": 0, "delta": {"content": "lo"}}]}),
                    json!({"choices": [], "usage": {"prompt_tokens": 11, "completion_tokens": 7, "total_tokens": 18}}),
                ]
                .iter()
                .map(|c| format!("data: {c}\n\n"))
                .collect::<String>()
                    + "data: [DONE]\n\n";
                ([("content-type", "text/event-stream")], sse).into_response()
            } else {
                axum::Json(json!({"choices": [{"index": 0, "message": {"role": "assistant", "content": "Hello"}}], "usage": {"prompt_tokens": 20, "completion_tokens": 5, "total_tokens": 25}})).into_response()
            }
        }),
    );
    tokio::spawn(async move { axum::serve(listener, router).await });
    let e = env_with(|c| {
        c.node_settings.push((search_control::INFERENCE_ALLOW_PRIVATE.into(), "true".into()));
        c.node_settings.push(("xpack.inference.skip_validate_and_start".into(), "true".into()));
    })
    .await;
    let c = e.post("/v1/search/clusters", json!({"name": "chatty"})).await;
    let id = c["id"].as_str().unwrap().to_string();
    let (u, p) = creds(&c);
    let endpoint = json!({"service": "openai", "service_settings": {"api_key": "sk-1", "model_id": "gpt", "url": format!("http://127.0.0.1:{port}/v1/chat/completions")}});
    let (s, v) = e.es(&u, &p, Method::PUT, "/_inference/completion/chat", Some(endpoint)).await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = e.es(&u, &p, Method::POST, "/_inference/completion/chat", Some(json!({"input": "hi"}))).await;
    assert_eq!((s, &v["completion"][0]["result"]), (200, &json!("Hello")), "{v}");
    assert_eq!(e.post(&format!("/v1/search/clusters/{id}/unload"), json!({})).await["unloaded"], true);
    let (s, v) = e.es(&u, &p, Method::POST, "/_inference/completion/chat/_stream", Some(json!({"input": "hi"}))).await;
    assert!(s == 200 && v.as_str().is_some_and(|t| t.contains("Hel") && t.ends_with("data: [DONE]\n\n")), "{s} {v}");

    e.control.sample().await.unwrap();
    let usage = e.get(&format!("/v1/search/clusters/{id}/usage")).await;
    assert_eq!((&usage["input_tokens"], &usage["output_tokens"]), (&json!(31), &json!(12)), "{usage}");
    e.control.sample().await.unwrap();
    let usage = e.get(&format!("/v1/search/clusters/{id}/usage")).await;
    assert_eq!((&usage["input_tokens"], &usage["output_tokens"]), (&json!(31), &json!(12)), "counted once: {usage}");
}

/// A migration's bounds: a host that isn't a name or an address (`https://*`) is refused and
/// nothing is whitelisted; one migration call runs per cluster at a time (another gets a 429);
/// and copies past the free task slots wait (`queued`), with nothing created for them.
#[tokio::test]
async fn a_migration_is_bounded() {
    use reqwest::Method;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let e = env_with(|c| c.node_settings.push((search_control::REINDEX_ALLOW_PRIVATE.into(), "true".into()))).await;
    let (old, old_pw) = creds(&e.post("/v1/search/clusters", json!({ "name": "src" })).await);
    e.post("/v1/search/clusters", json!({ "name": "dst" })).await;

    for host in ["https://*", "https://*.example.com", "https://h?x.example"] {
        let (s, v) = e.call(Method::POST, "/v1/search/clusters/dst/migrate", Some(json!({ "source": { "host": host }, "indices": [{ "index": "a" }] }))).await;
        assert_eq!(s, 400, "{host}: {v}");
    }
    assert_eq!(e.get("/v1/search/clusters/dst").await["reindex_whitelist"], json!([]), "nothing whitelisted");
    // A name leading to an address the node denies reads like any unreachable remote to
    // `inspect`: no oracle for which names point at roll's own addresses.
    let denied = env_with(|c| {
        c.node_settings.push((search_control::REINDEX_ALLOW_PRIVATE.into(), "true".into()));
        c.node_settings.push((search_control::EGRESS_DENY_ADDRESSES.into(), "127.0.0.0/8,::1".into()));
    })
    .await;
    denied.post("/v1/search/clusters", json!({ "name": "d" })).await;
    let port = e.es.rsplit(':').next().unwrap().to_string();
    let (s, v) = denied.call(Method::POST, "/v1/search/clusters/d/migrate/inspect", Some(json!({ "source": { "host": format!("http://localhost.:{port}") } }))).await;
    assert_eq!((s, v["error"].as_str()), (400, Some(&*format!("couldn't reach the remote at http://localhost:{port}"))), "{v}");

    // A remote that holds its answer: the first call keeps the cluster's slot meanwhile.
    let slow = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let slow_url = format!("http://{}", slow.local_addr().unwrap());
    // It says when a call arrived, and answers once released.
    let arrived = Arc::new(tokio::sync::Notify::new());
    let (release, released) = tokio::sync::watch::channel(false);
    let held = arrived.clone();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = slow.accept().await {
            let (held, mut released) = (held.clone(), released.clone());
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                held.notify_one();
                let _ = released.wait_for(|r| *r).await;
                let _ = sock.write_all(b"HTTP/1.1 503 X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").await;
            });
        }
    });
    let first = {
        let (http, url) = (e.http.clone(), format!("{}/v1/search/clusters/dst/migrate/inspect", e.api));
        let body = json!({ "source": { "host": slow_url } });
        tokio::spawn(async move { http.post(url).json(&body).send().await.unwrap().status().as_u16() })
    };
    arrived.notified().await;
    let (s, v) = e.call(Method::POST, "/v1/search/clusters/dst/migrate/inspect", Some(json!({ "source": { "host": e.es } }))).await;
    assert_eq!(s, 429, "{v}");
    release.send(true).unwrap();
    assert_eq!(first.await.unwrap(), 400, "the held call ends with the remote's 503");

    // Three indices, two task slots: the third waits, and isn't created.
    for i in ["a", "b", "c"] {
        let (s, v) = e.es(&old, &old_pw, Method::PUT, &format!("/{i}/_doc/1?refresh=true"), Some(json!({ "n": 1 }))).await;
        assert_eq!(s, 201, "{v}");
    }
    let source = json!({ "host": e.es, "username": old, "password": old_pw });
    let started = e.post("/v1/search/clusters/dst/migrate", json!({ "source": source, "indices": [{ "index": "a" }, { "index": "b" }, { "index": "c" }], "requests_per_second": 0.0001 })).await;
    let rows = started["indices"].as_array().unwrap();
    // Each copy reserves a task slot before reading the remote's definitions, and its `_reindex`
    // uses that reservation: with two slots per cluster, `b` starts only because `a`'s
    // reservation became `a`'s task rather than being held besides it.
    assert!(rows[0]["task"].is_string() && rows[1]["task"].is_string(), "{started}");
    assert_eq!((rows[2]["queued"].as_bool(), rows[2]["created"].as_bool()), (Some(true), None), "{started}");
    let (_, c) = e.call(Method::POST, "/v1/search/clusters/dst/request", Some(json!({ "method": "HEAD", "path": "/c" }))).await;
    assert_eq!(c["status"], 404, "no empty copy: {c}");
    for r in &rows[..2] {
        let t = r["task"].as_str().unwrap();
        e.call(Method::POST, "/v1/search/clusters/dst/request", Some(json!({ "method": "POST", "path": format!("/_tasks/{t}/_cancel") }))).await;
        e.call(Method::POST, "/v1/search/clusters/dst/request", Some(json!({ "method": "GET", "path": format!("/_tasks/{t}?wait_for_completion=true&timeout=10s") }))).await;
    }
    // The slots are free again (no reservation outlived its copy): the waiting index starts.
    let again = e.post("/v1/search/clusters/dst/migrate", json!({ "source": source, "indices": [{ "index": "c" }] })).await;
    assert!(again["indices"][0]["task"].is_string(), "{again}");
}

/// A fake site's answers by path: status, headers, body.
type SiteRoutes = Arc<parking_lot::Mutex<std::collections::HashMap<String, (u16, Vec<(String, String)>, String)>>>;

/// A site on loopback for the web crawler: fixed answers by path, the rest 404.
struct FakeSite {
    base: String,
    routes: SiteRoutes,
}

impl FakeSite {
    async fn start() -> FakeSite {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let routes: SiteRoutes = Arc::default();
        let r = routes.clone();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let r = r.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < 65536 {
                        match sock.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        }
                    }
                    let head = String::from_utf8_lossy(&buf).into_owned();
                    let target = head.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let (status, headers, body) = r.lock().get(&target).cloned().unwrap_or((404, vec![], "no".into()));
                    let mut out = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
                    for (k, v) in headers {
                        out.push_str(&format!("{k}: {v}\r\n"));
                    }
                    out.push_str("\r\n");
                    out.push_str(&body);
                    let _ = sock.write_all(out.as_bytes()).await;
                });
            }
        });
        FakeSite { base, routes }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn set(&self, path: &str, status: u16, headers: &[(&str, &str)], body: &str) {
        self.routes.lock().insert(path.into(), (status, headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(), body.into()));
    }

    fn page(&self, path: &str, html: &str) {
        self.set(path, 200, &[("Content-Type", "text/html")], html);
    }
}

/// A crawler test environment: the fake site's loopback allowed, the unverified limit 2 URLs.
async fn crawler_env(extra: &[(&str, &str)]) -> Env {
    let extra: Vec<(String, String)> = extra.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    env_with(move |c| {
        for (k, v) in [
            ("roll.connectors.allow_private_hosts", "true"),
            ("roll.connectors.max_docs_per_second", "100000"),
            ("roll.crawler.min_request_interval", "1ms"),
            ("roll.crawler.unverified.min_request_interval", "1ms"),
            ("roll.crawler.unverified.max_unique_url_count", "2"),
        ] {
            c.node_settings.push((k.into(), v.into()));
        }
        c.node_settings.extend(extra);
    })
    .await
}

impl Env {
    /// A call that must answer 200, as `who` (`None`: the operator).
    async fn ok_as(&self, who: Option<&str>, method: reqwest::Method, path: &str, body: Option<Value>) -> Value {
        let (s, v) = match who {
            Some(w) => self.call_as(w, method, path, body).await,
            None => self.call(method, path, body).await,
        };
        assert_eq!(s, 200, "{path}: {v}");
        v
    }

    /// A `roll_web_crawler` connector `connector` of `urls` on cluster `id`, made as `who`.
    async fn crawler(&self, who: Option<&str>, id: &str, connector: &str, urls: &str) {
        let es = |method: &str, path: String, b: Value| Some(json!({"method": method, "path": path, "body": b}));
        let path = format!("/v1/search/clusters/{id}/request");
        self.ok_as(who, reqwest::Method::POST, &path, es("PUT", format!("/_connector/{connector}"), json!({"index_name": format!("content-{connector}"), "is_native": true, "service_type": "roll_web_crawler"}))).await;
        self.ok_as(who, reqwest::Method::POST, &path, es("PUT", format!("/_connector/{connector}/_configuration"), json!({"values": {"urls": urls}}))).await;
    }

    /// A full crawl of `connector` on cluster `id`, as `who`, run to its end: the job.
    async fn crawl(&self, who: Option<&str>, id: &str, connector: &str) -> Value {
        let path = format!("/v1/search/clusters/{id}/request");
        let r = self.ok_as(who, reqwest::Method::POST, &path, Some(json!({"method": "POST", "path": "/_connector/_sync_job", "body": {"id": connector, "job_type": "full"}}))).await;
        let job = body(&r)["id"].as_str().unwrap().to_string();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        loop {
            let j = body(&self.ok_as(who, reqwest::Method::POST, &path, Some(json!({"method": "GET", "path": format!("/_connector/_sync_job/{job}")}))).await);
            if matches!(j["status"].as_str(), Some("completed" | "error" | "canceled")) {
                return j;
            }
            assert!(std::time::Instant::now() < deadline, "{j}");
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }
}

/// A cluster's site verifications and their tokens belong to its tenant: its home project, else its
/// person owner. Two clusters of one project share a site's token (a record published once
/// proves it for both); clusters of two projects never do, so neither reuses the other's proof.
#[tokio::test]
async fn crawler_site_tokens_follow_the_clusters_project() {
    let e = crawler_env(&[]).await;
    let mut ids = Vec::new();
    for name in ["a-one", "a-two", "b-one"] {
        ids.push(e.post("/v1/search/clusters", json!({"name": name})).await["id"].as_str().unwrap().to_string());
    }
    // Handed to their projects, as rolld records a home.
    for (id, project) in [(&ids[0], "prj_a"), (&ids[1], "prj_a"), (&ids[2], "prj_b")] {
        e.control.store.set_project(id, Some(project)).unwrap();
    }
    let token = |id: String| {
        let e = &e;
        async move {
            let v = e.post(&format!("/v1/search/clusters/{id}/site-verifications"), json!({"domain": "docs.example.com"})).await;
            v["dns"]["value"].as_str().unwrap_or_else(|| panic!("{v}")).to_string()
        }
    };
    let (a1, a2, b1) = (token(ids[0].clone()).await, token(ids[1].clone()).await, token(ids[2].clone()).await);
    assert_eq!(a1, a2, "one project's clusters share the site's token");
    assert_ne!(a1, b1, "another project's cluster gets its own");

    // A tenant change carries no proof across owners: alice's cluster verified an origin as hers
    // (its row keeps that owner); handed to prj_a, the project's clusters get prj_a's own token,
    // never reusing hers, and hers keeps the row it proved.
    use reqwest::Method;
    let site = FakeSite::start().await;
    let x = e.ok_as(Some("alice"), Method::POST, "/v1/search/clusters", Some(json!({"name": "alice-x"}))).await["id"].as_str().unwrap().to_string();
    let start = |who: Option<&'static str>, id: String| {
        let (e, origin) = (&e, site.url("/"));
        async move { e.ok_as(who, Method::POST, &format!("/v1/search/clusters/{id}/site-verifications"), Some(json!({"origin": origin}))).await }
    };
    let hers = start(Some("alice"), x.clone()).await;
    let her_token = hers["file"]["content"].as_str().unwrap().to_string();
    site.set(verify_file(), 200, &[], &her_token);
    let check = format!("/v1/search/clusters/{x}/site-verifications/{}/check", urlencoding::encode(hers["site"].as_str().unwrap()));
    assert_eq!(e.ok_as(Some("alice"), Method::POST, &check, Some(json!({}))).await["status"], "verified");
    e.control.store.set_project(&x, Some("prj_a")).unwrap();
    let (p0, p1) = (start(None, ids[0].clone()).await, start(None, ids[1].clone()).await);
    let project_token = p0["file"]["content"].as_str().unwrap().to_string();
    assert_eq!(p1["file"]["content"].as_str(), Some(project_token.as_str()), "the project's own token in both");
    assert_ne!(project_token, her_token, "never alice's, though her verified cluster is in the project now");
    assert_eq!(start(None, x).await["status"], "verified", "her cluster keeps the row it proved");
}

/// A site of six pages on loopback.
async fn six_page_site() -> FakeSite {
    let site = FakeSite::start().await;
    let links: String = (1..=5).map(|i| format!(r#"<a href="/p{i}">{i}</a>"#)).collect();
    site.page("/", &format!("<title>Home</title><p>home</p>{links}"));
    for i in 1..=5 {
        site.page(&format!("/p{i}"), &format!("<title>Page {i}</title><p>page {i}</p>"));
    }
    site
}

fn limited(j: &Value) -> (Option<&str>, Option<&str>, Option<i64>) {
    (j["status"].as_str(), j["metadata"]["limit_reached"].as_str(), j["indexed_document_count"].as_i64())
}

/// The web crawler's sites (docs/search/crawler.md, "Domain verification"): `crawl-test` answers
/// what a crawl would do with a URL, storing nothing; an unverified origin is crawled within the
/// unverified limits; its owner verifies it with the file it serves (a redirect to another origin
/// of the same server holding the token proves nothing), and the next crawl of that origin gets
/// the higher limits, while one of another origin on the same server doesn't.
#[tokio::test]
async fn crawler_sites_verified_for_higher_limits() {
    use reqwest::Method;
    let site = six_page_site().await;
    let other_port = FakeSite::start().await;
    let e = crawler_env(&[]).await;
    let id = e.post("/v1/search/clusters", json!({"name": "crawl"})).await["id"].as_str().unwrap().to_string();

    // crawl-test: what the URL would give, and nothing written.
    let t = e.post(&format!("/v1/search/clusters/{id}/crawl-test"), json!({"url": site.url("/")})).await;
    assert_eq!((t["verdict"].as_str(), t["indexed"].as_bool(), t["document"]["title"].as_str()), (Some("allowed"), Some(true), Some("Home")), "{t}");
    assert_eq!(t["links"].as_array().map(|l| l.iter().filter(|x| x["verdict"] == "allowed").count()), Some(5), "{t}");
    let r = e.post(&format!("/v1/search/clusters/{id}/request"), json!({"method": "GET", "path": "/_cat/indices?format=json"})).await;
    assert_eq!(body(&r), json!([]), "crawl-test writes nothing");

    // The first crawl: unverified, so 2 URLs at most.
    e.crawler(None, &id, "site", &site.url("/")).await;
    assert_eq!(limited(&e.crawl(None, &id, "site").await), (Some("completed"), Some("unverified_domain_max_unique_url_count"), Some(2)));

    // The origin's file. A redirect to another port holding the token is refused.
    let v = e.post(&format!("/v1/search/clusters/{id}/site-verifications"), json!({"origin": site.url("/")})).await;
    let (name, token) = (v["site"].as_str().unwrap().to_string(), v["file"]["content"].as_str().unwrap().to_string());
    assert_eq!((v["status"].as_str(), v["kind"].as_str(), name.as_str()), (Some("pending"), Some("origin"), site.base.as_str()), "{v}");
    other_port.set(verify_file(), 200, &[], &token);
    site.set(verify_file(), 302, &[("Location", &other_port.url(verify_file()))], "");
    let path = format!("/v1/search/clusters/{id}/site-verifications/{}/check", urlencoding::encode(&name));
    let v = e.post(&path, json!({})).await;
    assert!(v["status"] == "pending" && v["error"].as_str().is_some_and(|e| e.contains("another origin")), "{v}");
    site.set(verify_file(), 200, &[], &format!("{token}\n"));
    let v = e.post(&path, json!({})).await;
    assert_eq!(v["status"].as_str(), Some("verified"), "{v}");

    // The next crawl of that origin: verified, so every page.
    let j = e.crawl(None, &id, "site").await;
    assert_eq!(limited(&j), (Some("completed"), None, Some(6)), "{j}");
    assert_eq!(j["metadata"]["verified_origins"][0].as_str(), Some(name.as_str()), "{j}");

    // The same server by another name is another origin: not verified by that file.
    let by_name = site.base.replace("127.0.0.1", "localhost");
    e.crawler(None, &id, "by-name", &format!("{by_name}/")).await;
    let j = e.crawl(None, &id, "by-name").await;
    assert_eq!(limited(&j), (Some("completed"), Some("unverified_domain_max_unique_url_count"), Some(2)), "{j}");

    // crawl-test and checks make roll send requests: 10 a minute per owner, then 429.
    let mut answers = Vec::new();
    for _ in 0..11 {
        let (s, _) = e.call(Method::POST, &format!("/v1/search/clusters/{id}/crawl-test"), Some(json!({"url": site.url("/")}))).await;
        answers.push(s);
    }
    assert_eq!(answers.last(), Some(&429), "{answers:?}");
}

fn verify_file() -> &'static str {
    "/.well-known/roll-site-verification.txt"
}

/// Verifications are each cluster's: the owner's other cluster isn't verified until it checks,
/// and then passes at once with the token already published (the token is the owner's); another
/// owner gets a token of their own and nothing from the first owner's rows.
#[tokio::test]
async fn crawler_verifications_are_each_clusters() {
    use reqwest::Method;
    let site = six_page_site().await;
    let e = crawler_env(&[]).await;
    let made = |who: &'static str, name: &'static str| {
        let e = &e;
        async move { e.ok_as(Some(who), Method::POST, "/v1/search/clusters", Some(json!({"name": name}))).await["id"].as_str().unwrap().to_string() }
    };
    let (x, y, bob) = (made("alice", "alice-x").await, made("alice", "alice-y").await, made("bob", "bob-crawl").await);
    let start = |who: &'static str, id: String| {
        let (e, origin) = (&e, site.url("/"));
        async move { e.ok_as(Some(who), Method::POST, &format!("/v1/search/clusters/{id}/site-verifications"), Some(json!({"origin": origin}))).await }
    };
    let check = |who: &'static str, id: String, v: Value| {
        let e = &e;
        async move { e.ok_as(Some(who), Method::POST, &format!("/v1/search/clusters/{id}/site-verifications/{}/check", urlencoding::encode(v["site"].as_str().unwrap())), Some(json!({}))).await }
    };
    let crawled = |who: &'static str, id: String| {
        let (e, url) = (&e, site.url("/"));
        async move {
            e.crawler(Some(who), &id, "site", &url).await;
            limited(&e.crawl(Some(who), &id, "site").await).1.map(str::to_string)
        }
    };
    let on_x = start("alice", x.clone()).await;
    let token = on_x["file"]["content"].as_str().unwrap().to_string();
    site.set(verify_file(), 200, &[], &token);
    assert_eq!(check("alice", x.clone(), on_x).await["status"], "verified");
    assert_eq!(crawled("alice", x.clone()).await, None, "x is verified");

    // y: not verified by x's row; one check with the same token, and it is.
    assert_eq!(crawled("alice", y.clone()).await.as_deref(), Some("unverified_domain_max_unique_url_count"));
    let on_y = start("alice", y.clone()).await;
    assert_eq!(on_y["file"]["content"].as_str(), Some(token.as_str()), "the owner's token: {on_y}");
    assert_eq!(check("alice", y.clone(), on_y).await["status"], "verified");
    assert_eq!(crawled("alice", y.clone()).await, None, "y is verified now");

    // bob: nothing of alice's, and a token of his own.
    let theirs = e.ok_as(Some("bob"), Method::GET, &format!("/v1/search/clusters/{bob}/site-verifications"), None).await;
    assert_eq!(theirs["verifications"], json!([]));
    assert_eq!(crawled("bob", bob.clone()).await.as_deref(), Some("unverified_domain_max_unique_url_count"));
    let bobs = start("bob", bob.clone()).await;
    let bob_token = bobs["file"]["content"].as_str().unwrap().to_string();
    assert_ne!(bob_token, token);

    // The token is derived from the owner and the site, not kept in a row: after bob's only row
    // for the site goes, starting again gives the same token, so what he published still holds.
    let gone = e.ok_as(Some("bob"), Method::DELETE, &format!("/v1/search/clusters/{bob}/site-verifications/{}", urlencoding::encode(bobs["site"].as_str().unwrap())), None).await;
    assert!(gone["deleted"].is_string(), "{gone}");
    assert_eq!(start("bob", bob).await["file"]["content"].as_str(), Some(bob_token.as_str()), "the same token after a delete");
}

/// The daily limit of unverified crawls is the owner's, kept in the catalogue: a second connector
/// doesn't buy another crawl of a site, and a refusal spends nothing. Connector `two` covers a
/// fresh site and the exhausted one (the fresh one counted first); after its refusal, a crawl of
/// the fresh site alone runs, so neither the owner's count of it nor the connector's was spent.
#[tokio::test]
async fn crawler_daily_limit_is_the_owners_across_connectors() {
    let (a, b) = (six_page_site().await, six_page_site().await);
    // Sites are counted in order of their names (`127.0.0.1:<port>`): `fresh` is checked first.
    let (fresh, spent) = if a.base < b.base { (a, b) } else { (b, a) };
    let e = crawler_env(&[("roll.crawler.unverified.max_crawls_per_day", "1")]).await;
    let id = e.post("/v1/search/clusters", json!({"name": "crawl"})).await["id"].as_str().unwrap().to_string();
    e.crawler(None, &id, "one", &spent.url("/")).await;
    assert_eq!(e.crawl(None, &id, "one").await["status"], "completed");
    e.crawler(None, &id, "two", &format!("{},{}", fresh.url("/"), spent.url("/"))).await;
    let j = e.crawl(None, &id, "two").await;
    assert!(j["status"] == "error" && j["error"].as_str().is_some_and(|m| m.contains("at most 1 times in 24 hours by one owner")), "{j}");
    e.crawler(None, &id, "two", &fresh.url("/")).await;
    let j = e.crawl(None, &id, "two").await;
    assert_eq!(j["status"], "completed", "the refused crawl spent none of the owner's or the connector's count: {j}");
}

/// Keys the fake SaaS sources take (and echo in their refusals, as a hostile source might).
const ALGOLIA_KEY: &str = "alg-admin-KEY-1234567";
const TYPESENSE_KEY: &str = "ts-admin-KEY-4567890";
const MEILI_KEY: &str = "meili-master-KEY-7890123";

/// One fake that speaks Algolia's, Typesense's and Meilisearch's APIs over a small index each:
/// records, settings, synonyms and rules. `big` (Algolia) holds 400 records of about 300 bytes.
async fn fake_saas() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let router = axum::Router::new().fallback(saas_handle);
    tokio::spawn(async move { axum::serve(listener, router).await });
    url
}

fn algolia_records(index: &str) -> Vec<Value> {
    match index {
        "products" => vec![
            json!({ "objectID": "1", "name": "Kettle", "brand": "Acme", "popularity": 50, "price": 30.0, "internal_cost": 11, "_highlightResult": { "name": {} } }),
            json!({ "objectID": "2", "name": "Teapot", "brand": "Brewer", "popularity": 80, "price": 25.0, "internal_cost": 9 }),
            json!({ "objectID": "3", "name": "Mug", "brand": "Acme", "popularity": 10, "price": 8.0, "internal_cost": 2 }),
        ],
        "big" => (0..400).map(|i| json!({ "objectID": format!("b{i}"), "text": "x".repeat(280) })).collect(),
        "flaky" => (0..300).map(|i| json!({ "objectID": format!("f{i}"), "n": i })).collect(),
        "hostile" => vec![json!({ "objectID": "h1", "name": "plain", "_id": "evil", "_routing": "r" })],
        _ => Vec::new(),
    }
}

async fn saas_handle(method: axum::http::Method, uri: axum::http::Uri, headers: axum::http::HeaderMap, body: axum::body::Bytes) -> axum::response::Response {
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    let path = uri.path().to_string();
    let q: std::collections::HashMap<String, String> = uri.query().unwrap_or_default().split('&').filter_map(|p| p.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect();
    let header = |h: &str| headers.get(h).and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
    let ok = |v: Value| axum::Json(v).into_response();
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let seg: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    // A refusal that quotes the key it was given, as a hostile source could.
    let refuse = |given: String| (StatusCode::FORBIDDEN, axum::Json(json!({ "message": format!("Invalid API key {given}"), "status": 403 }))).into_response();
    if seg[0] == "1" {
        if header("x-algolia-application-id") != "TESTAPP" || header("x-algolia-api-key") != ALGOLIA_KEY {
            return refuse(header("x-algolia-api-key"));
        }
        return match (method.as_str(), &seg[1..]) {
            ("GET", ["indexes"]) => ok(json!({ "items": [
                { "name": "products", "entries": 3, "dataSize": 512, "replicas": ["products_price_asc", "virtual(products_popular)"] },
                { "name": "products_price_asc", "entries": 3, "dataSize": 512, "primary": "products" },
                { "name": "products_popular", "entries": 0, "dataSize": 0, "primary": "products", "virtual": true },
                { "name": "big", "entries": 400, "dataSize": 120000 },
            ], "nbPages": 1 })),
            ("GET", ["indexes", "products", "settings"]) => ok(json!({
                "searchableAttributes": ["name", "unordered(brand)"],
                "attributesForFaceting": ["brand", "filterOnly(price)"],
                "customRanking": ["desc(popularity)"],
                "ranking": ["typo", "geo", "words", "filters", "proximity", "attribute", "exact", "custom"],
                "typoTolerance": true,
                "ignorePlurals": true,
                "removeStopWords": ["en"],
                "unretrievableAttributes": ["internal_cost"],
                "replicas": ["products_price_asc", "virtual(products_popular)"],
                "decompoundedAttributes": { "de": ["name"] },
                "highlightPreTag": "<em>",
            })),
            ("GET", ["indexes", "products_price_asc", "settings"]) => ok(json!({ "ranking": ["asc(price)", "typo", "words", "custom"], "primary": "products" })),
            ("GET", ["indexes", "products_popular", "settings"]) => ok(json!({ "customRanking": ["desc(popularity)"], "primary": "products" })),
            ("GET", ["indexes", "big" | "flaky", "settings"]) => ok(json!({})),
            ("GET", ["indexes", "hostile", "settings"]) => ok(json!({
                "searchableAttributes": ["_source", "name", "{{x}}"],
                "customRanking": ["desc(_id)", "asc({{x}})", "asc()"],
                "attributesToRetrieve": ["{{evil}}", "name"],
                "distinct": true,
                "attributeForDistinct": "_routing",
            })),
            ("POST", ["indexes", index, "browse"]) => {
                if *index == "flaky" {
                    let seen = body["cursor"].as_str().map_or_else(|| format!("first-{}", body["hitsPerPage"]), str::to_string);
                    FLAKY_BROWSES.lock().unwrap().push(seen.clone());
                    // The third page fails once, as a source's blip would.
                    if seen == "c200-100" && !FLAKY_FAILED.swap(true, std::sync::atomic::Ordering::SeqCst) {
                        return (StatusCode::SERVICE_UNAVAILABLE, axum::Json(json!({ "message": "try again" }))).into_response();
                    }
                }
                let all = algolia_records(index);
                let size = body["hitsPerPage"].as_u64().map(|n| n as usize);
                let (from, size) = match body["cursor"].as_str() {
                    Some(c) => {
                        let (f, s) = c.trim_start_matches('c').split_once('-').unwrap();
                        (f.parse::<usize>().unwrap(), s.parse::<usize>().unwrap())
                    }
                    None => (0, size.unwrap_or(1000)),
                };
                let page: Vec<Value> = all.iter().skip(from).take(size).cloned().collect();
                let mut v = json!({ "hits": page, "nbHits": all.len(), "page": 0 });
                if from + size < all.len() {
                    v["cursor"] = json!(format!("c{}-{size}", from + size));
                }
                ok(v)
            }
            ("POST", ["indexes", "products", "synonyms", "search"]) => ok(json!({ "nbHits": 4, "hits": [
                { "objectID": "s1", "type": "synonym", "synonyms": ["kettle", "boiler"] },
                { "objectID": "s2", "type": "onewaysynonym", "input": "cup", "synonyms": ["mug"] },
                { "objectID": "s3", "type": "altcorrection1", "word": "tea", "corrections": ["teapot"] },
                { "objectID": "s4", "type": "placeholder", "placeholder": "<size>", "replacements": ["small", "large"] },
                { "objectID": "s5", "type": "synonym", "synonyms": ["it", "information technology"] },
            ] })),
            ("POST", ["indexes", "products", "rules", "search"]) => ok(json!({ "nbHits": 3, "hits": [
                { "objectID": "pin-mug", "conditions": [{ "pattern": "kettle", "anchoring": "is" }], "consequence": { "promote": [{ "objectID": "3", "position": 0 }] } },
                { "objectID": "hide-teapot", "conditions": [{ "pattern": "brew", "anchoring": "contains" }], "consequence": { "hide": [{ "objectID": "2" }] } },
                { "objectID": "filter-acme", "conditions": [{ "pattern": "acme", "anchoring": "is" }], "consequence": { "params": { "filters": "brand:Acme", "aroundLatLng": "1,2" } } },
                { "objectID": "rewrite-chai", "conditions": [{ "pattern": "chai", "anchoring": "is" }], "consequence": { "params": { "query": { "edits": [{ "type": "replace", "delete": "chai", "insert": "teapot" }] } } } },
                { "objectID": "pin-teapot-filtered", "conditions": [{ "pattern": "pot", "anchoring": "is" }], "consequence": { "promote": [{ "objectID": "2", "position": 0 }], "filterPromotes": true } },
                // A filter value that would be a Mustache tag in its template.
                { "objectID": "inject", "conditions": [{ "pattern": "x", "anchoring": "is" }], "consequence": { "params": { "filters": "brand:{{{query}}}" } } },
            ] })),
            // 600 rules that each pin and hide: 1,200 query rules, past the 1,000 a search applies.
            ("POST", ["indexes", "big", "rules", "search"]) => {
                let (page, per) = (body["page"].as_u64().unwrap_or(0) as usize, body["hitsPerPage"].as_u64().unwrap_or(20) as usize);
                let hits: Vec<Value> = (0..600)
                    .skip(page * per)
                    .take(per)
                    .map(|i| json!({ "objectID": format!("r{i}"), "conditions": [{ "pattern": format!("q{i}"), "anchoring": "is" }], "consequence": { "promote": [{ "objectID": "b1", "position": 0 }], "hide": [{ "objectID": "b2" }] } }))
                    .collect();
                ok(json!({ "nbHits": 600, "hits": hits }))
            }
            ("POST", [_, _, "synonyms" | "rules", "search"]) => ok(json!({ "nbHits": 0, "hits": [] })),
            _ => (StatusCode::NOT_FOUND, axum::Json(json!({ "message": "not found" }))).into_response(),
        };
    }
    if matches!(seg[0], "collections" | "debug" | "synonym_sets" | "curation_sets") {
        if header("x-typesense-api-key") != TYPESENSE_KEY {
            return refuse(header("x-typesense-api-key"));
        }
        if seg.get(1) == Some(&"live") {
            return live_collection(&seg[2..], uri.query().unwrap_or_default());
        }
        let schema = json!({ "name": "books", "num_documents": 3, "default_sorting_field": "year", "synonym_sets": ["common"], "curation_sets": ["promos"], "fields": [
            { "name": "title", "type": "string" },
            { "name": "author", "type": "string", "facet": true },
            { "name": "year", "type": "int32", "sort": true },
            { "name": "loc", "type": "geopoint" },
            { "name": "store.loc", "type": "geopoint" },
            { "name": "cover", "type": "image" },
        ] });
        return match &seg[..] {
            ["debug"] => ok(json!({ "state": 1, "version": "28.0" })),
            // Typesense 29's synonym sets and 30's curation sets, which the schema names.
            ["synonym_sets", "common"] => ok(json!({ "name": "common", "items": [{ "id": "lit", "synonyms": ["literature", "letters"] }] })),
            ["curation_sets", "promos"] => ok(json!({ "name": "promos", "items": [{ "id": "pin-ulysses", "rule": { "query": "modern", "match": "exact" }, "includes": [{ "id": "b3", "position": 1 }] }] })),
            ["collections"] => ok(json!([schema])),
            ["collections", "books"] => ok(schema),
            ["collections", "books", "documents", "export"] => {
                let lines = [
                    json!({ "id": "b1", "title": "Dune", "author": "Herbert", "year": 1965, "loc": [48.85, 2.35] }),
                    json!({ "id": "b2", "title": "Emma", "author": "Austen", "year": 1815, "loc": [51.5, -0.12], "store": { "loc": [48.2, 16.37] } }),
                    json!({ "id": "b3", "title": "Ulysses", "author": "Joyce", "year": 1922, "loc": [53.35, -6.26] }),
                ];
                // In pieces, a line split across them, as a stream comes.
                let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
                let (a, b) = text.split_at(text.len() / 2);
                let chunks = vec![Ok::<_, std::io::Error>(axum::body::Bytes::from(a.to_string())), Ok(axum::body::Bytes::from(b.to_string()))];
                axum::response::Response::new(axum::body::Body::from_stream(futures_util::stream::iter(chunks)))
            }
            ["collections", "books", "synonyms"] => ok(json!({ "synonyms": [
                { "id": "novel", "synonyms": ["novel", "book"] },
                { "id": "sf", "root": "scifi", "synonyms": ["science fiction"] },
            ] })),
            ["collections", "books", "overrides"] => ok(json!({ "overrides": [
                { "id": "pin-emma", "rule": { "query": "classic", "match": "exact" }, "includes": [{ "id": "b2", "position": 1 }], "excludes": [{ "id": "b3" }] },
                { "id": "only-filter", "rule": { "query": "old", "match": "contains" }, "filter_by": "year:<1900" },
            ] })),
            _ => (StatusCode::NOT_FOUND, axum::Json(json!({ "message": "Not Found" }))).into_response(),
        };
    }
    if header("authorization") != format!("Bearer {MEILI_KEY}") {
        return refuse(header("authorization"));
    }
    let movies = [
        json!({ "movie_id": 7, "title": "Alien", "overview": "a science fiction film", "genres": ["sf", "horror"], "year": 1979 }),
        json!({ "movie_id": 8, "title": "Arrival", "overview": "a science fiction story", "genres": ["sf"], "year": 2016 }),
        json!({ "movie_id": 9, "title": "Heat", "overview": "A heist in Los Angeles", "genres": ["crime"], "year": 1995 }),
    ];
    match &seg[..] {
        ["version"] => ok(json!({ "pkgVersion": "1.12.0" })),
        ["indexes"] => ok(json!({ "results": [{ "uid": "movies", "primaryKey": "movie_id" }], "offset": 0, "limit": 1000, "total": 1 })),
        ["stats"] => ok(json!({ "indexes": { "movies": { "numberOfDocuments": 3, "rawDocumentDbSize": 900 } } })),
        ["indexes", "movies"] => ok(json!({ "uid": "movies", "primaryKey": "movie_id" })),
        ["indexes", "movies", "settings"] => ok(json!({
            "displayedAttributes": ["*"], "searchableAttributes": ["title", "overview"],
            "filterableAttributes": ["genres"], "sortableAttributes": ["year"],
            "rankingRules": ["words", "typo", "proximity", "attribute", "sort", "exactness", "year:desc"],
            "stopWords": ["the"], "synonyms": { "sf": ["science fiction"], "the matrix": ["matrix"] }, "distinctAttribute": null,
            "typoTolerance": { "enabled": true, "minWordSizeForTypos": { "oneTypo": 5, "twoTypos": 9 }, "disableOnWords": [], "disableOnAttributes": [] },
            "separatorTokens": [], "nonSeparatorTokens": [], "dictionary": ["J. R. R."], "proximityPrecision": "byWord", "embedders": {},
        })),
        ["indexes", "movies", "documents"] => {
            let offset: usize = q.get("offset").and_then(|v| v.parse().ok()).unwrap_or(0);
            let limit: usize = q.get("limit").and_then(|v| v.parse().ok()).unwrap_or(20);
            ok(json!({ "results": movies.iter().skip(offset).take(limit).collect::<Vec<_>>(), "offset": offset, "limit": limit, "total": movies.len() }))
        }
        _ => (StatusCode::NOT_FOUND, axum::Json(json!({ "message": "Index not found" }))).into_response(),
    }
}

/// The fake Algolia `flaky` index's browse requests (`first-<size>` or the cursor), and whether
/// its third page has failed yet.
static FLAKY_BROWSES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
static FLAKY_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The fake Typesense `live` collection, which a test changes, and its exports' queries.
static LIVE: std::sync::Mutex<Vec<Value>> = std::sync::Mutex::new(Vec::new());
static LIVE_EXPORTS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Typesense's `live` collection: its schema and its export, which takes `filter_by` on
/// `updated_at` (`updated_at:>=<n>`).
fn live_collection(rest: &[&str], query: &str) -> axum::response::Response {
    use axum::response::IntoResponse;
    let docs = LIVE.lock().unwrap().clone();
    match rest {
        [] => axum::Json(json!({ "name": "live", "num_documents": docs.len(), "fields": [{ "name": "title", "type": "string" }, { "name": "updated_at", "type": "int64" }] })).into_response(),
        // A catch-up asks how many records changed before it starts.
        ["documents", "search"] => {
            let since = query.split('&').find_map(|p| p.strip_prefix("filter_by=")).map(percent_decode).and_then(|f| f.strip_prefix("updated_at:>=").and_then(|n| n.parse::<i64>().ok()));
            let found = docs.iter().filter(|d| since.is_none_or(|t| d["updated_at"].as_i64().unwrap_or(0) >= t)).count();
            axum::Json(json!({ "found": found, "hits": [] })).into_response()
        }
        ["documents", "export"] => {
            LIVE_EXPORTS.lock().unwrap().push(query.to_string());
            let since = query.strip_prefix("filter_by=").map(percent_decode).and_then(|f| f.strip_prefix("updated_at:>=").and_then(|n| n.parse::<i64>().ok()));
            let text: String = docs.iter().filter(|d| since.is_none_or(|t| d["updated_at"].as_i64().unwrap_or(0) >= t)).map(|d| format!("{d}\n")).collect();
            text.into_response()
        }
        ["synonyms"] => axum::Json(json!({ "synonyms": [] })).into_response(),
        ["overrides"] => axum::Json(json!({ "overrides": [] })).into_response(),
        _ => axum::http::StatusCode::NOT_FOUND.into_response(),
    }
}

/// An env whose Algolia calls go to the fake ([`fake_saas`]), with `more` node settings.
async fn saas_env(more: &[(&str, &str)]) -> (Env, String) {
    let fake = fake_saas().await;
    let f = fake.clone();
    let more: Vec<(String, String)> = more.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    let e = env_with(move |c| {
        c.node_settings.push((search_control::REINDEX_ALLOW_PRIVATE.into(), "true".into()));
        c.node_settings.push((search_control::MIGRATE_ALGOLIA_URL.into(), f));
        c.node_settings.extend(more);
    })
    .await;
    e.post("/v1/search/clusters", json!({ "name": "shop" })).await;
    (e, fake)
}

impl Env {
    /// A console request on cluster `shop`: the status and the parsed body.
    async fn shop(&self, method: &str, path: &str, body: Option<Value>) -> (u64, Value) {
        let (_, r) = self.call(reqwest::Method::POST, "/v1/search/clusters/shop/request", Some(json!({ "method": method, "path": path, "body": body }))).await;
        (r["status"].as_u64().unwrap_or(0), serde_json::from_str(r["body"].as_str().unwrap_or("null")).unwrap_or(Value::Null))
    }

    /// Waits for a copy's task to end: its `GET _tasks/<id>` answer.
    async fn task_done(&self, task: &str) -> Value {
        let (_, t) = self.shop("GET", &format!("/_tasks/{task}?wait_for_completion=true&timeout=30s"), None).await;
        assert_eq!(t["completed"], true, "{t}");
        t
    }
}

/// The names of a `not_mapped` list's entries.
fn not_mapped(row: &Value) -> Vec<String> {
    row["plan"]["not_mapped"].as_array().unwrap().iter().map(|n| n["name"].as_str().unwrap().to_string()).collect()
}

/// Algolia into roll: the listing (a replica names its primary), a dry run that makes nothing,
/// then the copy: records with `objectID` as `_id`, searchable attributes as default fields,
/// facets as keyword sub-fields, `unretrievableAttributes` out of `_source`, synonyms in a set
/// the search analyzer reads, promote and hide rules as query rules, replicas as sort templates,
/// and everything that didn't map listed with why. The search template searches as Algolia did.
#[tokio::test]
async fn importing_from_algolia() {
    let (e, _) = saas_env(&[]).await;
    let source = json!({ "kind": "algolia", "app_id": "TESTAPP", "api_key": ALGOLIA_KEY });
    let listed = e.post("/v1/search/clusters/shop/migrate/inspect", json!({ "source": source })).await;
    let rows = listed["indices"].as_array().unwrap();
    let replica = rows.iter().find(|r| r["index"] == "products_price_asc").unwrap();
    assert_eq!((replica["replica_of"].as_str(), listed["remote"]["distribution"].as_str()), (Some("products"), Some("algolia")), "{listed}");
    assert_eq!(rows.iter().find(|r| r["index"] == "products").unwrap()["docs"], 3, "{listed}");

    let planned = e.post("/v1/search/clusters/shop/migrate", json!({ "source": source, "indices": [{ "index": "products" }], "dry_run": true })).await;
    let row = &planned["indices"][0];
    let skipped = not_mapped(row);
    for s in ["s4", "ranking: typo, geo, words, filters, proximity, attribute, exact"] {
        assert!(skipped.iter().any(|n| n == s), "{s} not mapped: {planned}");
    }
    // A rule that filters (and sets a parameter roll doesn't take) is a template of its own; the
    // parameter is listed.
    let not_mapped_reason = |name: &str| row["plan"]["not_mapped"].as_array().unwrap().iter().find(|n| n["name"] == name).map(|n| n["reason"].as_str().unwrap().to_string());
    assert!(not_mapped_reason("filter-acme").is_some_and(|r| r.contains("aroundLatLng")), "{planned}");
    assert!(not_mapped_reason("inject").is_some_and(|r| r.contains("`{`")), "{planned}");
    let templates: Vec<&str> = row["plan"]["rule_templates"].as_array().unwrap().iter().map(|t| t["template"].as_str().unwrap()).collect();
    assert_eq!(templates, ["products-search-rule-filter-acme", "products-search-rule-rewrite-chai"], "{planned}");
    assert!(skipped.iter().any(|n| n.starts_with("decompoundedAttributes")), "{planned}");
    assert!(!skipped.iter().any(|n| n.starts_with("highlightPreTag")), "display settings aren't listed: {planned}");
    assert_eq!((row["plan"]["synonyms"].as_u64(), row["plan"]["rules"].as_u64(), row["task"].as_str()), (Some(4), Some(3), None), "{planned}");
    assert!(row["plan"]["notes"].as_array().unwrap().iter().any(|n| n.as_str().is_some_and(|n| n.contains("rules_query"))), "{planned}");
    assert_eq!(e.shop("HEAD", "/products", None).await.0, 404, "a dry run makes nothing");

    let started = e.post("/v1/search/clusters/shop/migrate", json!({ "source": source, "indices": [{ "index": "products" }], "size": 2 })).await;
    let row = &started["indices"][0];
    let t = e.task_done(row["task"].as_str().unwrap_or_else(|| panic!("{started}"))).await;
    assert_eq!((t["response"]["created"].as_u64(), t["response"]["batches"].as_u64(), t["error"].is_null()), (Some(3), Some(2), true), "{t}");
    assert_eq!(t["task"]["description"], "reindex from [algolia app [TESTAPP]][products] to [products]", "{t}");

    let (_, m) = e.shop("GET", "/products/_mapping", None).await;
    let m = &m["products"]["mappings"];
    assert_eq!((m["properties"]["objectID"]["type"].as_str(), m["properties"]["brand"]["fields"]["keyword"]["type"].as_str()), (Some("keyword"), Some("keyword")), "{m}");
    assert_eq!(m["_source"]["excludes"], json!(["internal_cost"]), "{m}");
    let (_, s) = e.shop("GET", "/products/_settings?flat_settings=true", None).await;
    let s = &s["products"]["settings"];
    assert_eq!((s["index.query.default_field"].clone(), s["index.analysis.filter.roll_plurals.language"].as_str()), (json!(["name^2", "brand"]), Some("minimal_english")), "{s}");
    let (_, doc) = e.shop("GET", "/products/_doc/1", None).await;
    assert!(doc["_source"]["internal_cost"].is_null() && doc["_source"]["_highlightResult"].is_null() && doc["_source"]["name"] == "Kettle", "{doc}");
    let (_, syn) = e.shop("GET", "/_synonyms/products-synonyms", None).await;
    let mut rules: Vec<&str> = syn["synonyms_set"].as_array().unwrap().iter().map(|r| r["synonyms"].as_str().unwrap()).collect();
    rules.sort();
    // `it` is an English stop word: the synonyms are parsed before stop words go.
    assert_eq!(rules, ["cup => cup, mug", "it, information technology", "kettle, boiler", "tea => tea, teapot"], "{syn}");
    let (_, qr) = e.shop("GET", "/_query_rules/products-rules", None).await;
    let kinds: Vec<(&str, &str)> = qr["rules"].as_array().unwrap().iter().map(|r| (r["rule_id"].as_str().unwrap(), r["type"].as_str().unwrap())).collect();
    assert_eq!(kinds, [("pin-mug", "pinned"), ("hide-teapot-exclude", "exclude")], "{qr}");
    assert_eq!(e.shop("GET", "/_scripts/products-search-products_price_asc", None).await.0, 200);

    // The template: a typo still finds the kettle, the rule pins the mug first, `boiler` is a
    // synonym, and `brew` hides the teapot.
    let search_with = async |params: Value| {
        let (s, v) = e.shop("POST", "/products/_search/template", Some(json!({ "id": "products-search", "params": params }))).await;
        assert_eq!(s, 200, "{v}");
        v["hits"]["hits"].as_array().unwrap().iter().map(|h| h["_id"].as_str().unwrap().to_string()).collect::<Vec<_>>()
    };
    let search = async |q: &str| search_with(json!({ "query": q })).await;
    assert_eq!(search("kettle").await, ["3", "1"]);
    assert_eq!(search("ketle").await, ["1"]);
    assert_eq!(search("boiler").await, ["1"]);
    assert!(!search("brew teapot").await.contains(&"2".to_string()));
    // Rules match the text as sent: "Kettle" pins nothing, unless its lowercased form comes as
    // `rules_query`.
    assert_eq!(search("Kettle").await, ["1"]);
    assert_eq!(search_with(json!({ "query": "Kettle", "rules_query": "kettle" })).await, ["3", "1"]);
    // `filters` filters the results; an ordinary pin shows anyway (Algolia's default), a
    // `filterPromotes` rule's pin only when it matches.
    let brewer = json!({ "term": { "brand.keyword": "Brewer" } });
    let acme = json!({ "term": { "brand.keyword": "Acme" } });
    assert_eq!(search_with(json!({ "query": "kettle", "filters": brewer })).await, ["3"]);
    assert_eq!(search("pot").await, ["2"]);
    assert!(search_with(json!({ "query": "pot", "filters": acme })).await.is_empty());
    // The rules' templates: Algolia's filter, and its query edit applied to the pattern.
    let rule_search = async |template: &str, q: &str| {
        let (s, v) = e.shop("POST", "/products/_search/template", Some(json!({ "id": template, "params": { "query": q } }))).await;
        assert_eq!(s, 200, "{v}");
        v["hits"]["hits"].as_array().unwrap().iter().map(|h| h["_id"].as_str().unwrap().to_string()).collect::<Vec<_>>()
    };
    assert_eq!(rule_search("products-search-rule-filter-acme", "teapot kettle").await, ["1"]);
    assert_eq!(rule_search("products-search-rule-rewrite-chai", "chai").await, ["2"]);

    // Names that can't reach a mapping or the template are left out and listed, never failing
    // the index: metadata fields (also in the records), `{{`, an empty `asc()`.
    let started = e.post("/v1/search/clusters/shop/migrate", json!({ "source": source, "indices": [{ "index": "hostile" }] })).await;
    let row = &started["indices"][0];
    let t = e.task_done(row["task"].as_str().unwrap_or_else(|| panic!("{started}"))).await;
    assert_eq!(t["response"]["created"].as_u64(), Some(1), "{t}");
    let skipped = not_mapped(row);
    for s in ["attribute: _id", "attribute: _routing", "attribute: {{evil}}", "customRanking: asc()", "searchable attribute: _source", "searchable attribute: {{x}}"] {
        assert!(skipped.iter().any(|n| n == s), "{s} not mapped: {started}");
    }
    let (_, doc) = e.shop("GET", "/hostile/_doc/h1", None).await;
    assert_eq!(doc["_source"], json!({ "objectID": "h1", "name": "plain" }), "{doc}");
    let (s, v) = e.shop("POST", "/hostile/_search/template", Some(json!({ "id": "hostile-search", "params": { "query": "plain" } }))).await;
    assert_eq!((s, v["hits"]["total"]["value"].as_u64()), (200, Some(1)), "{v}");
}

/// Typesense into roll: the schema's types mapped (a facet as a keyword sub-field, a geopoint's
/// `[lat, lng]` written as `{lat, lon}`), the JSONL export copied as it streams, synonyms (one
/// way from a root), an override's includes and excludes as query rules, and an override that
/// only filters listed as not mapped, with the image field.
#[tokio::test]
async fn importing_from_typesense() {
    let (e, fake) = saas_env(&[]).await;
    let source = json!({ "kind": "typesense", "host": fake, "api_key": TYPESENSE_KEY });
    let listed = e.post("/v1/search/clusters/shop/migrate/inspect", json!({ "source": source })).await;
    assert_eq!((listed["indices"][0]["index"].as_str(), listed["indices"][0]["docs"].as_u64(), listed["remote"]["version"].as_str()), (Some("books"), Some(3), Some("28.0")), "{listed}");
    let started = e.post("/v1/search/clusters/shop/migrate", json!({ "source": source, "indices": [{ "index": "books" }] })).await;
    let row = &started["indices"][0];
    let t = e.task_done(row["task"].as_str().unwrap_or_else(|| panic!("{started}"))).await;
    assert_eq!(t["response"]["created"].as_u64(), Some(3), "{t}");
    let skipped = not_mapped(row);
    assert!(skipped.contains(&"only-filter".to_string()) && skipped.contains(&"cover".to_string()), "{started}");

    let (_, m) = e.shop("GET", "/books/_mapping", None).await;
    let p = &m["books"]["mappings"]["properties"];
    assert_eq!(
        (p["author"]["fields"]["keyword"]["type"].as_str(), p["year"]["type"].as_str(), p["loc"]["type"].as_str(), p["id"]["type"].as_str()),
        (Some("keyword"), Some("integer"), Some("geo_point"), Some("keyword")),
        "{m}"
    );
    let (_, doc) = e.shop("GET", "/books/_doc/b2", None).await;
    assert_eq!(doc["_source"]["loc"], json!({ "lat": 51.5, "lon": -0.12 }), "{doc}");
    assert_eq!(doc["_source"]["store"]["loc"], json!({ "lat": 48.2, "lon": 16.37 }), "{doc}");
    assert_eq!(p["store"]["properties"]["loc"]["type"], "geo_point", "{m}");
    let (_, near) = e.shop("POST", "/books/_search", Some(json!({ "query": { "geo_distance": { "distance": "50km", "loc": { "lat": 51.5, "lon": -0.1 } } } }))).await;
    assert_eq!(near["hits"]["hits"][0]["_id"], "b2", "{near}");
    let (_, syn) = e.shop("GET", "/_synonyms/books-synonyms", None).await;
    let mut rules: Vec<&str> = syn["synonyms_set"].as_array().unwrap().iter().map(|r| r["synonyms"].as_str().unwrap()).collect();
    rules.sort();
    // The collection's own synonyms and its synonym set's; its overrides and its curation set's.
    assert_eq!(rules, ["literature, letters", "novel, book", "scifi => scifi, science fiction"], "{syn}");
    let (_, qr) = e.shop("GET", "/_query_rules/books-rules", None).await;
    let ids: Vec<&str> = qr["rules"].as_array().unwrap().iter().map(|r| r["rule_id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["pin-emma", "pin-emma-exclude", "pin-ulysses"], "{qr}");
    let (_, found) = e.shop("POST", "/books/_search/template", Some(json!({ "id": "books-search", "params": { "query": "classic" } }))).await;
    let ids: Vec<&str> = found["hits"]["hits"].as_array().unwrap().iter().map(|h| h["_id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["b2"], "{found}");
}

/// Meilisearch into roll: the primary key as `_id`, documents read in offset pages, searchable
/// attributes as default fields, filterable and sortable ones as keyword sub-fields, a custom
/// ranking rule as a sort, stop words and synonyms at search time; the default ranking rules
/// and the dictionary listed as not mapped.
#[tokio::test]
async fn importing_from_meilisearch() {
    let (e, fake) = saas_env(&[]).await;
    let source = json!({ "kind": "meilisearch", "host": fake, "api_key": MEILI_KEY });
    let listed = e.post("/v1/search/clusters/shop/migrate/inspect", json!({ "source": source })).await;
    assert_eq!((listed["indices"][0]["docs"].as_u64(), listed["indices"][0]["size_bytes"].as_u64()), (Some(3), Some(900)), "{listed}");
    let started = e.post("/v1/search/clusters/shop/migrate", json!({ "source": source, "indices": [{ "index": "movies", "dest": "films" }], "size": 2 })).await;
    let row = &started["indices"][0];
    let t = e.task_done(row["task"].as_str().unwrap_or_else(|| panic!("{started}"))).await;
    assert_eq!((t["response"]["created"].as_u64(), t["response"]["batches"].as_u64()), (Some(3), Some(2)), "{t}");
    let skipped = not_mapped(row);
    assert!(skipped.iter().any(|n| n.starts_with("rankingRules")) && skipped.iter().any(|n| n.starts_with("dictionary")), "{started}");
    let (_, doc) = e.shop("GET", "/films/_doc/8", None).await;
    assert_eq!(doc["_source"]["title"], "Arrival", "{doc}");
    let (_, m) = e.shop("GET", "/films/_mapping", None).await;
    let p = &m["films"]["mappings"]["properties"];
    assert_eq!((p["genres"]["type"].as_str(), p["title"]["type"].as_str()), (Some("keyword"), Some("text")), "{m}");
    let (_, s) = e.shop("GET", "/films/_settings?flat_settings=true", None).await;
    assert_eq!(s["films"]["settings"]["index.query.default_field"], json!(["title^2", "overview"]), "{s}");
    let (_, syn) = e.shop("GET", "/_synonyms/films-synonyms", None).await;
    assert_eq!(syn["synonyms_set"][0]["synonyms"], "sf => sf, science fiction", "{syn}");
    // `the` is a stop word: the rule still builds (synonyms are parsed before stop words go).
    assert_eq!(syn["synonyms_set"][1]["synonyms"], "the matrix => the matrix, matrix", "{syn}");
    // `year:desc` sorts after relevance: two equal matches come newest first.
    let (_, found) = e.shop("POST", "/films/_search/template", Some(json!({ "id": "films-search", "params": { "query": "the sf" } }))).await;
    let ids: Vec<&str> = found["hits"]["hits"].as_array().unwrap().iter().map(|h| h["_id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["8", "7"], "{found}");
}

/// A SaaS source's key is in no answer, no error (a refusal that echoes it included), no task
/// description and no log line, from inspect through the copy's end.
#[tokio::test]
async fn saas_keys_are_never_shown() {
    use std::io::Write;
    #[derive(Clone, Default)]
    struct Logs(Arc<std::sync::Mutex<Vec<u8>>>);
    impl Write for Logs {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let logs = Logs::default();
    let sink = logs.clone();
    let subscriber = tracing_subscriber::fmt().with_max_level(tracing::Level::TRACE).with_writer(move || sink.clone()).with_ansi(false).finish();
    // The test runs on one thread: everything it starts logs here.
    let _logging = tracing::subscriber::set_default(subscriber);
    let (e, fake) = saas_env(&[]).await;
    let mut seen = Vec::new();
    for (source, key) in [
        (json!({ "kind": "algolia", "app_id": "TESTAPP", "api_key": ALGOLIA_KEY }), ALGOLIA_KEY),
        (json!({ "kind": "typesense", "host": fake, "api_key": TYPESENSE_KEY }), TYPESENSE_KEY),
        (json!({ "kind": "meilisearch", "host": fake, "api_key": MEILI_KEY }), MEILI_KEY),
    ] {
        let mut wrong = source.clone();
        wrong["api_key"] = json!(format!("{key}-wrong"));
        let (s, v) = e.call(reqwest::Method::POST, "/v1/search/clusters/shop/migrate/inspect", Some(json!({ "source": wrong }))).await;
        assert!(s == 400 && v["error"].as_str().is_some_and(|m| m.contains("answered 403")), "{v}");
        seen.push(v.to_string());
        seen.push(e.post("/v1/search/clusters/shop/migrate/inspect", json!({ "source": source })).await.to_string());
        let index = match source["kind"].as_str() {
            Some("algolia") => "products",
            Some("typesense") => "books",
            _ => "movies",
        };
        let (_, v) = e.call(reqwest::Method::POST, "/v1/search/clusters/shop/migrate", Some(json!({ "source": wrong, "indices": [{ "index": index, "dest": format!("{index}-x") }] }))).await;
        seen.push(v.to_string());
        let started = e.post("/v1/search/clusters/shop/migrate", json!({ "source": source, "indices": [{ "index": index }] })).await;
        seen.push(started.to_string());
        let task = started["indices"][0]["task"].as_str().unwrap_or_else(|| panic!("{started}")).to_string();
        seen.push(e.shop("GET", "/_tasks?detailed=true&actions=*reindex", None).await.1.to_string());
        seen.push(e.task_done(&task).await.to_string());
        for text in &seen {
            assert!(!text.contains(key), "{key} in {text}");
        }
    }
    // Whatever this thread logged, at every level (often nothing: the import logs no events).
    let logged = String::from_utf8_lossy(&logs.0.lock().unwrap()).into_owned();
    for key in [ALGOLIA_KEY, TYPESENSE_KEY, MEILI_KEY] {
        assert!(!logged.contains(key), "{key} logged");
    }
}

/// A source page past the node's answer bound is refused, never buffered: the copy fails with
/// roll's limit (its memory given back), and picking the index again with smaller pages copies
/// into the index the first attempt made.
#[tokio::test]
async fn a_saas_page_past_the_bound_is_refused() {
    let (e, _) = saas_env(&[(search_es::api::remote::BUFFER_LIMIT, "64kb")]).await;
    let source = json!({ "kind": "algolia", "app_id": "TESTAPP", "api_key": ALGOLIA_KEY });
    let started = e.post("/v1/search/clusters/shop/migrate", json!({ "source": source, "indices": [{ "index": "big" }] })).await;
    // 1,200 query rules from 600: the first 1,000 in 10 rulesets, the rest listed; the template
    // still searches.
    let plan = &started["indices"][0]["plan"];
    assert_eq!((plan["rules"].as_u64(), plan["rulesets"].as_array().map(Vec::len)), (Some(1000), Some(10)), "{started}");
    assert!(plan["not_mapped"].as_array().unwrap().iter().any(|n| n["reason"].as_str().is_some_and(|r| r.starts_with("past the 1000 query rules"))), "{started}");
    let (s, v) = e.shop("POST", "/big/_search/template", Some(json!({ "id": "big-search", "params": { "query": "q1" } }))).await;
    assert_eq!(s, 200, "{v}");
    let t = e.task_done(started["indices"][0]["task"].as_str().unwrap_or_else(|| panic!("{started}"))).await;
    assert!(t["error"]["reason"].as_str().is_some_and(|r| r.contains("too large")), "{t}");
    assert!(t["error"]["caused_by"]["reason"].as_str().is_some_and(|r| r.ends_with("for the configured buffer limit [65536]")), "{t}");
    assert_eq!(e.control.node.reindex().budget.used(), 0);
    let again = e.post("/v1/search/clusters/shop/migrate", json!({ "source": source, "indices": [{ "index": "big" }], "size": 100 })).await;
    assert_eq!(again["indices"][0]["restarted"], true, "{again}");
    let t = e.task_done(again["indices"][0]["task"].as_str().unwrap()).await;
    assert_eq!(t["response"]["created"].as_u64(), Some(400), "{t}");
}

/// The SaaS sources go through the guard: a Typesense or Meilisearch URL at a private or
/// link-local address, and an operator's Algolia URL there, are refused unless the node allows
/// private addresses, and the answer doesn't say which.
#[tokio::test]
async fn saas_sources_are_guarded() {
    let e = env_with(|c| c.node_settings.push((search_control::MIGRATE_ALGOLIA_URL.into(), "http://127.0.0.1:9".into()))).await;
    e.post("/v1/search/clusters", json!({ "name": "shop" })).await;
    for source in [
        json!({ "kind": "typesense", "host": "http://127.0.0.1:8108", "api_key": "k" }),
        json!({ "kind": "meilisearch", "host": "http://169.254.169.254" }),
        json!({ "kind": "algolia", "app_id": "APP", "api_key": "k" }),
    ] {
        let (s, v) = e.call(reqwest::Method::POST, "/v1/search/clusters/shop/migrate/inspect", Some(json!({ "source": source }))).await;
        assert!(s == 400 && v["error"].as_str().is_some_and(|m| m.starts_with("couldn't reach")), "{source}: {v}");
    }
}

/// A copy that stopped part way (the source failed a page) resumes from its last page when the
/// index is picked again: its place is in the index's `_meta.roll_import`, the pages before it
/// aren't read again, and every record ends up copied once.
#[tokio::test]
async fn a_stopped_saas_copy_resumes_from_its_last_page() {
    let (e, _) = saas_env(&[]).await;
    let source = json!({ "kind": "algolia", "app_id": "TESTAPP", "api_key": ALGOLIA_KEY });
    let started = e.post("/v1/search/clusters/shop/migrate", json!({ "source": source, "indices": [{ "index": "flaky" }], "size": 100 })).await;
    let t = e.task_done(started["indices"][0]["task"].as_str().unwrap_or_else(|| panic!("{started}"))).await;
    assert!(t["error"].is_object() && t["response"].is_null(), "{t}");
    let (_, m) = e.shop("GET", "/flaky/_mapping", None).await;
    let copy = &m["flaky"]["mappings"]["_meta"]["roll_import"]["copy"];
    assert_eq!((copy["state"].as_str(), copy["position"].clone()), (Some("stopped"), json!({ "cursor": "c200-100" })), "{m}");

    let again = e.post("/v1/search/clusters/shop/migrate", json!({ "source": source, "indices": [{ "index": "flaky" }], "size": 100 })).await;
    assert!(again["indices"][0]["resumed"].is_string(), "{again}");
    let t = e.task_done(again["indices"][0]["task"].as_str().unwrap()).await;
    assert_eq!(t["response"]["created"].as_u64(), Some(100), "{t}");
    let (_, n) = e.shop("GET", "/flaky/_count", None).await;
    assert_eq!(n["count"], 300, "{n}");
    let browses = FLAKY_BROWSES.lock().unwrap().clone();
    assert_eq!(browses.iter().filter(|b| *b == "first-100").count(), 1, "the first page was read again: {browses:?}");
    let (_, m) = e.shop("GET", "/flaky/_mapping", None).await;
    assert_eq!(m["flaky"]["mappings"]["_meta"]["roll_import"]["copy"]["state"], "done", "{m}");
}

/// After the copy, a catch-up reads what changed at the source: with `since_attribute`, only
/// the records changed since the copy started (Typesense's `filter_by`), the changed and the new
/// one written; without it, every record, none written because none differs. Cutover then moves
/// the alias to the copy in one step.
#[tokio::test]
async fn catching_up_and_cutting_over() {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    *LIVE.lock().unwrap() = (1..=3).map(|i| json!({ "id": format!("l{i}"), "title": format!("item {i}"), "updated_at": now - 10_000 })).collect();
    let (e, fake) = saas_env(&[]).await;
    let source = json!({ "kind": "typesense", "host": fake, "api_key": TYPESENSE_KEY });
    // An index an older roll made for this copy, whose record holds only where it came from: the
    // copy starts over with a full record (later catch-ups need its id field).
    let from = format!("typesense:{fake}:live");
    let (s, v) = e.shop("PUT", "/live-v1", Some(json!({ "mappings": { "_meta": { "roll_import": { "from": from }, "kept": "yes" } } }))).await;
    assert_eq!(s, 200, "{v}");
    let started = e.post("/v1/search/clusters/shop/migrate", json!({ "source": source, "indices": [{ "index": "live", "dest": "live-v1" }] })).await;
    assert_eq!((started["indices"][0]["restarted"].as_bool(), started["indices"][0]["resumed"].as_str()), (Some(true), None), "{started}");
    e.task_done(started["indices"][0]["task"].as_str().unwrap_or_else(|| panic!("{started}"))).await;

    let pick = json!([{ "index": "live", "dest": "live-v1" }]);
    // A unit that doesn't fit the attribute is refused; nothing changed yet reads as nothing,
    // with no task and the catch-up time unmoved.
    let (_, wrong) = e.call(reqwest::Method::POST, "/v1/search/clusters/shop/migrate", Some(json!({ "source": source, "indices": pick, "step": "catch_up", "since_attribute": "updated_at", "since_unit": "ms" }))).await;
    assert!(wrong["indices"][0]["error"].as_str().is_some_and(|m| m.contains("is since_unit s?")), "{wrong}");
    let quiet = e.post("/v1/search/clusters/shop/migrate", json!({ "source": source, "indices": pick, "step": "catch_up", "since_attribute": "updated_at" })).await;
    assert_eq!((quiet["indices"][0]["read"].as_u64(), quiet["indices"][0]["task"].as_str()), (Some(0), None), "{quiet}");

    {
        let mut docs = LIVE.lock().unwrap();
        docs[1] = json!({ "id": "l2", "title": "changed", "updated_at": now });
        docs.push(json!({ "id": "l4", "title": "new", "updated_at": now }));
    }
    let caught = e.post("/v1/search/clusters/shop/migrate", json!({ "source": source, "indices": pick, "step": "catch_up", "since_attribute": "updated_at" })).await;
    assert_eq!(caught["indices"][0]["method"], "since_attribute", "{caught}");
    let t = e.task_done(caught["indices"][0]["task"].as_str().unwrap_or_else(|| panic!("{caught}"))).await;
    assert_eq!((t["response"]["created"].as_u64(), t["response"]["updated"].as_u64()), (Some(1), Some(1)), "{t}");
    assert!(LIVE_EXPORTS.lock().unwrap().last().is_some_and(|q| q.starts_with("filter_by=updated_at%3A%3E%3D")), "{:?}", LIVE_EXPORTS.lock().unwrap());
    let (_, doc) = e.shop("GET", "/live-v1/_doc/l2", None).await;
    assert_eq!(doc["_source"]["title"], "changed", "{doc}");

    let full = e.post("/v1/search/clusters/shop/migrate", json!({ "source": source, "indices": pick, "step": "catch_up" })).await;
    let t = e.task_done(full["indices"][0]["task"].as_str().unwrap_or_else(|| panic!("{full}"))).await;
    assert_eq!((t["response"]["noops"].as_u64(), t["response"]["created"].as_u64(), t["response"]["updated"].as_u64()), (Some(4), Some(0), Some(0)), "{t}");
    let (_, m) = e.shop("GET", "/live-v1/_mapping", None).await;
    let meta = &m["live-v1"]["mappings"]["_meta"];
    // The record is kept beside what else `_meta` held.
    assert!(meta["roll_import"]["caught_up_ms"].is_i64() && meta["kept"] == "yes", "{m}");

    // The tenant's own alias of that name, with a filter: the cutover names it, and moves the
    // alias off it only when the alias is named on purpose. Cutover needs no key.
    let (s, v) = e.shop("PUT", "/tenant-idx", Some(json!({ "aliases": { "live": { "filter": { "term": { "x": 1 } } } } }))).await;
    assert_eq!(s, 200, "{v}");
    let keyless = json!({ "kind": "typesense", "host": fake });
    let (_, refused) = e.call(reqwest::Method::POST, "/v1/search/clusters/shop/migrate", Some(json!({ "source": keyless, "indices": [{ "index": "live", "dest": "live-v1" }], "step": "cutover" }))).await;
    assert!(refused["indices"][0]["error"].as_str().is_some_and(|m| m.contains("tenant-idx")), "{refused}");
    let cut = e.post("/v1/search/clusters/shop/migrate", json!({ "source": keyless, "indices": [{ "index": "live", "dest": "live-v1", "alias": "live" }], "step": "cutover" })).await;
    assert_eq!((cut["indices"][0]["alias"].clone(), cut["indices"][0]["taken_from_other_indices"].clone()), (json!("live"), json!(["tenant-idx"])), "{cut}");
    let (_, a) = e.shop("GET", "/_alias/live", None).await;
    assert_eq!(index_names(&a), ["live-v1"], "{a}");
    let (_, n) = e.shop("GET", "/live/_count", None).await;
    assert_eq!(n["count"], 4, "{n}");
}

/// A/B tests on a search application (relevance-experiments.md): each visitor stays in one
/// variant and the weights hold over many visitors; the answer names the variant in its headers;
/// clicks and `roll_conversion` events count once per search, per variant, for the visitor who
/// searched; and a browser key posts events only with `limits.events`, about what it reaches,
/// counted for its own visitor and never stored.
#[tokio::test]
async fn search_application_experiments() {
    use reqwest::Method;
    let e = env().await;
    let c = e.post("/v1/search/clusters", json!({"name": "ab"})).await;
    let (user, pw) = creds(&c);
    // A `null` body sends none.
    let es = async |m: Method, p: &str, b: Value| {
        let (s, v) = e.es(&user, &pw, m, p, (!b.is_null()).then_some(b)).await;
        assert!(s < 300, "{p}: {s} {v}");
        v
    };
    es(Method::PUT, "/products", json!({"mappings": {"properties": {"title": {"type": "text"}}}})).await;
    es(Method::PUT, "/products/_doc/1?refresh=true", json!({"title": "red shoes"})).await;
    es(Method::PUT, "/products/_settings", json!({"index.roll.analytics.enabled": true})).await;
    let app = json!({
        "indices": ["products"],
        "template": {"script": {"source": {"query": {"match": {"title": "{{query}}"}}}, "params": {"query": ""}}},
        "experiments": [{"id": "ranking", "allow_user_header": true, "variants": [
            {"name": "control", "weight": 70},
            {"name": "phrase", "weight": 30, "template": {"script": {"source": {"query": {"match_phrase": {"title": "{{query}}"}}}}}},
        ]}],
    });
    es(Method::PUT, "/_application/search_application/shop", app).await;
    // A running experiment's arms can't change.
    let mut changed = json!({"indices": ["products"], "experiments": [{"id": "ranking", "allow_user_header": true, "variants": [{"name": "control", "weight": 50}, {"name": "phrase", "weight": 50}]}]});
    let (s, v) = e.es(&user, &pw, Method::PUT, "/_application/search_application/shop", Some(changed.take())).await;
    assert!(s == 400 && v.to_string().contains("is running"), "{s} {v}");
    es(Method::PUT, "/_application/analytics/web", Value::Null).await;

    let search = async |auth: &str, visitor: &str| {
        let r = e.http.post(format!("{}/_application/search_application/shop/_search", e.es)).header("authorization", auth).header("x-roll-user", visitor).json(&json!({"params": {"query": "shoes"}})).send().await.unwrap();
        assert_eq!(r.status().as_u16(), 200);
        assert_eq!(r.headers().get("x-roll-experiment").and_then(|h| h.to_str().ok()), Some("ranking"));
        r.headers().get("x-roll-variant").and_then(|h| h.to_str().ok()).unwrap().to_string()
    };
    let event = async |auth: &str, visitor: &str, kind: &str, extra: Value| {
        let mut body = json!({"session": {"id": "s"}, "user": {"id": "u"}, "search": {"query": "Shoes", "search_application": "shop"}, "document": {"index": "products", "id": "1"}});
        if let (Some(b), Some(x)) = (body.as_object_mut(), extra.as_object()) {
            b.extend(x.clone());
        }
        let r = e.http.post(format!("{}/_application/analytics/web/event/{kind}", e.es)).header("authorization", auth).header("x-roll-user", visitor).json(&body).send().await.unwrap();
        r.status().as_u16()
    };
    use base64::Engine;
    let owner = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pw}")));
    // Stable per visitor; the weights hold over 300 visitors.
    let mut arms: std::collections::HashMap<String, String> = Default::default();
    for i in 0..300 {
        arms.insert(format!("v{i}"), search(&owner, &format!("v{i}")).await);
    }
    assert_eq!(search(&owner, "v7").await, arms["v7"], "the same visitor, the same variant");
    let control = arms.values().filter(|v| *v == "control").count();
    assert!((180..=240).contains(&control), "{control} of 300 in a 70% arm");
    // Clicks and conversions: once per search, for its visitor.
    let clicked: Vec<String> = (0..40).map(|i| format!("v{i}")).collect();
    for v in &clicked {
        assert_eq!(event(&owner, v, "search_click", json!({})).await, 202);
        assert_eq!(event(&owner, v, "search_click", json!({})).await, 202, "a second click on the same search");
    }
    for v in &clicked[..10] {
        assert_eq!(event(&owner, v, "roll_conversion", json!({"value": 12.5, "currency": "EUR"})).await, 202);
    }
    assert_eq!(event(&owner, "never-searched", "roll_conversion", json!({"value": 99})).await, 202);

    // A browser key of the application: events only with limits.events, about what it reaches.
    let page = e.post("/v1/search/clusters/ab/browser-keys", json!({"name": "page", "application": "shop"})).await;
    let without = format!("ApiKey {}", page["api_key"].as_str().unwrap());
    // Without it the event API needs a cluster privilege the key hasn't got.
    assert_eq!(event(&without, "v40", "search_click", json!({})).await, 403);
    let page = e.post("/v1/search/clusters/ab/browser-keys", json!({"name": "events", "application": "shop", "limits": {"events": true}})).await;
    let key = format!("ApiKey {}", page["api_key"].as_str().unwrap());
    assert_eq!(event(&key, "v40", "search_click", json!({"document": {"index": "secrets", "id": "1"}})).await, 400, "a document it doesn't reach");
    assert_eq!(event(&key, "nobody", "search_click", json!({})).await, 202, "accepted, but no search of that visitor to count");
    assert_eq!(event(&key, "v40", "search_click", json!({})).await, 202);
    let count = async || {
        es(Method::POST, "/behavioral_analytics-events-web/_refresh", Value::Null).await;
        es(Method::POST, "/behavioral_analytics-events-web/_count", json!({})).await["count"].clone()
    };
    let stored = count().await;

    let mut expect: std::collections::BTreeMap<&str, [u64; 3]> = Default::default();
    for (v, arm) in &arms {
        let x = expect.entry(arm.as_str()).or_default();
        x[0] += 1;
        let n: u32 = v[1..].parse().unwrap();
        x[1] += u64::from(n < 41);
        x[2] += u64::from(n < 10);
    }
    let check = |a: &Value| {
        let ex = &a["experiments"][0];
        assert_eq!((ex["application"].as_str(), ex["experiment"].as_str(), ex["baseline"].as_str()), (Some("shop"), Some("ranking"), Some("control")), "{a}");
        for v in ex["variants"].as_array().unwrap() {
            let want = expect[v["name"].as_str().unwrap()];
            assert_eq!([v["searches"].as_u64().unwrap(), v["clicks"].as_u64().unwrap(), v["conversions"].as_u64().unwrap()], want, "{v}");
            if v["name"] == "phrase" {
                assert!(["significant", "not_yet_significant", "not_enough_data"].contains(&v["vs_baseline"]["ctr"]["state"].as_str().unwrap()), "{v}");
            }
        }
        let value: f64 = ex["variants"].as_array().unwrap().iter().map(|v| v["value"].as_f64().unwrap()).sum();
        assert_eq!(value, 125.0, "{a}");
        // Every search found the shoes; each variant's searches were timed.
        for v in ex["variants"].as_array().unwrap() {
            assert!(v["no_hit_rate"] == json!(0.0) && v["p95_latency_ms"].as_u64().is_some(), "{v}");
        }
        // The index's own analytics count every conversion (the one without a search too).
        let idx = &a["totals"];
        assert_eq!((idx["conversions"].as_u64(), idx["value"].as_f64()), (Some(11), Some(224.0)), "{a}");
    };
    check(&e.get("/v1/search/clusters/ab/analytics").await);
    e.control.sample().await.unwrap();
    check(&e.get("/v1/search/clusters/ab/analytics").await);
    // The browser key's events weren't stored with the owner's.
    assert_eq!(count().await, stored);

    // Promoting the phrase variant: the application takes its template, the experiment ends, and
    // searches get no variant any more. Once only, and never by a browser key.
    let promote = "/_application/search_application/shop/_roll/experiments/ranking/_promote";
    let r = e.http.post(format!("{}{promote}", e.es)).header("authorization", &key).json(&json!({"variant": "phrase"})).send().await.unwrap();
    assert!(matches!(r.status().as_u16(), 400 | 403), "{}", r.status());
    let done = es(Method::POST, promote, json!({"variant": "phrase"})).await;
    assert_eq!((done["variant"].as_str(), done["ended_at"].is_i64()), (Some("phrase"), true), "{done}");
    let (s, _) = e.es(&user, &pw, Method::POST, promote, Some(json!({"variant": "phrase"}))).await;
    assert_eq!(s, 409);
    let app = es(Method::GET, "/_application/search_application/shop", Value::Null).await;
    assert!(app["template"]["script"]["source"].to_string().contains("match_phrase"), "{app}");
    assert_eq!(app["experiments"][0]["promoted"]["variant"], "phrase", "{app}");
    let r = e.http.post(format!("{}/_application/search_application/shop/_search", e.es)).header("authorization", &owner).header("x-roll-user", "v1").json(&json!({"params": {"query": "shoes"}})).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert!(r.headers().get("x-roll-variant").is_none());
}

/// `POST …/esql`, read-only ES|QL for a grant limited to `tenant-a-*`: it reads its indices, and
/// every other index a query reads is refused, whether `FROM` names it, a `LOOKUP JOIN` or an
/// `ENRICH` policy reads it; a field of an async or stored query is refused too.
#[tokio::test]
async fn esql_reads_only_the_indices_the_grant_reaches() {
    use reqwest::Method;
    let e = env().await;
    let c = e.post("/v1/search/clusters", json!({"name": "esql"})).await;
    let (owner, pw) = creds(&c);
    for (m, path, body) in [
        (Method::PUT, "/tenant-a-1/_doc/1?refresh=true", json!({"t": "x", "n": 1})),
        (Method::PUT, "/tenant-b/_doc/1?refresh=true", json!({"t": "x", "secret": "s-of-b"})),
        (Method::PUT, "/tenant-b-lookup", json!({"settings": {"index.mode": "lookup"}, "mappings": {"properties": {"t": {"type": "keyword"}, "secret": {"type": "keyword"}}}})),
        (Method::PUT, "/tenant-b-lookup/_doc/1?refresh=true", json!({"t": "x", "secret": "s-of-b"})),
        (Method::PUT, "/_enrich/policy/p", json!({"match": {"indices": "tenant-b", "match_field": "t", "enrich_fields": ["secret"]}})),
        (Method::POST, "/_enrich/policy/p/_execute", Value::Null),
        // A view over the grant's own index that enriches from tenant-b's table.
        (Method::PUT, "/_query/view/v", json!({"query": "FROM tenant-a-1 | ENRICH p ON t"})),
    ] {
        let (s, v) = e.es(&owner, &pw, m.clone(), path, Some(body).filter(|b| !b.is_null())).await;
        assert!(s < 300, "{m} {path}: {s} {v}");
    }
    let rules = json!([{"product": "search", "resources": [{"id": c["id"], "index": "tenant-a-*"}], "actions": {"read": "allow"}}]).to_string();
    let esql = |body: Value| {
        let (e, rules) = (&e, rules.clone());
        async move {
            let r = e.http.post(format!("{}/v1/search/clusters/esql/esql", e.api)).header("x-test-grant", rules).header("x-test-index-scope", "tenant-a-*").json(&body).send().await.unwrap();
            let s = r.status().as_u16();
            let t = r.text().await.unwrap();
            (s, serde_json::from_str::<Value>(&t).unwrap_or(Value::String(t)))
        }
    };
    let (s, v) = esql(json!({"query": "FROM tenant-a-* | KEEP n"})).await;
    assert_eq!((s, &v["values"]), (200, &json!([[1]])), "{v}");
    // A pattern resolved as the query runs reaches only the grant's indices (`METADATA _index`
    // says which).
    let (s, v) = esql(json!({"query": "FROM tenant-* METADATA _index | KEEP _index"})).await;
    assert_eq!((s, &v["values"]), (200, &json!([["tenant-a-1"]])), "{v}");
    for query in ["FROM tenant-b", "FROM tenant-a-1, tenant-b", "FROM tenant-a-1 | LOOKUP JOIN tenant-b-lookup ON t", "FROM tenant-a-1 | ENRICH p ON t", "FROM v", "FROM far:tenant-a-1", "FROM *:*"] {
        let (s, v) = esql(json!({"query": query})).await;
        assert!((s == 400 || s == 403) && !v.to_string().contains("s-of-b"), "{query}: {s} {v}");
    }
    let (s, v) = esql(json!({"query": "FROM tenant-a-*", "keep_on_completion": true})).await;
    assert_eq!(s, 400, "{v}");
    // An index's selector (`::failures`) is local, never taken for a remote cluster.
    let (_, v) = esql(json!({"query": "FROM \"tenant-a-1::failures\""})).await;
    assert!(!v.to_string().contains("remote clusters"), "{v}");
    // The index form reads as the path's index only, whatever the query names.
    let on_index = |index: &str, query: &str| {
        let (e, rules, body, index) = (&e, rules.clone(), json!({"query": query}), index.to_string());
        async move {
            let r = e.http.post(format!("{}/v1/search/clusters/esql/indices/{index}/esql", e.api)).header("x-test-grant", rules).json(&body).send().await.unwrap();
            let s = r.status().as_u16();
            (s, r.text().await.unwrap())
        }
    };
    let (s, v) = on_index("tenant-a-1", "FROM tenant-a-1 | KEEP n").await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = on_index("tenant-a-1", "FROM tenant-b").await;
    assert!((s == 400 || s == 403) && !v.contains("s-of-b"), "{s} {v}");
    // The path's exclusion holds too.
    let (s, v) = on_index("tenant-*,-tenant-b", "FROM tenant-b").await;
    assert!((s == 400 || s == 403) && !v.contains("s-of-b"), "an excluded index: {s} {v}");

    // A filtered alias over a shared index, and a policy over an index of the grant's.
    for (m, path, body) in [
        (Method::PUT, "/shared", json!({"mappings": {"properties": {"tenant": {"type": "keyword"}, "secret": {"type": "keyword"}}}})),
        (Method::PUT, "/shared/_doc/1?refresh=true", json!({"tenant": "a"})),
        (Method::PUT, "/shared/_doc/2?refresh=true", json!({"tenant": "b", "secret": "s-of-b"})),
        // `pub-all` (unfiltered) and `sh-a` are aliases the grant doesn't reach.
        (Method::POST, "/_aliases", json!({"actions": [
            {"add": {"index": "shared", "alias": "pub-a", "filter": {"term": {"tenant": "a"}}}},
            {"add": {"index": "shared", "alias": "pub-all"}},
            {"add": {"index": "shared", "alias": "sh-a", "filter": {"term": {"tenant": "a"}}}},
        ]})),
        (Method::PUT, "/tenant-a-2/_doc/1?refresh=true", json!({"t": "x", "label": "lab-a"})),
        (Method::PUT, "/_enrich/policy/pa", json!({"match": {"indices": "tenant-a-2", "match_field": "t", "enrich_fields": ["label"]}})),
        (Method::POST, "/_enrich/policy/pa/_execute", Value::Null),
    ] {
        let (s, v) = e.es(&owner, &pw, m.clone(), path, Some(body).filter(|b| !b.is_null())).await;
        assert!(s < 300, "{m} {path}: {s} {v}");
    }
    // An `ENRICH` whose table the grant reaches runs.
    let (s, v) = esql(json!({"query": "FROM tenant-a-1 | ENRICH pa ON t | KEEP label"})).await;
    assert_eq!((s, &v["values"]), (200, &json!([["lab-a"]])), "{v}");
    // A grant on the alias reads the rows its filter lets through, by the alias or not at all:
    // never the index behind it (a path's exclusion doesn't make it one).
    let alias_rules = json!([{"product": "search", "resources": [{"id": c["id"], "index": "pub-a"}], "actions": {"read": "allow"}}]).to_string();
    let (s, v) = {
        let r = e.http.post(format!("{}/v1/search/clusters/esql/esql", e.api)).header("x-test-grant", alias_rules.clone()).header("x-test-index-scope", "pub-a").json(&json!({"query": "FROM pub-a METADATA _source | KEEP tenant, _source"})).send().await.unwrap();
        (r.status().as_u16(), r.text().await.unwrap())
    };
    assert!(s == 200 && v.contains("\"a\"") && !v.contains("s-of-b") && !v.contains("\"b\""), "{s} {v}");
    // A wildcard beside the alias (which matches `shared` itself, the unfiltered `pub-all` and
    // view `v`, which the grant can't use), or the alias with a selector, reads the alias's rows
    // and no others.
    for query in ["FROM pub-a, * | KEEP tenant", "FROM pub-a, sh* | KEEP tenant", "FROM \"pub-a::data\" | KEEP tenant"] {
        let r = e.http.post(format!("{}/v1/search/clusters/esql/esql", e.api)).header("x-test-grant", alias_rules.clone()).header("x-test-index-scope", "pub-a").json(&json!({"query": query})).send().await.unwrap();
        let (s, v) = (r.status().as_u16(), r.text().await.unwrap());
        let v: Value = serde_json::from_str(&v).unwrap_or(Value::String(v));
        assert_eq!((s, &v["values"]), (200, &json!([["a"]])), "{query}: {v}");
    }
    // SQL reads as its client too: the owner's wildcard over `shared` and its filtered `sh-a`
    // counts every row.
    let (s, v) = e.es(&owner, &pw, Method::POST, "/_sql?format=json", Some(json!({"query": "SELECT COUNT(*) FROM \"sh*\""}))).await;
    assert_eq!((s, &v["rows"]), (200, &json!([[2]])), "{v}");
    // A data stream's failure store reaches only its failure indices: `logsx::failures` (or its
    // unfiltered alias's) beside a filtered alias over `logsx` doesn't read the data the alias
    // filters out.
    for (m, path, body) in [
        (Method::PUT, "/_index_template/logsx", json!({"index_patterns": ["logsx*"], "data_stream": {}, "template": {"data_stream_options": {"failure_store": {"enabled": true}}}})),
        (Method::POST, "/logsx/_doc?refresh=true", json!({"@timestamp": "2026-01-01T00:00:00Z", "tenant": "a"})),
        (Method::POST, "/logsx/_doc?refresh=true", json!({"@timestamp": "2026-01-01T00:00:00Z", "tenant": "b"})),
        (Method::POST, "/_aliases", json!({"actions": [{"add": {"index": "logsx", "alias": "logsx-a", "filter": {"term": {"tenant": "a"}}}}, {"add": {"index": "logsx", "alias": "logsx-all"}}]})),
        (Method::PUT, "/_security/role/fsr", json!({"indices": [{"names": ["logsx-a"], "privileges": ["read"]}, {"names": ["logsx", "logsx-all"], "privileges": ["read_failure_store"]}]})),
        (Method::PUT, "/_security/user/fs", json!({"password": "fs-pass-1", "roles": ["fsr"]})),
    ] {
        let (s, v) = e.es(&owner, &pw, m.clone(), path, Some(body)).await;
        assert!(s < 300, "{m} {path}: {s} {v}");
    }
    for path in ["/logsx-a,logsx::failures/_search", "/logsx-a,logsx-all::failures/_search"] {
        let (s, v) = e.es("fs@esql", "fs-pass-1", Method::GET, path, None).await;
        assert_eq!((s, &v["hits"]["total"]["value"]), (200, &json!(1)), "{path}: {v}");
        assert_eq!(v["hits"]["hits"][0]["_source"]["tenant"], "a", "{path}: {v}");
    }
    for (index, query) in [("pub-a,-zz", "FROM shared METADATA _source"), ("pub-a", "FROM shared"), ("pub-a,-zz", "FROM pub-a METADATA _source")] {
        let r = e.http.post(format!("{}/v1/search/clusters/esql/indices/{index}/esql", e.api)).header("x-test-grant", alias_rules.clone()).json(&json!({"query": query})).send().await.unwrap();
        let (s, v) = (r.status().as_u16(), r.text().await.unwrap());
        assert!(!v.contains("s-of-b"), "{index} {query}: {s} {v}");
    }
}

/// OpenSearch's semantic search guide on an opensearch-flavor cluster (docs/search/
/// opensearch-neural.md), against a fake OpenAI: a connector, a model registered and deployed on
/// it, `_predict`, an ingest pipeline's `text_embedding` into a `knn_vector` field, and `neural`
/// inside `hybrid` through a search pipeline whose `neural_query_enricher` names the model. The
/// provider gets the body OpenSearch 3.9 sends, byte for byte; the connector's key is in no
/// answer, and a branch doesn't call out with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn opensearch_semantic_search_follows_the_guide() {
    use reqwest::Method;
    let sent: Arc<std::sync::Mutex<Vec<(String, String)>>> = Arc::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let log = sent.clone();
    // A vector per text: which of "cat" and "dog" it names.
    let router = axum::Router::new().fallback(move |headers: axum::http::HeaderMap, body: String| {
        let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
        log.lock().unwrap().push((auth, body.clone()));
        let inputs: Vec<String> = serde_json::from_str::<Value>(&body).ok().and_then(|v| v["input"].as_array().cloned()).unwrap_or_default().iter().map(|t| t.as_str().unwrap_or_default().to_string()).collect();
        let data: Vec<Value> = inputs.iter().enumerate().map(|(i, t)| json!({"index": i, "embedding": [if t.contains("cat") { 1.0 } else { 0.1 }, if t.contains("dog") { 1.0 } else { 0.1 }, 0.5]})).collect();
        async move { axum::Json(json!({"object": "list", "data": data})) }
    });
    tokio::spawn(async move { axum::serve(listener, router).await });
    let e = env_with(|c| {
        c.sealer = search_control::Sealer::from_secret("0123456789abcdef0123456789abcdef-neural");
        c.unsealed_secrets = false;
        c.node_settings.push((search_control::INFERENCE_ALLOW_PRIVATE.into(), "true".into()));
    })
    .await;
    let c = e.post("/v1/search/clusters", json!({"name": "neural-os", "flavor": "opensearch"})).await;
    let (u, p) = creds(&c);
    let ok = |(s, v): (u16, Value)| {
        assert_eq!(s, 200, "{v}");
        v
    };
    let connector = json!({
        "name": "OpenAI embedding",
        "description": "guide",
        "version": 1,
        "protocol": "http",
        "parameters": {"model": "text-embedding-3-small"},
        "credential": {"openAI_key": "sk-guide-1"},
        "actions": [{
            "action_type": "predict",
            "method": "POST",
            "url": format!("http://127.0.0.1:{port}/v1/embeddings"),
            "headers": {"Authorization": "Bearer ${credential.openAI_key}"},
            "request_body": "{ \"input\": ${parameters.input}, \"model\": \"${parameters.model}\" }",
            "pre_process_function": "connector.pre_process.openai.embedding",
            "post_process_function": "connector.post_process.openai.embedding"
        }]
    });
    let cid = ok(e.es(&u, &p, Method::POST, "/_plugins/_ml/connectors/_create", Some(connector)).await)["connector_id"].as_str().unwrap().to_string();
    let shown = ok(e.es(&u, &p, Method::GET, &format!("/_plugins/_ml/connectors/{cid}"), None).await);
    assert_eq!((shown["version"].clone(), shown["actions"][0]["action_type"].clone(), shown.get("credential")), (json!("1"), json!("PREDICT"), None), "{shown}");
    let listed = ok(e.es(&u, &p, Method::POST, "/_plugins/_ml/connectors/_search", Some(json!({"query": {"match_all": {}}}))).await);
    assert_eq!(listed["hits"]["hits"][0]["_index"], ".plugins-ml-connector", "{listed}");
    let gid = ok(e.es(&u, &p, Method::POST, "/_plugins/_ml/model_groups/_register", Some(json!({"name": "remote_group", "description": "g"}))).await)["model_group_id"].as_str().unwrap().to_string();
    let reg = ok(e.es(&u, &p, Method::POST, "/_plugins/_ml/models/_register?deploy=true", Some(json!({"name": "openai embedding", "function_name": "remote", "model_group_id": gid, "connector_id": cid}))).await);
    let mid = reg["model_id"].as_str().unwrap().to_string();
    let task = ok(e.es(&u, &p, Method::GET, &format!("/_plugins/_ml/tasks/{}", reg["task_id"].as_str().unwrap()), None).await);
    assert_eq!((task["state"].clone(), task["task_type"].clone(), task["function_name"].clone()), (json!("COMPLETED"), json!("REGISTER_MODEL"), json!("REMOTE")), "{task}");
    let model = ok(e.es(&u, &p, Method::GET, &format!("/_plugins/_ml/models/{mid}"), None).await);
    assert_eq!((model["model_state"].clone(), model["model_version"].clone(), model["algorithm"].clone()), (json!("DEPLOYED"), json!("1"), json!("REMOTE")), "{model}");
    let (s, v) = e.es(&u, &p, Method::DELETE, &format!("/_plugins/_ml/connectors/{cid}"), None).await;
    assert_eq!(s, 409, "a connector a model uses: {v}");

    let out = ok(e.es(&u, &p, Method::POST, &format!("/_plugins/_ml/models/{mid}/_predict"), Some(json!({"parameters": {"input": ["hello world", "second"]}}))).await);
    let tensors = &out["inference_results"][0]["output"];
    assert_eq!((tensors[0]["name"].clone(), tensors[0]["shape"].clone(), tensors[1]["data"][0].clone()), (json!("sentence_embedding"), json!([3]), json!(0.1)), "{out}");
    let first = sent.lock().unwrap()[0].clone();
    assert_eq!(first, ("Bearer sk-guide-1".to_string(), "{ \"input\": [\"hello world\",\"second\"], \"model\": \"text-embedding-3-small\" }".to_string()), "OpenSearch's body");

    ok(e.es(&u, &p, Method::PUT, "/_ingest/pipeline/nlp", Some(json!({"processors": [{"text_embedding": {"model_id": mid, "field_map": {"text": "text_vec"}}}]}))).await);
    let index = json!({
        "settings": {"index.knn": true, "default_pipeline": "nlp"},
        "mappings": {"properties": {"text": {"type": "text"}, "text_vec": {"type": "knn_vector", "dimension": 3, "method": {"name": "hnsw", "space_type": "cosinesimil", "engine": "lucene"}}}}
    });
    ok(e.es(&u, &p, Method::PUT, "/docs", Some(index)).await);
    for (id, text) in [("1", "a cat sleeps"), ("2", "a dog barks"), ("3", "the weather")] {
        let (s, v) = e.es(&u, &p, Method::PUT, &format!("/docs/_doc/{id}?refresh=true"), Some(json!({"text": text}))).await;
        assert_eq!(s, 201, "{v}");
    }
    let doc = ok(e.es(&u, &p, Method::GET, "/docs/_doc/2", None).await);
    assert_eq!(doc["_source"]["text_vec"], json!([0.1, 1.0, 0.5]), "{doc}");
    let pipeline = json!({
        "request_processors": [{"neural_query_enricher": {"default_model_id": mid}}],
        "phase_results_processors": [{"normalization-processor": {"normalization": {"technique": "min_max"}, "combination": {"technique": "arithmetic_mean", "parameters": {"weights": [0.3, 0.7]}}}}]
    });
    ok(e.es(&u, &p, Method::PUT, "/_search/pipeline/hybrid", Some(pipeline)).await);
    let search = json!({"_source": {"excludes": ["text_vec"]}, "query": {"hybrid": {"queries": [{"match": {"text": "sleeps"}}, {"neural": {"text_vec": {"query_text": "cat", "k": 3}}}]}}});
    let r = ok(e.es(&u, &p, Method::POST, "/docs/_search?search_pipeline=hybrid", Some(search.clone())).await);
    assert_eq!(r["hits"]["hits"][0]["_id"], "1", "{r}");
    let (s, v) = e.es(&u, &p, Method::POST, "/docs/_search", Some(json!({"query": {"neural": {"text_vec": {"query_text": "cat"}}}}))).await;
    assert!(s == 400 && v.to_string().contains("Invalid neural query: model_id must be provided."), "{s} {v}");
    let r = ok(e.es(&u, &p, Method::POST, "/docs/_search", Some(json!({"query": {"neural": {"text_vec": {"query_text": "a dog", "model_id": mid, "k": 1}}}}))).await);
    assert_eq!(r["hits"]["hits"][0]["_id"], "2", "{r}");
    for v in [&shown, &listed, &model, &reg] {
        assert!(!v.to_string().contains("sk-guide-1"), "{v}");
    }

    // A branch has the connector without its key: its model refuses before calling out.
    let calls = sent.lock().unwrap().len();
    let b = e.post(&format!("/v1/search/clusters/{}/branches", c["id"].as_str().unwrap()), json!({"name": "neural-os-dev"})).await;
    let (bu, bp) = creds(&b);
    let (s, v) = e.es(&bu, &bp, Method::POST, &format!("/_plugins/_ml/models/{mid}/_predict"), Some(json!({"parameters": {"input": ["x"]}}))).await;
    assert!(s == 400 && v.to_string().contains("doesn't have the parent's connector credentials"), "{s} {v}");
    assert_eq!(sent.lock().unwrap().len(), calls, "the branch called out with the parent's key");
}

/// `…/indices/{index}/update_by_query` re-embeds an index's own documents: a `semantic_text`
/// field (fed by `copy_to`) added after the documents is filled by indexing each again in place,
/// in the background (202 and a task the tasks route follows), and a semantic query then finds
/// them. The body takes only `_update_by_query`'s fields.
#[tokio::test]
async fn update_by_query_re_embeds_an_indexs_documents() {
    use reqwest::Method;
    use std::sync::atomic::{AtomicUsize, Ordering};
    // An OpenAI-style embeddings endpoint on loopback: one 3-dimensional vector per input.
    let inputs = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = inputs.clone();
    let router = axum::Router::new().route(
        "/v1/embeddings",
        axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
            let n = match &body["input"] {
                Value::Array(a) => a.len(),
                _ => 1,
            };
            seen.fetch_add(n, Ordering::SeqCst);
            let data: Vec<Value> = (0..n).map(|i| json!({"object": "embedding", "index": i, "embedding": [1.0, 0.5, 0.25]})).collect();
            async move { axum::Json(json!({"object": "list", "data": data, "model": "emb", "usage": {"prompt_tokens": n, "total_tokens": n}})) }
        }),
    );
    tokio::spawn(async move { axum::serve(listener, router).await });
    let e = env_with(|c| {
        c.node_settings.push((search_control::INFERENCE_ALLOW_PRIVATE.into(), "true".into()));
        c.node_settings.push(("xpack.inference.skip_validate_and_start".into(), "true".into()));
    })
    .await;
    let c = e.post("/v1/search/clusters", json!({"name": "embeds"})).await;
    let (u, p) = creds(&c);
    let id = c["id"].as_str().unwrap().to_string();
    let endpoint = json!({"service": "openai", "service_settings": {"api_key": "sk-1", "model_id": "emb", "dimensions": 3, "url": format!("http://127.0.0.1:{port}/v1/embeddings")}});
    assert_eq!(e.es(&u, &p, Method::PUT, "/_inference/text_embedding/emb", Some(endpoint)).await.0, 200);
    assert_eq!(e.es(&u, &p, Method::PUT, "/docs", Some(json!({"mappings": {"properties": {"title": {"type": "text"}}}}))).await.0, 200);
    for (i, t) in ["red sofa", "blue chair", "green lamp"].iter().enumerate() {
        assert_eq!(e.es(&u, &p, Method::PUT, &format!("/docs/_doc/{i}?refresh=true"), Some(json!({"title": t}))).await.0, 201);
    }
    let mapping = json!({"properties": {"title": {"type": "text", "copy_to": ["body"]}, "body": {"type": "semantic_text", "inference_id": "emb"}}});
    let (s, v) = e.es(&u, &p, Method::PUT, "/docs/_mapping", Some(mapping)).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(inputs.load(Ordering::SeqCst), 0, "nothing embedded yet");

    let base = format!("/v1/search/clusters/{id}/indices/docs/update_by_query");
    let (s, v) = e.call(Method::POST, &base, Some(json!({"size": 1}))).await;
    assert!(s == 400 && v.to_string().contains("no field [size]"), "{s} {v}");
    assert_eq!(e.call(Method::POST, &format!("/v1/search/clusters/{id}/indices/doc*/update_by_query"), None).await.0, 400, "one index by its name");
    let (s, v) = e.call(Method::POST, &format!("{base}?wait_for_completion=false&refresh=true"), Some(json!({"slices": 1}))).await;
    assert_eq!(s, 202, "{v}");
    let task = v["task"].as_str().unwrap_or_else(|| panic!("{v}")).to_string();
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    let done = loop {
        let (s, v) = e.call(Method::GET, &format!("/v1/search/clusters/{id}/tasks/{task}"), None).await;
        assert_eq!(s, 200, "{v}");
        if v["completed"] == true {
            break v;
        }
        assert!(std::time::Instant::now() < deadline, "the task didn't finish: {v}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!((&done["response"]["updated"], &done["response"]["failures"]), (&json!(3), &json!([])), "{done}");
    assert_eq!(inputs.load(Ordering::SeqCst), 3, "each document embedded once");
    let (s, v) = e.es(&u, &p, Method::POST, "/docs/_search", Some(json!({"query": {"semantic": {"field": "body", "query": "a seat"}}}))).await;
    assert_eq!((s, &v["hits"]["total"]["value"]), (200, &json!(3)), "{v}");
}

/// Offline evaluation (`…/indices/{index}/evaluate`): configurations and an application's variants
/// scored with the cluster's `_rank_eval` against judged queries.
#[tokio::test]
async fn evaluate_scores_configurations_on_judged_queries() {
    let e = env().await;

    // `…/indices/{index}/evaluate` scores two configurations against judged queries with the
    // cluster's `_rank_eval` and compares them query by query; a configuration the cluster refuses
    // answers the cluster's error, and the body takes only its own fields.
    {
        use reqwest::Method;
        let c = e.post("/v1/search/clusters", json!({"name": "judged"})).await;
        let (u, p) = creds(&c);
        let id = c["id"].as_str().unwrap().to_string();
        // The title says one thing, the description another: matching on the description finds
        // what the judgments call relevant.
        for (i, (title, desc)) in [("sofa", "a red couch"), ("couch", "a blue chair"), ("lamp", "a green light")].iter().enumerate() {
            assert_eq!(e.es(&u, &p, Method::PUT, &format!("/goods/_doc/{i}?refresh=true"), Some(json!({"title": title, "desc": desc}))).await.0, 201);
        }
        let judgments = json!([
            {"query": "couch", "ratings": [{"_id": "0", "rating": 3}, {"_id": "1", "rating": 0}]},
            {"query": "lamp", "ratings": [{"_id": "2", "rating": 3}]},
        ]);
        let configs = json!([
            {"name": "title", "request": {"query": {"match": {"title": "{{query}}"}}}},
            {"name": "desc", "request": {"query": {"match": {"desc": "{{query}}"}}}},
        ]);
        let path = format!("/v1/search/clusters/{id}/indices/goods/evaluate");
        let (s, v) = e.call(Method::POST, &path, Some(json!({"judgments": judgments, "configurations": configs}))).await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(v["metric"], json!({"dcg": {"k": 10, "normalize": true}}));
        let cmp = &v["comparison"];
        assert_eq!((&cmp["baseline"], &cmp["candidate"]), (&json!("title"), &json!("desc")), "{v}");
        // "couch": the title finds the chair (rated 0), the description the sofa (rated 3);
        // "lamp": the title finds it, the description doesn't.
        assert_eq!(cmp["better_queries"][0]["query"], "couch", "{v}");
        assert_eq!(cmp["worse_queries"][0]["query"], "lamp", "{v}");
        assert_eq!((cmp["better"].as_u64(), cmp["worse"].as_u64()), (Some(1), Some(1)), "{v}");
        assert_eq!(v["configurations"][0]["queries"][1]["score"], 1.0, "{v}");

        let (s, v) = e.call(Method::POST, &path, Some(json!({"judgments": judgments, "configurations": [{"name": "x", "request": {"query": {"nope": {}}}}]}))).await;
        assert_eq!(s, 400, "the cluster's own refusal: {v}");
        let (s, v) = e.call(Method::POST, &path, Some(json!({"judgments": judgments, "configurations": configs, "size": 3}))).await;
        assert!(s == 400 && v.to_string().contains("no field [size]"), "{s} {v}");
        // Kept as a list (an index of the cluster), the same judgments score the same by name.
        let list = format!("/v1/search/clusters/{id}/judgments/couches");
        let (s, v) = e.call(Method::PUT, &list, Some(json!({"judgments": judgments}))).await;
        assert_eq!((s, &v["index"], &v["ratings"]), (200, &json!("roll-judgments-couches"), &json!(3)), "{v}");
        let (s, v) = e.call(Method::GET, &list, None).await;
        assert_eq!((s, &v["judgments"][0]["query"], &v["meta"]["source"]), (200, &json!("couch"), &json!("manual")), "{v}");
        let (s, by_name) = e.call(Method::POST, &path, Some(json!({"judgments_list": "couches", "configurations": configs}))).await;
        assert_eq!((s, &by_name["comparison"]["better"], &by_name["judgments_list"]), (200, &json!(1), &json!("couches")), "{by_name}");
        // A token limited to the evaluated index doesn't read the list's.
        let goods_only = json!([{"product": "search", "resources": [{"id": id, "index": "goods"}], "actions": {"read": "allow"}}]).to_string();
        let r = e.http.post(format!("{}{path}", e.api)).header("x-test-grant", &goods_only).json(&json!({"judgments_list": "couches", "configurations": configs})).send().await.unwrap();
        assert_eq!(r.status().as_u16(), 403, "{}", r.text().await.unwrap_or_default());
        let r = e.http.post(format!("{}{path}", e.api)).header("x-test-grant", &goods_only).json(&json!({"judgments": judgments, "configurations": configs})).send().await.unwrap();
        assert_eq!(r.status().as_u16(), 200, "inline judgments need only the index: {}", r.text().await.unwrap_or_default());
        // An index that merely has a list's name is never replaced or read as one.
        assert_eq!(e.es(&u, &p, Method::PUT, "/roll-judgments-mine", Some(json!({}))).await.0, 200);
        let (s, v) = e.call(Method::PUT, &format!("/v1/search/clusters/{id}/judgments/mine"), Some(json!({"judgments": judgments}))).await;
        assert_eq!(s, 409, "{v}");
        let (s, v) = e.call(Method::GET, &format!("/v1/search/clusters/{id}/judgments"), None).await;
        assert_eq!((s, v["lists"].as_array().map(Vec::len)), (200, Some(1)), "{v}");
        // A grant limited to some lists sees only those.
        for (reach, lists) in [("roll-judgments-couch*", 1), ("roll-judgments-sofa*,goods", 0)] {
            let grant = json!([{"product": "search", "resources": [{"id": id, "index": reach}], "actions": {"read": "allow"}}]).to_string();
            let r = e.http.get(format!("{}/v1/search/clusters/{id}/judgments", e.api)).header("x-test-grant", &grant).header("x-test-index-scope", reach).send().await.unwrap();
            let v: Value = r.json().await.unwrap();
            assert_eq!(v["lists"].as_array().map(Vec::len), Some(lists), "{reach}: {v}");
        }
        assert_eq!(e.call(Method::DELETE, &list, None).await.0, 200);
        assert_eq!(e.call(Method::POST, &path, Some(json!({"judgments_list": "couches", "configurations": configs}))).await.0, 404);
    }

    // An application's configuration renders each judged query through the application's own
    // template, and a variant's through its experiment's params, so a variant is scored offline
    // before it takes traffic.
    {
        use reqwest::Method;
        let c = e.post("/v1/search/clusters", json!({"name": "apps-judged"})).await;
        let (u, p) = creds(&c);
        let id = c["id"].as_str().unwrap().to_string();
        for (i, (title, desc)) in [("sofa", "a red couch"), ("couch", "a blue chair")].iter().enumerate() {
            assert_eq!(e.es(&u, &p, Method::PUT, &format!("/goods/_doc/{i}?refresh=true"), Some(json!({"title": title, "desc": desc}))).await.0, 201);
        }
        let app = json!({
            "indices": ["goods"],
            "template": {"script": {"source": {"query": {"match": {"{{field}}": "{{query_string}}"}}}, "params": {"field": "title", "query_string": "*"}}},
            "experiments": [{"id": "e1", "variants": [{"name": "control", "weight": 1}, {"name": "desc", "weight": 1, "params": {"field": "desc"}}]}],
        });
        let (s, v) = e.es(&u, &p, Method::PUT, "/_application/search_application/shop", Some(app)).await;
        assert!(s == 200 || s == 201, "{s} {v}");
        let judgments = json!([{"query": "couch", "ratings": [{"_id": "0", "rating": 3}, {"_id": "1", "rating": 0}]}]);
        let configs = json!([{"name": "live", "application": "shop"}, {"name": "desc", "application": "shop", "variant": {"experiment": "e1", "variant": "desc"}}]);
        let (s, v) = e.call(Method::POST, &format!("/v1/search/clusters/{id}/indices/shop/evaluate"), Some(json!({"judgments": judgments, "configurations": configs}))).await;
        assert_eq!(s, 200, "{v}");
        assert_eq!((v["configurations"][0]["score"].as_f64(), v["configurations"][1]["score"].as_f64()), (Some(0.0), Some(1.0)), "{v}");
        assert_eq!(v["comparison"]["better_queries"][0]["query"], "couch", "{v}");
        // On another name, and with a variant the experiment lacks: refused with what's wrong.
        let (s, v) = e.call(Method::POST, &format!("/v1/search/clusters/{id}/indices/goods/evaluate"), Some(json!({"judgments": judgments, "configurations": [{"name": "live", "application": "shop"}]}))).await;
        assert!(s == 400 && v.to_string().contains("indices/shop/evaluate"), "{s} {v}");
        let (s, v) = e.call(Method::POST, &format!("/v1/search/clusters/{id}/indices/shop/evaluate"), Some(json!({"judgments": judgments, "configurations": [{"name": "x", "application": "shop", "variant": {"experiment": "e1", "variant": "nope"}}]}))).await;
        assert!(s == 400 && v.to_string().contains("no variant [nope]"), "{s} {v}");
    }
}

/// On an OpenSearch-flavor cluster, evaluate reads a Search Relevance Workbench judgment list by
/// its id (the plugin's API made it), never an index of its store's name made some other way; an
/// Elasticsearch cluster has none to read.
#[tokio::test]
async fn evaluate_reads_a_workbench_judgment_list() {
    use reqwest::Method;
    let e = env().await;
    let c = e.post("/v1/search/clusters", json!({"name": "srw-os", "flavor": "opensearch"})).await;
    let (u, p) = creds(&c);
    let id = c["id"].as_str().unwrap().to_string();
    for (i, title) in [("1", "red shoe"), ("2", "blue shoe")] {
        assert!(e.es(&u, &p, Method::PUT, &format!("/goods/_doc/{i}?refresh=true"), Some(json!({"title": title}))).await.0 < 300);
    }
    let judgment = json!({"name": "j", "type": "IMPORT_JUDGMENT", "judgmentRatings": [{"query": "red shoe", "ratings": [{"docId": "1", "rating": "3"}, {"docId": "2", "rating": "0"}]}]});
    let (s, made) = e.es(&u, &p, Method::PUT, "/_plugins/_search_relevance/judgments", Some(judgment)).await;
    assert_eq!(s, 200, "{made}");
    let jid = made["judgment_id"].as_str().unwrap();
    let configs = json!([{"name": "title", "request": {"query": {"match": {"title": "{{query}}"}}}}]);
    let (s, v) = e.call(Method::POST, &format!("/v1/search/clusters/{id}/indices/goods/evaluate"), Some(json!({"judgment_id": jid, "configurations": configs}))).await;
    assert_eq!((s, &v["configurations"][0]["score"], &v["judgment_id"]), (200, &json!(1.0), &json!(jid)), "{v}");
    let (s, v) = e.call(Method::POST, &format!("/v1/search/clusters/{id}/indices/goods/evaluate"), Some(json!({"judgment_id": "nope", "configurations": configs}))).await;
    assert_eq!(s, 404, "{v}");
    // An id is a plain id, never another of the plugin's routes.
    let (s, v) = e.call(Method::POST, &format!("/v1/search/clusters/{id}/indices/goods/evaluate"), Some(json!({"judgment_id": "_search", "configurations": configs}))).await;
    assert_eq!(s, 400, "{v}");
    // An index of the store's name that the Workbench didn't make isn't read.
    assert_eq!(e.es(&u, &p, Method::DELETE, "/search-relevance-judgment", None).await.0, 200);
    let forged = json!({"status": "COMPLETED", "type": "IMPORT_JUDGMENT", "judgmentRatings": []});
    assert!(e.es(&u, &p, Method::PUT, &format!("/search-relevance-judgment/_doc/{jid}?refresh=true"), Some(forged)).await.0 < 300);
    let (s, v) = e.call(Method::POST, &format!("/v1/search/clusters/{id}/indices/goods/evaluate"), Some(json!({"judgment_id": jid, "configurations": configs}))).await;
    assert_eq!(s, 409, "{v}");
    let es = e.post("/v1/search/clusters", json!({"name": "srw-es"})).await;
    let (s, v) = e.call(Method::POST, &format!("/v1/search/clusters/{}/indices/goods/evaluate", es["id"].as_str().unwrap()), Some(json!({"judgment_id": jid, "configurations": configs}))).await;
    assert!(s == 400 && v.to_string().contains("OpenSearch-flavor"), "{s} {v}");
}

/// Judgments from clicks: searches with analytics on count what they showed at each position,
/// `search_click` events what was clicked there, and `_from_clicks` rates each document as
/// OpenSearch's implicit judgments do (COEC) on the same events, after the metering pass too.
#[tokio::test]
async fn judgments_are_built_from_clicks() {
    use reqwest::Method;
    let e = env().await;
    let c = e.post("/v1/search/clusters", json!({"name": "clicked"})).await;
    let (user, pw) = creds(&c);
    let id = c["id"].as_str().unwrap().to_string();
    let es = |m: Method, p: &str, b: Option<Value>| {
        let (user, pw, p, e) = (user.clone(), pw.clone(), p.to_string(), &e);
        async move {
            let (s, v) = e.es(&user, &pw, m, &p, b).await;
            assert!(s < 300, "{p}: {s} {v}");
            v
        }
    };
    for (doc, rank, m3) in [("1", 1, 2), ("2", 2, 3), ("3", 3, 1), ("4", 4, 4)] {
        es(Method::PUT, &format!("/products/_doc/{doc}?refresh=true"), Some(json!({"rank": rank, "m3": m3}))).await;
    }
    let from_clicks = format!("/v1/search/clusters/{id}/judgments/clicked/_from_clicks");
    let build = |body: Value| e.call(Method::POST, &from_clicks, Some(body));
    let (s, v) = build(json!({"index": "products"})).await;
    assert!(s == 400 && v.to_string().contains("index.roll.analytics.enabled"), "{s} {v}");
    // The gate decided the list's index; the clicks are another's, which the grant must read too.
    let lists_only = json!([{"product": "search", "resources": [{"id": id, "index": "roll-judgments-*"}], "actions": {"write": "allow"}}]).to_string();
    let r = e.http.post(format!("{}{from_clicks}", e.api)).header("x-test-grant", &lists_only).json(&json!({"index": "products"})).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 403, "{}", r.text().await.unwrap_or_default());
    es(Method::PUT, "/products/_settings", Some(json!({"index.roll.analytics.enabled": true}))).await;
    es(Method::PUT, "/_application/analytics/web", None).await;
    // Each search shows its documents in a fixed order: "red shoe" 1 to 4, "model 3" 3 then 1.
    let shown = async |text: &str, ids: &[&str], by: &str| {
        let mut sort = serde_json::Map::new();
        sort.insert(by.to_string(), json!("asc"));
        let body = json!({"query": {"ids": {"values": ids}}, "sort": [sort]});
        let r = e.http.post(format!("{}/products/_search", e.es)).basic_auth(&user, Some(&pw)).header("x-roll-search-query", text).json(&body).send().await.unwrap();
        assert_eq!(r.status().as_u16(), 200);
    };
    let click = async |query: &str, doc: &str, shown: &[&str]| {
        let items: Vec<Value> = shown.iter().map(|d| json!({"document": {"index": "products", "id": d}})).collect();
        let ev = json!({"session": {"id": "s1"}, "user": {"id": "u1"}, "document": {"index": "products", "id": doc}, "search": {"query": query, "results": {"items": items}}});
        es(Method::POST, "/_application/analytics/web/event/search_click", Some(ev)).await;
    };
    let red = ["1", "2", "3", "4"];
    for _ in 0..5 {
        shown("red shoe", &red, "rank").await;
    }
    for _ in 0..2 {
        shown("model 3", &["3", "1"], "m3").await;
        click("model 3", "3", &["3", "1"]).await;
    }
    for _ in 0..3 {
        click("red shoe", "2", &red).await;
    }
    click("red shoe", "1", &red).await;
    // A click on a document no search showed (a made-up id, at a position nothing filled)
    // counts nowhere: the ratings and CTR below are OpenSearch's for the events above alone.
    click("red shoe", "9", &["9"]).await;
    click("red shoe", "4", &["4"]).await;
    let (s, v) = build(json!({"index": "products", "min_searches": 2})).await;
    assert!(s == 400 && v.to_string().contains("from 5"), "one person's searches never make a rating: {s} {v}");
    // What the node counted, then what the catalog keeps after the metering pass. "model 3"
    // (2 searches) isn't judged, yet its cells count toward CTR at each position.
    for pass in [false, true] {
        if pass {
            e.control.sample().await.unwrap();
        }
        let (s, v) = build(json!({"index": "products", "min_searches": 5})).await;
        assert_eq!((s, &v["source"], &v["ratings"]), (200, &json!("clicks"), &json!(4)), "{v}");
        let mut rows: Vec<(String, String, f64, i64)> = Vec::new();
        let hits = es(Method::POST, "/roll-judgments-clicked/_search", Some(json!({"size": 20}))).await;
        for h in hits["hits"]["hits"].as_array().unwrap() {
            let s = &h["_source"];
            rows.push((s["query"].as_str().unwrap().into(), s["doc_id"].as_str().unwrap().into(), s["coec"].as_f64().unwrap(), s["rating"].as_i64().unwrap()));
        }
        rows.sort_by(|a, b| (&b.0, &a.1).cmp(&(&a.0, &b.1)));
        let want: Vec<(String, String, f64, i64)> = [("red shoe", "1", 0.467, 1), ("red shoe", "2", 1.4, 2), ("red shoe", "3", 0.0, 0), ("red shoe", "4", 0.0, 0)]
            .iter()
            .map(|(q, d, v, r)| (q.to_string(), d.to_string(), *v, *r))
            .collect();
        assert_eq!(rows, want, "after the pass: {pass}");
    }
    let (s, v) = build(json!({"index": "products", "min_searches": 6})).await;
    assert!(s == 400 && v.to_string().contains("searched 6 times"), "{s} {v}");
    // Turning analytics off deletes the lists built from them in the next pass, even when
    // they're on again by then.
    es(Method::PUT, "/products/_settings", Some(json!({"index.roll.analytics.enabled": false}))).await;
    es(Method::PUT, "/products/_settings", Some(json!({"index.roll.analytics.enabled": true}))).await;
    e.control.sample().await.unwrap();
    let (s, _) = e.call(Method::GET, &format!("/v1/search/clusters/{id}/judgments/clicked"), None).await;
    assert_eq!(s, 404);
}

/// Who may run an OpenSearch-flavor cluster's models (docs/search/opensearch-neural.md): a reader
/// without `cluster:admin/opensearch/ml/predict` embeds nothing through `neural` or `_predict`;
/// with model access control on, a private group's model refuses another user, `_reindex` into
/// its pipeline included; only a group's owner changes its mode; a connector update that moves
/// where its key goes must give the key again. Refused means no provider call.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn opensearch_models_follow_their_permissions() {
    use reqwest::Method;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let counter = calls.clone();
    let router = axum::Router::new().fallback(move |body: String| {
        counter.fetch_add(1, Ordering::SeqCst);
        let n = serde_json::from_str::<Value>(&body).ok().and_then(|v| v["input"].as_array().map(Vec::len)).unwrap_or(1);
        let data: Vec<Value> = (0..n).map(|i| json!({"index": i, "embedding": [1.0, 0.5, 0.25]})).collect();
        async move { axum::Json(json!({"object": "list", "data": data})) }
    });
    tokio::spawn(async move { axum::serve(listener, router).await });
    let e = env_with(|c| {
        c.sealer = search_control::Sealer::from_secret("0123456789abcdef0123456789abcdef-mlperms");
        c.unsealed_secrets = false;
        c.node_settings.push((search_control::INFERENCE_ALLOW_PRIVATE.into(), "true".into()));
    })
    .await;
    let c = e.post("/v1/search/clusters", json!({"name": "ml-os", "flavor": "opensearch"})).await;
    let (u, p) = creds(&c);
    let pw = "Zq9#vLx2!pRt7mWk";
    let action = |url: String| json!({"action_type": "predict", "method": "POST", "url": url, "headers": {"Authorization": "Bearer ${credential.key}"}, "request_body": "{ \"input\": ${parameters.input} }", "pre_process_function": "connector.pre_process.openai.embedding", "post_process_function": "connector.post_process.openai.embedding"});
    let connector = json!({"name": "c", "version": 1, "protocol": "http", "parameters": {}, "credential": {"key": "sk-perm-1"}, "actions": [action(format!("http://127.0.0.1:{port}/v1/embeddings"))]});
    let mut cid = String::new();
    for (m, path, body) in [
        (Method::PUT, "/_cluster/settings".to_string(), json!({"persistent": {"plugins.ml_commons.model_access_control_enabled": true}})),
        (Method::PUT, "/_plugins/_security/api/roles/worker".into(), json!({"cluster_permissions": ["cluster_all"], "index_permissions": [{"index_patterns": ["*"], "allowed_actions": ["indices_all"]}]})),
        (Method::PUT, "/_plugins/_security/api/roles/reader".into(), json!({"index_permissions": [{"index_patterns": ["docs"], "allowed_actions": ["read"]}]})),
        (Method::PUT, "/_plugins/_security/api/internalusers/alice".into(), json!({"password": pw, "backend_roles": ["team-a"], "opendistro_security_roles": ["worker"]})),
        (Method::PUT, "/_plugins/_security/api/internalusers/bob".into(), json!({"password": pw, "backend_roles": ["team-b"], "opendistro_security_roles": ["worker"]})),
        (Method::PUT, "/_plugins/_security/api/internalusers/carol".into(), json!({"password": pw, "backend_roles": ["team-a"], "opendistro_security_roles": ["worker"]})),
        (Method::PUT, "/_plugins/_security/api/internalusers/rita".into(), json!({"password": pw, "opendistro_security_roles": ["reader"]})),
        (Method::PUT, "/docs".into(), json!({"settings": {"index.knn": true}, "mappings": {"properties": {"v": {"type": "knn_vector", "dimension": 3}}}})),
        (Method::PUT, "/docs/_doc/1?refresh=true".into(), json!({"v": [1.0, 0.5, 0.25]})),
        (Method::PUT, "/src/_doc/1?refresh=true".into(), json!({"text": "hello"})),
        (Method::POST, "/_plugins/_ml/connectors/_create".into(), connector),
    ] {
        let (s, v) = e.es(&u, &p, m.clone(), &path, Some(body)).await;
        assert!(s == 200 || s == 201, "{m} {path}: {s} {v}");
        if let Some(id) = v["connector_id"].as_str() {
            cid = id.to_string();
        }
    }
    let as_user = |name: &'static str, m: Method, path: String, body: Option<Value>| {
        let e = &e;
        async move { e.es(&format!("{name}@ml-os"), pw, m, &path, body).await }
    };
    let id_of = |v: &Value, k: &str| v[k].as_str().unwrap_or_else(|| panic!("{v}")).to_string();
    // Alice's private group and model, and a restricted group of her backend role.
    let (_, v) = as_user("alice", Method::POST, "/_plugins/_ml/model_groups/_register".into(), Some(json!({"name": "alice-own", "access_mode": "private"}))).await;
    let private = id_of(&v, "model_group_id");
    let (_, v) = as_user("alice", Method::POST, "/_plugins/_ml/model_groups/_register".into(), Some(json!({"name": "team", "access_mode": "restricted", "backend_roles": ["team-a"]}))).await;
    let team = id_of(&v, "model_group_id");
    let (_, v) = as_user("alice", Method::POST, "/_plugins/_ml/models/_register?deploy=true".into(), Some(json!({"name": "m", "function_name": "remote", "model_group_id": private, "connector_id": cid}))).await;
    let mine = id_of(&v, "model_id");
    // The owner's public model.
    let (_, v) = e.es(&u, &p, Method::POST, "/_plugins/_ml/model_groups/_register", Some(json!({"name": "open", "access_mode": "public"}))).await;
    let open = id_of(&v, "model_group_id");
    let (_, v) = e.es(&u, &p, Method::POST, "/_plugins/_ml/models/_register?deploy=true", Some(json!({"name": "o", "function_name": "remote", "model_group_id": open, "connector_id": cid}))).await;
    let public = id_of(&v, "model_id");
    let predict = json!({"parameters": {"input": ["x"]}});
    let (s, v) = as_user("alice", Method::POST, format!("/_plugins/_ml/models/{mine}/_predict"), Some(predict.clone())).await;
    assert_eq!(s, 200, "her own model: {v}");
    let before = calls.load(Ordering::SeqCst);

    // A reader of `docs` may search it, but not run a model.
    let neural = |model: &str| json!({"query": {"neural": {"v": {"query_text": "hello", "model_id": model, "k": 1}}}});
    for (path, body) in [("/docs/_search".to_string(), neural(&public)), (format!("/_plugins/_ml/models/{public}/_predict"), predict.clone())] {
        let (s, v) = as_user("rita", Method::POST, path.clone(), Some(body)).await;
        assert_eq!(s, 403, "{path}: {v}");
    }
    assert_eq!(as_user("rita", Method::POST, "/docs/_search".into(), Some(json!({"query": {"match_all": {}}}))).await.0, 200);
    // Bob isn't in Alice's private group: not by `_predict`, `neural`, or `_reindex` into a
    // pipeline that embeds with it.
    let (s, v) = e.es(&u, &p, Method::PUT, "/_ingest/pipeline/alice-nlp", Some(json!({"processors": [{"text_embedding": {"model_id": mine, "field_map": {"text": "text_vec"}}}]}))).await;
    assert_eq!(s, 200, "{v}");
    for (path, body) in [(format!("/_plugins/_ml/models/{mine}/_predict"), predict.clone()), ("/docs/_search".into(), neural(&mine)), ("/_reindex?refresh=true".into(), json!({"source": {"index": "src"}, "dest": {"index": "dst", "pipeline": "alice-nlp"}}))] {
        let (s, v) = as_user("bob", Method::POST, path.clone(), Some(body)).await;
        assert!(s == 403 || v["failures"].as_array().is_some_and(|f| !f.is_empty()), "{path}: {s} {v}");
    }
    assert_eq!(calls.load(Ordering::SeqCst), before, "a refused caller's provider call");
    // Carol shares the restricted group's role but doesn't own it: she can't open it up.
    let (s, v) = as_user("carol", Method::PUT, format!("/_plugins/_ml/model_groups/{team}"), Some(json!({"access_mode": "public"}))).await;
    assert!(s == 403 && v.to_string().contains("Only owner or admin can update access control data."), "{s} {v}");
    assert_eq!(as_user("alice", Method::PUT, format!("/_plugins/_ml/model_groups/{team}"), Some(json!({"access_mode": "public"}))).await.0, 200);
    // `neural`'s k-NN bounds.
    let (s, v) = e.es(&u, &p, Method::POST, "/docs/_search", Some(json!({"query": {"neural": {"v": {"query_text": "x", "model_id": public, "k": -1}}}}))).await;
    assert_eq!(s, 400, "{v}");

    // An unused connector: its URL moves only with its key given again.
    let (_, v) = e.es(&u, &p, Method::POST, "/_plugins/_ml/connectors/_create", Some(json!({"name": "c2", "version": 1, "protocol": "http", "parameters": {}, "credential": {"key": "sk-perm-2"}, "actions": [action(format!("http://127.0.0.1:{port}/v1/embeddings"))]}))).await;
    let c2 = id_of(&v, "connector_id");
    let moved = json!({"actions": [action("https://elsewhere.example/v1/embeddings".into())]});
    let (s, v) = e.es(&u, &p, Method::PUT, &format!("/_plugins/_ml/connectors/{c2}"), Some(moved.clone())).await;
    assert!(s == 400 && v.to_string().contains("give its [credential] again"), "{s} {v}");
    let mut with_key = moved;
    with_key["credential"] = json!({"key": "sk-perm-3"});
    assert_eq!(e.es(&u, &p, Method::PUT, &format!("/_plugins/_ml/connectors/{c2}"), Some(with_key)).await.0, 200);
    assert_eq!(e.es(&u, &p, Method::PUT, &format!("/_plugins/_ml/connectors/{c2}"), Some(json!({"description": "renamed"}))).await.0, 200, "nothing moved");
}

/// The OTLP intake and an `otel` key, held to the cluster's shard limit like any create.
#[tokio::test]
async fn otlp_logs_land_in_otel_data_streams_with_an_otel_key() {
    let e = env().await;

    // The OTLP intake: an `otel` key writes logs over OTLP/HTTP in JSON and in protobuf (gzip'd, as
    // a Collector sends them), traces and metrics into OpenTelemetry's data streams, as OTel-native
    // documents, and can't read them back; a read key's records are refused with the cluster's 403.
    {
        use reqwest::Method;
        let c = e.post("/v1/search/clusters", json!({"name": "otel"})).await;
        let (u, p) = creds(&c);
        let id = c["id"].as_str().unwrap().to_string();
        let (s, v) = e.call(Method::POST, &format!("/v1/search/clusters/{id}/keys"), Some(json!({"name": "collector", "access": "otel", "indices": ["x"]}))).await;
        assert!(s == 400 && v.to_string().contains("takes no indices"), "{s} {v}");
        let (s, v) = e.call(Method::POST, &format!("/v1/search/clusters/{id}/keys"), Some(json!({"name": "collector", "access": "otel"}))).await;
        assert_eq!(s, 200, "{v}");
        let key = v["api_key"].as_str().unwrap().to_string();
        let url = format!("{}/_otlp/v1/logs", e.es);

        let json_logs = json!({"resourceLogs": [{"resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "checkout"}}]},
            "scopeLogs": [{"scope": {"name": "app"}, "logRecords": [{"timeUnixNano": "1700000000000000000", "severityText": "INFO", "severityNumber": 9,
            "body": {"stringValue": "paid order 42"}, "attributes": [{"key": "order.id", "value": {"intValue": "42"}}]}]}]}]});
        let r = e.http.post(&url).header("authorization", format!("ApiKey {key}")).json(&json_logs).send().await.unwrap();
        assert_eq!((r.status().as_u16(), r.text().await.unwrap()), (200, "{}".to_string()));

        // The same shape in protobuf: ExportLogsServiceRequest { resource_logs { scope_logs { log_records {
        // time_unix_nano, body { string_value }, attributes { data_stream.dataset = "web" } } } } }.
        fn ld(n: u8, b: &[u8]) -> Vec<u8> {
            let mut out = vec![n << 3 | 2];
            let mut len = b.len();
            loop {
                let byte = (len & 0x7f) as u8;
                len >>= 7;
                if len == 0 {
                    out.push(byte);
                    break;
                }
                out.push(byte | 0x80);
            }
            out.extend_from_slice(b);
            out
        }
        let mut time = vec![1 << 3 | 1];
        time.extend_from_slice(&1_700_000_001_000_000_000u64.to_le_bytes());
        let attr = [ld(1, b"data_stream.dataset"), ld(2, &ld(1, b"web"))].concat();
        let record = [time, ld(5, &ld(1, b"GET /cart 200")), ld(6, &attr)].concat();
        let request = ld(1, &ld(2, &ld(2, &record)));
        let gz = {
            use std::io::Write;
            let mut w = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            w.write_all(&request).unwrap();
            w.finish().unwrap()
        };
        let r = e
            .http
            .post(&url)
            .header("authorization", format!("ApiKey {key}"))
            .header("content-type", "application/x-protobuf")
            .header("content-encoding", "gzip")
            .body(gz)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), 200);
        assert_eq!(r.headers().get("content-type").and_then(|h| h.to_str().ok()), Some("application/x-protobuf"));
        assert!(r.bytes().await.unwrap().is_empty(), "nothing rejected");

        assert_eq!(e.es(&u, &p, Method::POST, "/logs-*.otel-*/_refresh", None).await.0, 200);
        let (s, v) = e.es(&u, &p, Method::POST, "/logs-*.otel-*/_search", Some(json!({"sort": ["@timestamp"]}))).await;
        assert_eq!(s, 200, "{v}");
        let hits = v["hits"]["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 2, "{v}");
        assert_eq!(hits[0]["_source"]["body"]["text"], "paid order 42", "{v}");
        assert_eq!(hits[0]["_source"]["resource"]["attributes"]["service.name"], "checkout", "{v}");
        assert!(hits[0]["_index"].as_str().unwrap().contains("logs-generic.otel-default"), "{v}");
        assert!(hits[1]["_index"].as_str().unwrap().contains("logs-web.otel-default"), "{v}");
        // Traces too: a span into traces-*.otel-*, its event a log line beside it.
        let trace = json!({"resourceSpans": [{"scopeSpans": [{"spans": [{"traceId": "abababababababababababababababab", "spanId": "0101010101010101",
            "name": "GET /cart", "kind": 2, "startTimeUnixNano": "1700000002000000000", "endTimeUnixNano": "1700000002250000000",
            "events": [{"timeUnixNano": "1700000002100000000", "name": "exception"}]}]}]}]});
        let r = e.http.post(format!("{}/_otlp/v1/traces", e.es)).header("authorization", format!("ApiKey {key}")).json(&trace).send().await.unwrap();
        assert_eq!((r.status().as_u16(), r.text().await.unwrap()), (200, "{}".to_string()));
        assert_eq!(e.es(&u, &p, Method::POST, "/traces-*.otel-*,logs-*.otel-*/_refresh", None).await.0, 200);
        let (_, v) = e.es(&u, &p, Method::POST, "/traces-*.otel-*/_search", None).await;
        assert_eq!((&v["hits"]["hits"][0]["_source"]["duration"], &v["hits"]["hits"][0]["_source"]["kind"]), (&json!(250000000), &json!("Server")), "{v}");
        let (_, v) = e.es(&u, &p, Method::POST, "/logs-*.otel-*/_search", Some(json!({"query": {"term": {"event_name": "exception"}}}))).await;
        assert_eq!(v["hits"]["hits"][0]["_source"]["trace_id"], "abababababababababababababababab", "{v}");
        // Metrics, as Elasticsearch 9.5.5's own endpoint writes them: a gauge, a counter (its
        // temporality keeps it apart) and a cumulative histogram (what SDKs send) in documents of
        // their own, each value mapped by its dynamic template in the time series data stream (its
        // timestamps near now).
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64 - 60_000_000_000;
        let (t, start, attrs) = (now.to_string(), (now - 10_000_000_000).to_string(), json!([{"key": "host.name", "value": {"stringValue": "web-1"}}]));
        let metrics = json!({"resourceMetrics": [{"resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "checkout"}}]}, "scopeMetrics": [{"scope": {"name": "app"}, "metrics": [
            {"name": "cpu.utilization", "unit": "1", "gauge": {"dataPoints": [{"startTimeUnixNano": start, "timeUnixNano": t, "asDouble": 0.25, "attributes": attrs}]}},
            {"name": "orders", "unit": "1", "sum": {"aggregationTemporality": 2, "isMonotonic": true, "dataPoints": [{"startTimeUnixNano": start, "timeUnixNano": t, "asInt": "42", "attributes": attrs}]}},
            {"name": "latency", "unit": "ms", "histogram": {"aggregationTemporality": 2, "dataPoints": [{"startTimeUnixNano": start, "timeUnixNano": t, "count": "4", "sum": 50,
                "bucketCounts": ["1", "3", "0"], "explicitBounds": [10, 20]}]}}]}]}]});
        let r = e.http.post(format!("{}/_otlp/v1/metrics", e.es)).header("authorization", format!("ApiKey {key}")).json(&metrics).send().await.unwrap();
        assert_eq!((r.status().as_u16(), r.text().await.unwrap()), (200, "{}".to_string()));
        assert_eq!(e.es(&u, &p, Method::POST, "/metrics-*.otel-*/_refresh", None).await.0, 200);
        let (_, v) = e.es(&u, &p, Method::POST, "/metrics-generic.otel-default/_search", None).await;
        let hits: Vec<&serde_json::Value> = v["hits"]["hits"].as_array().unwrap().iter().map(|h| &h["_source"]).collect();
        let doc = |m: &str| hits.iter().find(|d| d["metrics"].get(m).is_some()).copied().unwrap_or(&serde_json::Value::Null);
        assert_eq!(hits.len(), 3, "{v}");
        assert_eq!((&doc("cpu.utilization")["metrics"]["cpu.utilization"], &doc("cpu.utilization")["attributes"]["host.name"]), (&json!(0.25), &json!("web-1")), "{v}");
        assert_eq!((&doc("orders")["temporality"], &doc("latency")["temporality"]), (&json!("cumulative"), &json!("cumulative")), "{v}");
        let (_, v) = e.es(&u, &p, Method::GET, "/metrics-*.otel-*/_field_caps?fields=metrics.*", None).await;
        let types: Vec<_> = ["metrics.cpu.utilization", "metrics.orders", "metrics.latency"].iter().map(|f| v["fields"][f].as_object().and_then(|o| o.keys().next().cloned())).collect();
        assert_eq!(types, [Some("double".to_string()), Some("long".into()), Some("exponential_histogram".into())], "{v}");
        // OTLP/JSON past its 4 MiB is a 413 (protobuf goes to the cluster's body limit).
        let big = format!(r#"{{"resourceMetrics":[],"pad":"{}"}}"#, "x".repeat(4 * 1024 * 1024));
        let r = e.http.post(format!("{}/_otlp/v1/metrics", e.es)).header("authorization", format!("ApiKey {key}")).header("content-type", "application/json").body(big).send().await.unwrap();
        assert_eq!(r.status().as_u16(), 413);
        // The key writes and never reads (a wildcard would just find nothing it may read).
        let (s, v) = as_key(&e, &key, Method::POST, "/logs-generic.otel-default/_search", None).await;
        assert_eq!(s, 403, "{v}");
        let (s, v) = as_key(&e, &key, Method::POST, "/metrics-generic.otel-default/_search", None).await;
        assert_eq!(s, 403, "{v}");
        // A point that names an index outside the key's streams (`elasticsearch.index`) is refused
        // as any write there is, and nothing is made.
        let elsewhere = json!({"resourceMetrics": [{"scopeMetrics": [{"metrics": [{"name": "x", "gauge": {"dataPoints": [{"timeUnixNano": t, "asDouble": 1.0,
            "attributes": [{"key": "elasticsearch.index", "value": {"stringValue": "other-tenant"}}]}]}}]}]}]});
        let r = e.http.post(format!("{}/_otlp/v1/metrics", e.es)).header("authorization", format!("ApiKey {key}")).json(&elsewhere).send().await.unwrap();
        assert_eq!(r.status().as_u16(), 403);
        assert_eq!(e.es(&u, &p, Method::GET, "/other-tenant", None).await.0, 404);
        // A read key's records are refused, not half-written.
        let (_, v) = e.call(Method::POST, &format!("/v1/search/clusters/{id}/keys"), Some(json!({"name": "reader", "access": "read"}))).await;
        let reader = v["api_key"].as_str().unwrap().to_string();
        let r = e.http.post(&url).header("authorization", format!("ApiKey {reader}")).json(&json_logs).send().await.unwrap();
        let (status, text) = (r.status().as_u16(), r.text().await.unwrap());
        assert_eq!(e.es(&u, &p, Method::POST, "/logs-*.otel-*/_refresh", None).await.0, 200);
        let (_, v) = e.es(&u, &p, Method::POST, "/logs-*.otel-*/_count", None).await;
        // Two log records and the trace's event; the read key's write added nothing.
        assert_eq!((status, &v["count"]), (403, &json!(3)), "the read key's write: {text}");
    }

    // `cluster.max_shards_per_node`: creating or opening past it is refused with Elasticsearch's
    // error, closed indices don't count, and a key that may only create documents (an `otel` key
    // through OTLP) can't add data streams past it.
    {
        use reqwest::Method;
        let c = e.post("/v1/search/clusters", json!({"name": "shards"})).await;
        let (u, p) = creds(&c);
        let id = c["id"].as_str().unwrap().to_string();
        // The key first: whatever system index it needs is made before the limit is reached.
        let (_, v) = e.call(Method::POST, &format!("/v1/search/clusters/{id}/keys"), Some(json!({"name": "collector", "access": "otel"}))).await;
        let key = v["api_key"].as_str().unwrap().to_string();
        // Shards open now (system indices included), then room for exactly two more indices.
        let (_, v) = e.es(&u, &p, Method::GET, "/_cat/indices?format=json&expand_wildcards=all&h=pri,rep,status", None).await;
        let open: u64 = v.as_array().unwrap().iter().filter(|i| i["status"] == "open").map(|i| {
            let n = |k: &str| i[k].as_str().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
            n("pri") * (1 + n("rep"))
        }).sum();
        let max = open + 4;
        let (s, v) = e.es(&u, &p, Method::PUT, "/_cluster/settings", Some(json!({"persistent": {"cluster.max_shards_per_node": max}}))).await;
        assert_eq!(s, 200, "{v}");
        // One primary and one replica each: two indices fill it.
        for name in ["a", "b"] {
            assert_eq!(e.es(&u, &p, Method::PUT, &format!("/{name}"), None).await.0, 200, "{name}");
        }
        let (s, v) = e.es(&u, &p, Method::PUT, "/c", None).await;
        assert_eq!((s, &v["error"]["type"]), (400, &json!("validation_exception")), "{v}");
        let expected = format!("this action would add [2] shards, but this cluster currently has [{max}]/[{max}] maximum normal shards open");
        assert!(v["error"]["reason"].as_str().unwrap().contains(&expected), "{v}");
        // A closed index's shards don't count; opening it again would pass the limit.
        assert_eq!(e.es(&u, &p, Method::POST, "/a/_close", None).await.0, 200);
        assert_eq!(e.es(&u, &p, Method::PUT, "/c", None).await.0, 200);
        let (s, v) = e.es(&u, &p, Method::POST, "/a/_open", None).await;
        assert_eq!((s, &v["error"]["type"]), (400, &json!("validation_exception")), "{v}");
        // The otel key's records for a new data stream are refused, not created.
        let logs = json!({"resourceLogs": [{"scopeLogs": [{"logRecords": [{"body": {"stringValue": "x"}}]}]}]});
        let r = e.http.post(format!("{}/_otlp/v1/logs", e.es)).header("authorization", format!("ApiKey {key}")).json(&logs).send().await.unwrap();
        let (status, text) = (r.status().as_u16(), r.text().await.unwrap());
        assert!(status == 200 && text.contains("maximum normal shards open"), "{status} {text}");
        let (_, v) = e.es(&u, &p, Method::GET, "/_data_stream/logs-*", None).await;
        assert_eq!(v["data_streams"], json!([]), "no data stream was made: {v}");
    }
}

/// OTLP over gRPC on the REST port is the OTLP/HTTP intake by another transport: an `otel` key's
/// logs (gzip'd, as a Collector sends them), traces and metrics land in OpenTelemetry's data
/// streams, a point the intake rejects comes back counted in the answer's `partial_success`, and
/// what the intake refuses is refused with gRPC's status for it, nothing written.
#[tokio::test]
async fn otlp_over_grpc_writes_what_otlp_http_writes() {
    use reqwest::Method;
    let e = env().await;
    let c = e.post("/v1/search/clusters", json!({"name": "otelgrpc"})).await;
    let (u, p) = creds(&c);
    let id = c["id"].as_str().unwrap().to_string();
    let mut keys = Vec::new();
    for access in ["otel", "read"] {
        let (s, v) = e.call(Method::POST, &format!("/v1/search/clusters/{id}/keys"), Some(json!({"name": access, "access": access}))).await;
        assert_eq!(s, 200, "{v}");
        keys.push(v["api_key"].as_str().unwrap().to_string());
    }
    let (key, reader) = (format!("ApiKey {}", keys[0]), format!("ApiKey {}", keys[1]));
    let addr = e.es.trim_start_matches("http://").to_string();

    // Protobuf by hand: a length-delimited field, a fixed 64-bit one, and a call's framing.
    fn ld(n: u8, b: &[u8]) -> Vec<u8> {
        assert!(b.len() < 128, "one length byte");
        [&[n << 3 | 2, b.len() as u8][..], b].concat()
    }
    fn fixed(n: u8, v: u64) -> Vec<u8> {
        [&[n << 3 | 1][..], &v.to_le_bytes()].concat()
    }
    fn frame(flag: u8, message: &[u8]) -> Vec<u8> {
        [&[flag][..], &(message.len() as u32).to_be_bytes(), message].concat()
    }
    const LOGS: &str = "/opentelemetry.proto.collector.logs.v1.LogsService/Export";
    const TRACES: &str = "/opentelemetry.proto.collector.trace.v1.TraceService/Export";
    const METRICS: &str = "/opentelemetry.proto.collector.metrics.v1.MetricsService/Export";

    // ExportLogsServiceRequest { resource_logs { scope_logs { log_records { time_unix_nano, body { string_value } } } } }
    let record = [fixed(1, 1_700_000_001_000_000_000), ld(5, &ld(1, b"GET /cart 200"))].concat();
    let logs = ld(1, &ld(2, &ld(2, &record)));
    let gz = {
        use std::io::Write;
        let mut w = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        w.write_all(&logs).unwrap();
        w.finish().unwrap()
    };
    assert_eq!(grpc(&addr, LOGS, Some(&key), Some("gzip"), frame(1, &gz)).await, (0, String::new(), vec![], false), "an empty ExportLogsServiceResponse");

    // ExportTraceServiceRequest { resource_spans { scope_spans { spans { trace_id, span_id, name, start, end } } } }
    let span = [ld(1, &[0xab; 16]), ld(2, &[1; 8]), ld(5, b"GET /cart"), fixed(7, 1_700_000_002_000_000_000), fixed(8, 1_700_000_002_250_000_000)].concat();
    assert_eq!(grpc(&addr, TRACES, Some(&key), None, frame(0, &ld(1, &ld(2, &ld(2, &span))))).await.0, 0);

    // ExportMetricsServiceRequest { resource_metrics { scope_metrics { metrics { name, gauge { data_points {
    // time_unix_nano, as_double }, data_points { as_double } } } } } }: the point without a time is
    // rejected and counted, the other written.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64 - 60_000_000_000;
    let points = [ld(1, &[fixed(3, now), fixed(4, 0.25f64.to_bits())].concat()), ld(1, &fixed(4, 0.5f64.to_bits()))].concat();
    let metric = [ld(1, b"cpu.utilization"), ld(5, &points)].concat();
    let (status, _, answer, _) = grpc(&addr, METRICS, Some(&key), None, frame(0, &ld(1, &ld(2, &ld(2, &metric))))).await;
    // ExportMetricsServiceResponse { partial_success { rejected_data_points: 1, error_message } }
    assert!(status == 0 && answer[0] == 0x0a && answer[2..5] == [0x08, 1, 0x12], "{status} {answer:?}");

    // Read back as the cluster's own user: what OTLP/HTTP would have written.
    assert_eq!(e.es(&u, &p, Method::POST, "/logs-*.otel-*,traces-*.otel-*,metrics-*.otel-*/_refresh", None).await.0, 200);
    let (_, v) = e.es(&u, &p, Method::POST, "/logs-*.otel-*/_search", None).await;
    assert_eq!((&v["hits"]["total"]["value"], &v["hits"]["hits"][0]["_source"]["body"]["text"]), (&json!(1), &json!("GET /cart 200")), "{v}");
    assert!(v["hits"]["hits"][0]["_index"].as_str().unwrap().contains("logs-generic.otel-default"), "{v}");
    let (_, v) = e.es(&u, &p, Method::POST, "/traces-*.otel-*/_search", None).await;
    assert_eq!((&v["hits"]["hits"][0]["_source"]["name"], &v["hits"]["hits"][0]["_source"]["duration"]), (&json!("GET /cart"), &json!(250000000)), "{v}");
    let (_, v) = e.es(&u, &p, Method::POST, "/metrics-generic.otel-default/_search", None).await;
    assert_eq!((&v["hits"]["total"]["value"], &v["hits"]["hits"][0]["_source"]["metrics"]["cpu.utilization"]), (&json!(1), &json!(0.25)), "{v}");

    // Refused as the HTTP intake refuses, in gRPC's codes: no key (UNAUTHENTICATED), a read key
    // (PERMISSION_DENIED), a message whose prefix says 2 GiB (RESOURCE_EXHAUSTED before any of it
    // is read or allocated, and without retry details: it would never fit), a prefix longer than
    // the message (INVALID_ARGUMENT), a compressed flag without `grpc-encoding` (INTERNAL, gRPC's
    // rule) and a method that isn't OTLP's (UNIMPLEMENTED).
    let plain = frame(0, &logs);
    let huge = [&[0, 0x7f, 0xff, 0xff, 0xff][..], &logs].concat();
    let short = [&[0, 0, 0, 0, logs.len() as u8 + 1][..], &logs].concat();
    for (method, auth, framed, want) in [(LOGS, None, plain.clone(), 16), (LOGS, Some(&reader), plain.clone(), 7), (LOGS, Some(&key), huge, 8), (LOGS, Some(&key), short, 3), (LOGS, Some(&key), frame(1, &gz), 13), ("/grpc.health.v1.Health/Check", Some(&key), plain, 12)] {
        let (status, why, answer, details) = grpc(&addr, method, auth.map(String::as_str), None, framed).await;
        assert!(status == want && !why.is_empty() && answer.is_empty() && !details, "{method}: {status} (want {want}) {why}");
    }
    assert_eq!(e.es(&u, &p, Method::POST, "/logs-*.otel-*/_refresh", None).await.0, 200);
    let (_, v) = e.es(&u, &p, Method::POST, "/logs-*.otel-*/_count", None).await;
    assert_eq!(v["count"], json!(1), "nothing a refused call carried was written: {v}");
}

/// Discover's saved searches are the cluster's, in roll's catalogue: kept under a unique name with
/// who saved them (and who last changed them), listed by name, renamed or given a new view, and
/// removed; a view that isn't the dashboard's (an unknown key, another flavor's language, a filter
/// of another shape) is a 400, a name taken or a full cluster a 409.
/// Another person's cluster has none to read or write (404 on every route), as for the cluster's
/// other routes; read and write are the catalogue's rows (`rolld --test auth`).
#[tokio::test]
async fn saved_searches_are_kept_per_cluster() {
    use reqwest::Method;
    let e = env().await;
    let (_, c) = e.call_as("alice", Method::POST, "/v1/search/clusters", Some(json!({"name": "views"}))).await;
    let base = format!("/v1/search/clusters/{}/saved-searches", c["id"].as_str().unwrap());
    let view = json!({"view": "logs-*", "time_field": "@timestamp", "mode": "kql", "query": "status >= 500", "filters": [{"field": "host", "value": "web-1", "negate": true}], "range": {"last": "24h"}, "columns": ["host"], "sort": null});
    let (s, saved) = e.call_as("alice", Method::POST, &base, Some(json!({"name": "Errors", "search": view}))).await;
    assert_eq!((s, &saved["search"], saved["made_by"].as_str()), (201, &view, Some("usr_alice")), "{saved}");
    let id = saved["id"].as_str().unwrap().to_string();
    let one = format!("{base}/{id}");
    let (s, v) = e.call_as("alice", Method::POST, &base, Some(json!({"name": " Errors ", "search": view}))).await;
    assert_eq!(s, 409, "a name is the cluster's once: {v}");
    for (bad, why) in [(json!({"view": "logs", "mode": "ppl"}), "kql, esql"), (json!({"view": "logs", "mode": "kql", "size": 5}), "no field [size]"), (json!({"view": "logs", "mode": "kql", "filters": [{"field": "a"}]}), "{field, value, negate}")] {
        let (s, v) = e.call_as("alice", Method::POST, &base, Some(json!({"name": "B", "search": bad}))).await;
        assert!(s == 400 && v.to_string().contains(why), "{s} {v}");
    }
    // Bob reaches none of it.
    for (m, path, body) in [(Method::GET, &base, None), (Method::POST, &base, Some(json!({"name": "x", "search": view}))), (Method::GET, &one, None), (Method::PUT, &one, Some(json!({"name": "x"}))), (Method::DELETE, &one, None)] {
        assert_eq!(e.call_as("bob", m.clone(), path, body).await.0, 404, "{m} {path}");
    }
    let (s, other) = e.call_as("alice", Method::POST, &base, Some(json!({"name": "Other", "search": view}))).await;
    assert_eq!(s, 201, "{other}");
    let (s, v) = e.call_as("alice", Method::PUT, &one, Some(json!({"name": "Other"}))).await;
    assert_eq!(s, 409, "a rename onto another's name: {v}");
    let (s, v) = e.call_as("bob", Method::PUT, &one, Some(json!({"name": "5xx"}))).await;
    assert_eq!(s, 404, "{v}");
    let (s, v) = e.call_as("alice", Method::PUT, &one, Some(json!({"name": "5xx", "search": {"view": "logs-*", "mode": "esql", "query": "STATS n = COUNT(*)"}}))).await;
    assert_eq!((s, v["name"].as_str(), v["search"]["mode"].as_str(), v["updated_by"].as_str()), (200, Some("5xx"), Some("esql"), Some("usr_alice")), "{v}");
    // The list is names and views; the whole spec is one search's own.
    let (_, list) = e.call_as("alice", Method::GET, &base, None).await;
    assert_eq!(list["saved_searches"].as_array().map(|a| a.iter().map(|x| (x["name"].clone(), x["view"].clone(), x.get("search").is_some())).collect::<Vec<_>>()), Some(vec![(json!("5xx"), json!("logs-*"), false), (json!("Other"), json!("logs-*"), false)]), "{list}");
    // A full cluster refuses one more: with two kept, a cap of two refuses a third (the API's is 200).
    let row = search_control::store::SavedRow { id: "ss_x".into(), name: "x".into(), spec: "{}".into(), made_by: None, updated_by: None, created_at: 0, updated_at: 0 };
    assert_eq!(e.control.store.add_saved_search(c["id"].as_str().unwrap(), &row, 2).unwrap(), Err(search_control::store::SavedRefused::Full));
    assert_eq!(e.call_as("alice", Method::DELETE, &one, None).await.0, 204);
    assert_eq!(e.call_as("alice", Method::GET, &one, None).await.0, 404);
}

/// A request to the Elasticsearch port with a cluster's own credentials.
async fn es_as(e: &Env, c: &(String, String), method: reqwest::Method, p: &str, body: Option<Value>) -> (u16, Value) {
    e.es(&c.0, &c.1, method, p, body).await
}

/// OpenSearch-flavor clusters link as OpenSearch's do (docs/search/architecture.md,
/// "Cross-cluster search"): the remote maps the user sent with its own mappings, within the
/// link's ceiling. A user mapped only on the local cluster is refused there (the whole request:
/// `skip_unavailable` is off by default), a mapped one reads what the remote maps it to, DLS
/// variables take the local user's attributes, the link's user never signs in by itself, a
/// point in time doesn't span clusters, and unlinking removes the user on the remote.
#[tokio::test]
async fn opensearch_flavor_clusters_link_with_the_remotes_own_mappings() {
    use reqwest::Method;
    let e = env().await;
    let near = creds(&e.post("/v1/search/clusters", json!({"name": "os-near", "flavor": "opensearch"})).await);
    let far = creds(&e.post("/v1/search/clusters", json!({"name": "os-far", "flavor": "opensearch"})).await);
    for (p, doc) in [("/docs/_doc/1", json!({"tenant": "a", "body": "one"})), ("/docs/_doc/2", json!({"tenant": "b", "body": "two"})), ("/secret/_doc/1", json!({"tenant": "a"}))] {
        assert_eq!(es_as(&e, &far, Method::PUT, &format!("{p}?refresh=true"), Some(doc)).await.0, 201);
    }
    let api = "/_plugins/_security/api";
    let dls = json!({"index_permissions": [{"index_patterns": ["docs"], "dls": "{\"term\":{\"tenant\":\"${attr.internal.tenant}\"}}", "allowed_actions": ["read"]}]});
    for (c, p, body) in [
        (&near, "internalusers/alice", json!({"password": "Zq7-Mountain-River-91"})),
        (&near, "internalusers/bob", json!({"password": "Zq7-Mountain-River-92"})),
        (&near, "internalusers/carol", json!({"password": "Zq7-Mountain-River-93", "attributes": {"tenant": "a"}})),
        (&near, "rolesmapping/readall", json!({"users": ["alice"]})),
        (&far, "rolesmapping/readall", json!({"users": ["bob"]})),
        (&far, "roles/tenant_docs", dls),
        (&far, "rolesmapping/tenant_docs", json!({"users": ["carol"]})),
    ] {
        let (s, v) = es_as(&e, c, Method::PUT, &format!("{api}/{p}"), Some(body)).await;
        assert!(s < 300, "{p}: {s} {v}");
    }
    // Elasticsearch and OpenSearch clusters don't link to each other.
    e.post("/v1/search/clusters", json!({"name": "es-x"})).await;
    let (s, _) = e.call(Method::PUT, "/v1/search/clusters/os-near/remotes/x", Some(json!({"cluster": "es-x"}))).await;
    assert_eq!(s, 404);
    let (s, link) = e.call(Method::PUT, "/v1/search/clusters/os-near/remotes/r", Some(json!({"cluster": "os-far", "access": {"search": [{"names": ["docs*"]}]}}))).await;
    assert_eq!((s, link["minted"].as_bool()), (200, Some(true)), "{link}");
    let user = link["key_id"].as_str().unwrap().to_string();
    assert!(user.starts_with("roll-remote-"), "{link}");

    // The owner: the ceiling, in OpenSearch's `_clusters` shape.
    let (s, v) = es_as(&e, &near, Method::GET, "/r:docs/_search", None).await;
    assert_eq!((s, v["hits"]["total"]["value"].as_i64()), (200, Some(2)), "{v}");
    assert_eq!(v["_clusters"], json!({"total": 1, "successful": 1, "skipped": 0}), "{v}");
    let (s, v) = es_as(&e, &near, Method::GET, "/r:secret/_search", None).await;
    assert_eq!((s, v["error"]["type"].as_str()), (403, Some("security_exception")), "outside the ceiling: {v}");
    let (_, info) = es_as(&e, &near, Method::GET, "/_remote/info", None).await;
    assert_eq!(info["r"]["connected"], true, "{info}");
    // Users: the remote's mappings decide, with the local user's attributes.
    let (s, v) = e.es("alice@os-near", "Zq7-Mountain-River-91", Method::GET, "/r:docs/_search", None).await;
    assert_eq!(s, 403, "{v}");
    assert_eq!(v["error"]["reason"], "no permissions for [indices:data/read/search] and User [name=alice, backend_roles=[], requestedTenant=null]", "{v}");
    let (s, v) = e.es("bob@os-near", "Zq7-Mountain-River-92", Method::GET, "/r:docs/_search", None).await;
    assert_eq!((s, v["hits"]["total"]["value"].as_i64()), (200, Some(2)), "{v}");
    let (s, v) = e.es("carol@os-near", "Zq7-Mountain-River-93", Method::GET, "/r:docs/_search", None).await;
    assert_eq!((s, v["hits"]["hits"][0]["_source"]["tenant"].as_str(), v["hits"]["total"]["value"].as_i64()), (200, Some("a"), Some(1)), "{v}");
    // Skipped instead, once the remote may be.
    assert_eq!(es_as(&e, &near, Method::PUT, "/_cluster/settings", Some(json!({"persistent": {"cluster.remote.r.skip_unavailable": true}}))).await.0, 200);
    let (s, v) = e.es("alice@os-near", "Zq7-Mountain-River-91", Method::GET, "/r:docs/_search", None).await;
    assert_eq!((s, &v["_clusters"]), (200, &json!({"total": 1, "successful": 0, "skipped": 1})), "{v}");
    let (s, v) = es_as(&e, &near, Method::POST, "/r:docs/_search/point_in_time?keep_alive=1m", None).await;
    assert_eq!((s, v["error"]["reason"].as_str()), (400, Some("invalid id: [null]")), "{v}");

    // A loopback reads this cluster's own indices: authorized as them, in every API that plans
    // remotes. A user with no index permission is refused; the owner reads.
    let transport = |c: &'static str| {
        let e = &e;
        async move {
            let (_, n) = e.call(Method::POST, &format!("/v1/search/clusters/{c}/request"), Some(json!({"method": "GET", "path": "/_nodes/_local"}))).await;
            let n = body(&n);
            n["nodes"].as_object().unwrap().values().next().unwrap()["transport_address"].as_str().unwrap().to_string()
        }
    };
    let loopback = |alias: &str, address: String| json!({"persistent": {format!("cluster.remote.{alias}.mode"): "proxy", format!("cluster.remote.{alias}.proxy_address"): address}});
    assert_eq!(es_as(&e, &near, Method::PUT, "/_cluster/settings", Some(loopback("loop", transport("os-near").await))).await.0, 200);
    assert_eq!(es_as(&e, &near, Method::PUT, "/secret-near/_doc/1?refresh=true", Some(json!({"x": 1, "email": "a@example.com", "note": "hidden"}))).await.0, 201);
    assert_eq!(es_as(&e, &near, Method::PUT, "/other-near/_doc/1?refresh=true", Some(json!({"x": 2}))).await.0, 201);
    assert!(es_as(&e, &near, Method::PUT, &format!("{api}/internalusers/nobody"), Some(json!({"password": "Zq7-Mountain-River-88"}))).await.0 < 300);
    // Remote expressions read as the search reads them: `-*:*` names the aliases starting with
    // `-` (OpenSearch has no remote exclusions, and takes such an alias), and none holds `:`.
    assert_eq!(es_as(&e, &near, Method::PUT, "/_cluster/settings", Some(loopback("-loop", transport("os-near").await))).await.0, 200);
    assert_eq!(es_as(&e, &near, Method::PUT, "/_cluster/settings", Some(loopback("a:b", transport("os-near").await))).await.0, 400);
    for p in ["/loop:*/_search", "/loop:*,-*:*/_search", "/-loop:secret-near/_search", "/loop:secret*/_count", "/loop:*/_field_caps?fields=x", "/_cat/indices/loop:*"] {
        let (s, v) = e.es("nobody@os-near", "Zq7-Mountain-River-88", Method::GET, p, None).await;
        assert_eq!(s, 403, "{p}: {v}");
    }
    // An `_msearch` item: a user who may run `_msearch` and read `secret-near` only.
    let partial = json!({"cluster_permissions": ["cluster_composite_ops_ro"], "index_permissions": [{"index_patterns": ["secret-near"], "allowed_actions": ["read"]}]});
    for (p, body) in [("roles/partial", partial), ("internalusers/partial", json!({"password": "Zq7-Mountain-River-87"})), ("rolesmapping/partial", json!({"users": ["partial"]}))] {
        assert!(es_as(&e, &near, Method::PUT, &format!("{api}/{p}"), Some(body)).await.0 < 300, "{p}");
    }
    let r = e.http.post(format!("{}/_msearch", e.es)).basic_auth("partial@os-near", Some("Zq7-Mountain-River-87")).header("content-type", "application/x-ndjson").body("{\"index\":\"loop:*\"}\n{}\n{\"index\":\"loop:secret-near\"}\n{}\n").send().await.unwrap();
    let m: Value = r.json().await.unwrap();
    assert_eq!((m["responses"][0]["error"]["type"].as_str(), m["responses"][1]["hits"]["total"]["value"].as_i64()), (Some("security_exception"), Some(1)), "{m}");
    let (s, v) = es_as(&e, &near, Method::GET, "/loop:secret-near/_search", None).await;
    assert_eq!((s, v["hits"]["total"]["value"].as_i64()), (200, Some(1)), "{v}");
    // Through a loopback, a user's field and document security on the indices still apply.
    let fls = json!({"index_permissions": [{"index_patterns": ["secret-near", "other-near"], "fls": ["x", "email"], "masked_fields": ["email"], "allowed_actions": ["read"]}]});
    // A role's `_index` is the real index's name, through a loopback too.
    let dls = json!({"index_permissions": [{"index_patterns": ["secret-near", "other-near"], "dls": "{\"bool\":{\"must_not\":{\"term\":{\"_index\":\"secret-near\"}}}}", "allowed_actions": ["read"]}]});
    for (p, body) in [
        ("roles/near_fls", fls),
        ("internalusers/masky", json!({"password": "Zq7-Mountain-River-86"})),
        ("rolesmapping/near_fls", json!({"users": ["masky"]})),
        ("roles/near_dls", dls),
        ("internalusers/dlsy", json!({"password": "Zq7-Mountain-River-85"})),
        ("rolesmapping/near_dls", json!({"users": ["dlsy"]})),
    ] {
        assert!(es_as(&e, &near, Method::PUT, &format!("{api}/{p}"), Some(body)).await.0 < 300, "{p}");
    }
    let source = |user: &'static str, pw: &'static str, p: &'static str| {
        let e = &e;
        async move {
            let (s, v) = e.es(user, pw, Method::GET, p, None).await;
            assert_eq!(s, 200, "{p}: {v}");
            v["hits"]["hits"].as_array().unwrap().iter().map(|h| h["_source"].clone()).collect::<Vec<Value>>()
        }
    };
    let local = source("masky@os-near", "Zq7-Mountain-River-86", "/secret-near/_search").await;
    assert!(local.len() == 1 && local[0].get("note").is_none() && local[0]["email"] != "a@example.com", "{local:?}");
    assert_eq!(source("masky@os-near", "Zq7-Mountain-River-86", "/loop:secret-near/_search").await, local);
    let local = source("dlsy@os-near", "Zq7-Mountain-River-85", "/secret-near,other-near/_search").await;
    assert_eq!(local, vec![json!({"x": 2})]);
    assert_eq!(source("dlsy@os-near", "Zq7-Mountain-River-85", "/loop:secret-near,loop:other-near/_search").await, local);
    // The remote's refusals below as the remote's 403 (skip_unavailable off again).
    assert_eq!(es_as(&e, &near, Method::PUT, "/_cluster/settings", Some(json!({"persistent": {"cluster.remote.r.skip_unavailable": false}}))).await.0, 200);
    // Across a real link, the remote's field security for the user sent.
    let far_fls = json!({"index_permissions": [{"index_patterns": ["docs"], "fls": ["tenant"], "allowed_actions": ["read"]}]});
    for (c, p, body) in [
        (&far, "roles/far_fls", far_fls),
        (&far, "rolesmapping/far_fls", json!({"users": ["fran"]})),
        (&near, "internalusers/fran", json!({"password": "Zq7-Mountain-River-84"})),
    ] {
        assert!(es_as(&e, c, Method::PUT, &format!("{api}/{p}"), Some(body)).await.0 < 300, "{p}");
    }
    let (s, v) = e.es("fran@os-near", "Zq7-Mountain-River-84", Method::GET, "/r:docs/_search", None).await;
    let sources: Vec<Value> = v["hits"]["hits"].as_array().map(|h| h.iter().map(|h| h["_source"].clone()).collect()).unwrap_or_default();
    assert!(s == 200 && sources.len() == 2 && sources.iter().all(|x| x.get("body").is_none() && x.get("tenant").is_some()), "{s} {v}");
    // A link's request names no further remote, the remote's loopback included.
    assert_eq!(es_as(&e, &far, Method::PUT, "/_cluster/settings", Some(loopback("back", transport("os-far").await))).await.0, 200);
    let (s, v) = es_as(&e, &near, Method::GET, "/r:back:docs/_search", None).await;
    assert_eq!(s, 403, "{v}");
    // Hidden and dot-prefixed indices of the remote are out of any ceiling; so is inference.
    assert_eq!(es_as(&e, &far, Method::PUT, "/docs-hidden", Some(json!({"settings": {"index.hidden": true}}))).await.0, 200);
    assert_eq!(es_as(&e, &far, Method::PUT, "/.docs-dot", Some(json!({"aliases": {"docs-alias-of-dot": {}}}))).await.0, 200);
    for p in ["/r:docs-hidden/_search", "/r:docs*/_search?expand_wildcards=all", "/r:docs-alias-of-dot/_search"] {
        let (s, v) = es_as(&e, &near, Method::GET, p, None).await;
        assert_eq!(s, 403, "{p}: {v}");
    }
    let sem = json!({"mappings": {"properties": {"t": {"type": "semantic_text", "inference_id": ".multilingual-e5-small-elasticsearch"}}}});
    assert_eq!(es_as(&e, &far, Method::PUT, "/docs-sem", Some(sem)).await.0, 200);
    // A link's query runs no inference there (the flavor runs none for a query anyway).
    let (s, v) = es_as(&e, &near, Method::POST, "/r:docs-sem/_search", Some(json!({"query": {"semantic": {"field": "t", "query": "a"}}}))).await;
    assert_eq!(s, 400, "{v}");
    // The ceiling takes names and `*` patterns only.
    for names in [json!(["${user.name}"]), json!(["/docs.*/"])] {
        let (s, v) = e.call(Method::PUT, "/v1/search/clusters/os-near/remotes/bad", Some(json!({"cluster": "os-far", "access": {"search": [{"names": names}]}}))).await;
        assert_eq!(s, 400, "{v}");
    }

    // The link's user signs in only on roll's own link requests, whatever its password.
    let bound = json!({"password": "Zq7-Mountain-River-90", "opendistro_security_roles": [user], "attributes": {"roll_remote_link": link["cluster_id"]}});
    let (s, v) = es_as(&e, &far, Method::PUT, &format!("{api}/internalusers/{user}"), Some(bound)).await;
    assert!(s < 300, "{v}");
    assert_eq!(e.es(&format!("{user}@os-far"), "Zq7-Mountain-River-90", Method::GET, "/docs/_search", None).await.0, 401);

    // Unlinked: the user is gone on the remote.
    assert_eq!(e.call(Method::DELETE, "/v1/search/clusters/os-near/remotes/r", None).await.0, 204);
    assert_eq!(es_as(&e, &far, Method::GET, &format!("{api}/internalusers/{user}"), None).await.0, 404);
}

/// Cross-cluster replication between a person's clusters (docs/search/cross-cluster-replication.md,
/// sections 2 and 5): a follow is decided on the leader, in its own security state, and written
/// down as a grant; the follower reads only while the grant stands and the link holds. A key
/// that stops naming the index, a key invalidated, a link whose maker lost the leader and a
/// link removed each end the follower's reads, and it keeps what it applied. No clock is waited
/// on: the follow task's poll is an hour, and the test asks the follower to look at its leader.
#[tokio::test]
async fn following_is_decided_on_the_leader_and_ends_with_its_grant() {
    use reqwest::Method;
    use search_server::persist::FollowConfig;
    use std::sync::atomic::{AtomicBool, Ordering};
    let e = env_with(|c| {
        c.follow = FollowConfig { poll: Duration::from_secs(3600), checkpoint: Duration::ZERO, check_ttl: Duration::ZERO, ..FollowConfig::default() };
        // A follower reads what is in object storage: with acknowledgements that wait for it (a
        // fleet's setting) the test needn't wait for the WAL's ship interval.
        c.sync_objects = true;
    })
    .await;
    let holds = Arc::new(AtomicBool::new(true));
    let h = holds.clone();
    e.control.set_link_makers(Arc::new(move |maker: &str, _target: &str| Ok(maker == "usr_ann" && h.load(Ordering::SeqCst))));
    let mut made = Vec::new();
    for name in ["ann-lead", "ann-copy"] {
        let (s, c) = e.call_as("ann", Method::POST, "/v1/search/clusters", Some(json!({ "name": name }))).await;
        assert_eq!(s, 200, "{c}");
        made.push(creds(&c));
    }
    let ((lead, lead_pw), (copy, copy_pw)) = (made[0].clone(), made[1].clone());
    for index in ["logs-a", "logs-b", "logs-c", "private"] {
        let (s, v) = e.es(&lead, &lead_pw, Method::PUT, &format!("/{index}/_doc/1?refresh=true"), Some(json!({ "m": index }))).await;
        assert_eq!(s, 201, "{v}");
    }
    // Linked with a key that replicates `logs-*` only.
    let (s, link) = e.call_as("ann", Method::PUT, "/v1/search/clusters/ann-copy/remotes/leader", Some(json!({ "cluster": "ann-lead", "access": { "replication": [{ "names": ["logs-*"] }] } }))).await;
    assert_eq!(s, 200, "{link}");
    let key_id = link["key_id"].as_str().unwrap().to_string();
    let follow = |index: &'static str, leader: &'static str, alias: &'static str| {
        let (e, copy, copy_pw) = (&e, copy.clone(), copy_pw.clone());
        async move { e.es(&copy, &copy_pw, Method::PUT, &format!("/{index}/_ccr/follow?wait_for_active_shards=1"), Some(json!({ "remote_cluster": alias, "leader_index": leader }))).await }
    };
    let status_of = |index: &'static str| {
        let (e, copy, copy_pw) = (&e, copy.clone(), copy_pw.clone());
        async move { e.es(&copy, &copy_pw, Method::GET, &format!("/{index}/_ccr/info"), None).await.1["follower_indices"][0]["status"].as_str().unwrap_or_default().to_string() }
    };
    let hits = |index: &'static str| {
        let (e, copy, copy_pw) = (&e, copy.clone(), copy_pw.clone());
        async move { e.es(&copy, &copy_pw, Method::GET, &format!("/{index}/_search"), None).await.1["hits"]["total"]["value"].as_i64() }
    };
    // The follower looks at its leaders now.
    let settle = || async {
        let l = e.control.node.get_loaded("ann-copy").expect("the follower is loaded");
        let _ = l.data.as_ref().unwrap().follow_settle(&l.cluster, None).await;
    };

    // What the key doesn't replicate can't be followed: the leader says no.
    let (s, v) = follow("copy-p", "private", "leader").await;
    assert_eq!((s, v["error"]["type"].as_str()), (403, Some("security_exception")), "{v}");
    for (f, l) in [("copy-a", "logs-a"), ("copy-b", "logs-b")] {
        let (s, v) = follow(f, l, "leader").await;
        assert_eq!((s, v["index_following_started"].as_bool()), (200, Some(true)), "{v}");
    }
    assert_eq!((hits("copy-a").await, hits("copy-b").await), (Some(1), Some(1)));
    let grants = e.control.follow_grants("ann-lead").await.unwrap();
    assert_eq!(grants.len(), 2, "{grants:?}");
    assert!(grants.iter().all(|g| g.key_id == key_id), "the grant names the key that replicates the index: {grants:?}");

    // The key's access changes on the leader and no longer names `logs-a`: that grant is gone
    // when the change is acknowledged, and the follower stops reading it.
    let (s, v) = e.es(&lead, &lead_pw, Method::PUT, &format!("/_security/cross_cluster/api_key/{key_id}"), Some(json!({ "access": { "replication": [{ "names": ["logs-b", "logs-c"] }] } }))).await;
    assert_eq!(s, 200, "{v}");
    let grants = e.control.follow_grants("ann-lead").await.unwrap();
    assert_eq!(grants.len(), 1, "{grants:?}");
    for index in ["logs-a", "logs-b"] {
        assert_eq!(e.es(&lead, &lead_pw, Method::PUT, &format!("/{index}/_doc/2?refresh=true"), Some(json!({ "m": 2 }))).await.0, 201);
    }
    settle().await;
    assert_eq!((status_of("copy-a").await.as_str(), hits("copy-a").await), ("paused", Some(1)), "cut off: it keeps what it had and reads nothing new");
    assert_eq!((status_of("copy-b").await.as_str(), hits("copy-b").await), ("active", Some(2)));

    // A link whose maker may no longer administer the leader doesn't hold: no new follow.
    holds.store(false, Ordering::SeqCst);
    let (s, v) = follow("copy-c", "logs-c", "leader").await;
    assert!(s >= 400, "{v}");
    assert_eq!(e.es(&copy, &copy_pw, Method::GET, "/copy-c", None).await.0, 404, "nothing was made");
    holds.store(true, Ordering::SeqCst);

    // The key is invalidated on the leader: every grant it carried goes with it.
    let (s, v) = e.es(&lead, &lead_pw, Method::DELETE, "/_security/api_key", Some(json!({ "ids": [key_id] }))).await;
    assert_eq!(s, 200, "{v}");
    assert!(e.control.follow_grants("ann-lead").await.unwrap().is_empty());
    assert_eq!(e.es(&lead, &lead_pw, Method::PUT, "/logs-b/_doc/3?refresh=true", Some(json!({ "m": 3 }))).await.0, 201);
    settle().await;
    assert_eq!((status_of("copy-b").await.as_str(), hits("copy-b").await), ("paused", Some(2)));

    // A second link, then removed: whoever removes a link deletes its grants.
    let (s, v) = e.call_as("ann", Method::PUT, "/v1/search/clusters/ann-copy/remotes/again", Some(json!({ "cluster": "ann-lead", "access": { "replication": [{ "names": ["logs-c"] }] } }))).await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = follow("copy-c", "logs-c", "again").await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(e.control.follow_grants("ann-lead").await.unwrap().len(), 1);
    assert_eq!(e.call_as("ann", Method::DELETE, "/v1/search/clusters/ann-copy/remotes/again", None).await.0, 204);
    assert!(e.control.follow_grants("ann-lead").await.unwrap().is_empty());
    settle().await;
    assert_eq!((status_of("copy-c").await.as_str(), hits("copy-c").await), ("paused", Some(1)));
    e.control.shutdown().await.unwrap();
}

/// A follower stops for good only on a clear no. While whether its link's maker may still
/// administer the leader can't be looked up, it copies nothing and stays a follower, and goes on by
/// itself once that's a yes; a no pauses it, saying why.
#[tokio::test]
async fn a_follower_waits_while_its_links_maker_cant_be_looked_up() {
    use reqwest::Method;
    use search_server::persist::FollowConfig;
    let e = env_with(|c| {
        c.follow = FollowConfig { poll: Duration::from_secs(3600), checkpoint: Duration::ZERO, check_ttl: Duration::ZERO, ..FollowConfig::default() };
        c.sync_objects = true;
    })
    .await;
    let answer: Arc<std::sync::Mutex<Result<bool, String>>> = Arc::new(std::sync::Mutex::new(Ok(true)));
    let now = answer.clone();
    e.control.set_link_makers(Arc::new(move |_maker: &str, _target: &str| now.lock().unwrap().clone()));
    let mut made = Vec::new();
    for name in ["may-lead", "may-copy"] {
        let (s, c) = e.call_as("ann", Method::POST, "/v1/search/clusters", Some(json!({ "name": name }))).await;
        assert_eq!(s, 200, "{c}");
        made.push(creds(&c));
    }
    let ((lead, lead_pw), (copy, copy_pw)) = (made[0].clone(), made[1].clone());
    let write = |id: i64| {
        let (e, lead, lead_pw) = (&e, lead.clone(), lead_pw.clone());
        async move { assert_eq!(e.es(&lead, &lead_pw, Method::PUT, &format!("/logs/_doc/{id}?refresh=true"), Some(json!({ "n": id }))).await.0, 201) }
    };
    write(1).await;
    let (s, v) = e.call_as("ann", Method::PUT, "/v1/search/clusters/may-copy/remotes/leader", Some(json!({ "cluster": "may-lead", "access": { "replication": [{ "names": ["logs"] }] } }))).await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = e.es(&copy, &copy_pw, Method::PUT, "/copy/_ccr/follow?wait_for_active_shards=1", Some(json!({ "remote_cluster": "leader", "leader_index": "logs" }))).await;
    assert_eq!((s, v["index_following_started"].as_bool()), (200, Some(true)), "{v}");
    // The follower looks at its leader now: what it is, how much it has, and why it stopped.
    let look = || async {
        let l = e.control.node.get_loaded("may-copy").expect("the follower is loaded");
        let _ = l.data.as_ref().unwrap().follow_settle(&l.cluster, None).await;
        let info = e.es(&copy, &copy_pw, Method::GET, "/copy/_ccr/info", None).await.1;
        let hits = e.es(&copy, &copy_pw, Method::GET, "/copy/_search", None).await.1["hits"]["total"]["value"].as_i64();
        (info["follower_indices"][0]["status"].as_str().unwrap_or_default().to_string(), hits, info["follower_indices"][0]["fatal_exception"].to_string())
    };
    *answer.lock().unwrap() = Err("the catalog didn't answer".into());
    write(2).await;
    for _ in 0..2 {
        let (status, hits, info) = look().await;
        assert_eq!((status.as_str(), hits), ("active", Some(1)), "it copies nothing, and nobody stopped it: {info}");
    }
    *answer.lock().unwrap() = Ok(true);
    let (status, hits, info) = look().await;
    assert_eq!((status.as_str(), hits), ("active", Some(2)), "it goes on by itself: {info}");
    *answer.lock().unwrap() = Ok(false);
    write(3).await;
    let (status, hits, info) = look().await;
    assert_eq!((status.as_str(), hits), ("paused", Some(2)), "{info}");
    assert!(info.contains("whoever linked remote cluster [leader] may no longer administer it"), "{info}");
    e.control.shutdown().await.unwrap();
}

/// After a deployment-key rotation, roll search seals again with the new key what only the
/// previous one opens: the catalog's (a cluster's password) and a sleeping cluster's own (a
/// connector secret: woken on its node, resealed, asleep again). `GET /v1/search` says `"all"`, and
/// everything opens with the new key alone.
#[tokio::test]
async fn a_rotation_reseals_the_catalog_and_sleeping_clusters() {
    let (old, new) = ("0123456789abcdef0123456789abcdef-old", "0123456789abcdef0123456789abcdef-new");
    let z = |k: &str| zeroize::Zeroizing::new(k.to_string());
    let e = env_with(|c| {
        c.sealer = search_control::Sealer::from_secret(old);
        c.unsealed_secrets = false;
    })
    .await;
    let c = e.post("/v1/search/clusters", json!({"name": "rot"})).await;
    let (user, pw) = creds(&c);
    let (s, v) = e.es(&user, &pw, reqwest::Method::POST, "/_connector/_secret", Some(json!({"value": "conn-1"}))).await;
    assert_eq!(s, 200, "{v}");
    let secret = v["id"].as_str().unwrap().to_string();
    e.control.shutdown().await.unwrap();

    // Each start is a node of its own on a copy of the catalog (the one before still holds its
    // home's cache).
    let start = |from: std::path::PathBuf, to: &str, sealer| {
        let (mut cfg, objects) = (e.cfg.clone(), e.objects.clone());
        cfg.home = e.home.with_extension(to);
        async move {
            std::fs::create_dir_all(&cfg.home).unwrap();
            for f in ["search.db", "search.db-wal", "search.db-shm", "search.db.pg-schema", "key"] {
                let _ = std::fs::copy(from.join(f), cfg.home.join(f));
            }
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            cfg.http_port = listener.local_addr().unwrap().port();
            cfg.sealer = sealer;
            let control = Control::new(cfg, objects).await.unwrap();
            tokio::spawn(search_server::serve(listener, control.node.clone(), search_server::ListenOptions::default()));
            control
        }
    };
    let rotated = search_control::Sealer::from_keys(&roll_keyring::DeploymentKeys::new(z(new), Some(z(old)), None).unwrap());
    let control = start(e.home.clone(), "rotated", rotated).await;
    let before = control.resealed().unwrap();
    assert!(before["resealed"] != "all" && before["clusters"]["pending"] == 1, "{before}");
    // The node on the old key stopped a while ago (its heartbeat's window is past).
    control.store.backdate_reseal_heartbeats().unwrap();
    // The catalog's pass moved values, so a pass that moves none confirms.
    while control.store.reseal_page().unwrap() {}
    while control.store.reseal_page().unwrap() {}
    control.reseal_sleeping(&mut String::new()).await.unwrap();
    assert!(control.node.loaded().is_empty(), "asleep again");
    let after = control.resealed().unwrap();
    let key = search_control::Sealer::from_secret(new).unwrap().key_id();
    assert_eq!((&after["key"], &after["resealed"], &after["unopened"], &after["clusters"]["pending"]), (&json!(key), &json!("all"), &json!(0), &json!(0)), "{after}");
    control.shutdown().await.unwrap();
    drop(control);

    // The previous key gone: the password and the connector secret open.
    let control = start(e.home.with_extension("rotated"), "new-only", search_control::Sealer::from_secret(new)).await;
    let r = e.http.get(format!("http://127.0.0.1:{}/_connector/_secret/{secret}", control.cfg.http_port)).basic_auth(&user, Some(&pw)).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(r.json::<Value>().await.unwrap()["value"], "conn-1");
    control.shutdown().await.unwrap();
    for h in ["rotated", "new-only"] {
        let _ = std::fs::remove_dir_all(e.home.with_extension(h));
    }
}

/// A node with `sealer` on a copy of `from`'s catalog, at `<e.home>.<to>` (the node before still
/// holds its home's cache).
async fn start_on(e: &Env, from: std::path::PathBuf, to: &str, sealer: Option<Arc<search_control::Sealer>>) -> Arc<Control> {
    let (mut cfg, objects) = (e.cfg.clone(), e.objects.clone());
    cfg.home = e.home.with_extension(to);
    std::fs::create_dir_all(&cfg.home).unwrap();
    for f in ["search.db", "search.db-wal", "search.db-shm", "search.db.pg-schema", "key"] {
        let _ = std::fs::copy(from.join(f), cfg.home.join(f));
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    cfg.http_port = listener.local_addr().unwrap().port();
    cfg.sealer = sealer;
    let control = Control::new(cfg, objects).await.unwrap();
    tokio::spawn(search_server::serve(listener, control.node.clone(), search_server::ListenOptions::default()));
    control
}

/// A cluster whose password no key here opens is counted as unopened, and the pass goes on to
/// reseal the others.
#[tokio::test]
async fn a_cluster_no_key_opens_is_counted_and_the_reseal_goes_on() {
    let (old, new, other) = ("0123456789abcdef0123456789abcdef-old", "0123456789abcdef0123456789abcdef-new", "0123456789abcdef0123456789abcdef-oth");
    let z = |k: &str| zeroize::Zeroizing::new(k.to_string());
    let e = env_with(|c| {
        c.sealer = search_control::Sealer::from_secret(old);
        c.unsealed_secrets = false;
    })
    .await;
    e.post("/v1/search/clusters", json!({"name": "fine"})).await;
    e.control.shutdown().await.unwrap();
    let x = start_on(&e, e.home.clone(), "p2x", search_control::Sealer::from_secret(other)).await;
    x.create("lost", Default::default(), None, search_control::store::Caps::default()).await.unwrap();
    x.shutdown().await.unwrap();
    drop(x);
    let r = start_on(&e, e.home.with_extension("p2x"), "p2r", search_control::Sealer::from_keys(&roll_keyring::DeploymentKeys::new(z(new), Some(z(old)), None).unwrap())).await;
    r.store.backdate_reseal_heartbeats().unwrap();
    while r.store.reseal_page().unwrap() {}
    let pass = r.reseal_sleeping(&mut String::new()).await.map_err(|e| e.to_string());
    let status = r.resealed().unwrap();
    r.shutdown().await.unwrap();
    for h in ["p2x", "p2r"] {
        let _ = std::fs::remove_dir_all(e.home.with_extension(h));
    }
    assert_eq!(pass, Ok(()));
    // Counted once (the catalog's pass), and the cluster is a failure tried again later, for a key
    // that opens it.
    assert_eq!((&status["clusters"]["pending"], &status["clusters"]["failing"], &status["unopened"]), (&json!(1), &json!(1), &json!(1)), "{status}");
    assert_ne!(status["resealed"], "all");
}

/// A rolling restart: a rotated node finishes the reseal, then a node still on the old key makes a
/// cluster (its password sealed under the old key) while a second rotated node runs its passes.
async fn rolling_restart(e: &Env) -> (Arc<Control>, Arc<Control>) {
    let (old, new) = ("0123456789abcdef0123456789abcdef-old", "0123456789abcdef0123456789abcdef-new");
    let z = |k: &str| zeroize::Zeroizing::new(k.to_string());
    let rotated = || search_control::Sealer::from_keys(&roll_keyring::DeploymentKeys::new(z(new), Some(z(old)), None).unwrap());
    e.post("/v1/search/clusters", json!({"name": "early"})).await;
    e.control.shutdown().await.unwrap();
    let a = start_on(e, e.home.clone(), "rr-a", rotated()).await;
    a.store.backdate_reseal_heartbeats().unwrap();
    while a.store.reseal_page().unwrap() {}
    while a.store.reseal_page().unwrap() {}
    a.reseal_sleeping(&mut String::new()).await.unwrap();
    assert_eq!(a.resealed().unwrap()["resealed"], "all");
    a.shutdown().await.unwrap();
    drop(a);
    // Still running on the old key (its heartbeat live), it makes a cluster.
    let o = start_on(e, e.home.with_extension("rr-a"), "rr-o", search_control::Sealer::from_secret(old)).await;
    o.create("late", Default::default(), None, search_control::store::Caps::default()).await.unwrap();
    let b = start_on(e, e.home.with_extension("rr-o"), "rr-b", rotated()).await;
    for _ in 0..2 {
        while b.store.reseal_page().unwrap() {}
        b.reseal_sleeping(&mut String::new()).await.unwrap();
    }
    (o, b)
}

fn old_key_test_env() -> impl std::future::Future<Output = Env> {
    env_with(|c| {
        c.sealer = search_control::Sealer::from_secret("0123456789abcdef0123456789abcdef-old");
        c.unsealed_secrets = false;
    })
}

/// While a node on the old key may still be live (its heartbeat), what it sealed after a pass
/// finished may need the old key: `GET /v1/search` never says "all".
#[tokio::test]
async fn an_old_key_write_after_a_finished_reseal_never_reads_as_all() {
    let e = old_key_test_env().await;
    let (o, b) = rolling_restart(&e).await;
    let status = b.resealed().unwrap();
    for c in [&o, &b] {
        c.shutdown().await.unwrap();
    }
    for h in ["rr-a", "rr-o", "rr-b"] {
        let _ = std::fs::remove_dir_all(e.home.with_extension(h));
    }
    assert_ne!(status["resealed"], "all", "{status}");
}

/// Once the node on the old key stopped and its heartbeat's window passed, the next passes reseal
/// what it sealed (the catalog's pass begins again, and its clusters are woken again): "all", and
/// everything opens with the new key alone.
#[tokio::test]
async fn all_comes_once_the_old_key_node_stopped_and_a_pass_ran_after() {
    let e = old_key_test_env().await;
    let (o, b) = rolling_restart(&e).await;
    o.shutdown().await.unwrap();
    drop(o);
    b.store.backdate_reseal_heartbeats().unwrap();
    for _ in 0..2 {
        while b.store.reseal_page().unwrap() {}
        b.reseal_sleeping(&mut String::new()).await.unwrap();
    }
    let status = b.resealed().unwrap();
    b.shutdown().await.unwrap();
    drop(b);
    let n = start_on(&e, e.home.with_extension("rr-b"), "rr-n", search_control::Sealer::from_secret("0123456789abcdef0123456789abcdef-new")).await;
    let listed = n.list().await.map(|v| v.len());
    n.shutdown().await.unwrap();
    for h in ["rr-a", "rr-o", "rr-b", "rr-n"] {
        let _ = std::fs::remove_dir_all(e.home.with_extension(h));
    }
    assert_eq!(status["resealed"], "all", "{status}");
    assert_eq!(listed.map_err(|e| e.to_string()).ok(), Some(2), "everything opens with the new key alone");
}

const RESEAL_OLD: &str = "0123456789abcdef0123456789abcdef-old";
const RESEAL_NEW: &str = "0123456789abcdef0123456789abcdef-new";

/// A sealer after the rotation from [`RESEAL_OLD`] to [`RESEAL_NEW`].
fn rotated_sealer() -> Option<Arc<search_control::Sealer>> {
    let z = |k: &str| zeroize::Zeroizing::new(k.to_string());
    search_control::Sealer::from_keys(&roll_keyring::DeploymentKeys::new(z(RESEAL_NEW), Some(z(RESEAL_OLD)), None).unwrap())
}

/// Waits (up to 30 s) until `f` answers something.
async fn until<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(std::time::Instant::now() < deadline, "never: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A cluster at its spend cap woken for its reseal stays at its cap: its due watch doesn't run
/// while it's up, nothing is billed, and it sleeps again, resealed. Its scheduler is only held:
/// the cap lifted while the reseal's instance is up, the watch runs there, and on a later load.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_capped_cluster_woken_for_its_reseal_runs_no_job() {
    let e = old_key_test_env().await;
    let watch = json!({"trigger": {"schedule": {"interval": "1s"}}, "input": {"simple": {"n": 1}}, "actions": {"keep": {"index": {"index": "ticks"}}}});
    let mut made = Vec::new();
    for name in ["kept", "lifted"] {
        let c = e.post("/v1/search/clusters", json!({ "name": name })).await;
        let (user, pw) = creds(&c);
        let (s, v) = e.es(&user, &pw, reqwest::Method::PUT, "/_watcher/watch/tick", Some(watch.clone())).await;
        assert_eq!(s, 201, "{v}");
        made.push((c["id"].as_str().unwrap().to_string(), user, pw));
    }
    // Their usage so far is in the catalog; a cap below it is reached at once, and they unload.
    e.control.sample().await.unwrap();
    for (id, ..) in &made {
        let (s, v) = e.call(reqwest::Method::PATCH, &format!("/v1/search/clusters/{id}"), Some(json!({ "spend_cap_usd": 1e-12 }))).await;
        assert!(s == 200 && v["spend_capped_at"].is_i64(), "{s} {v}");
    }
    assert!(e.control.node.loaded().is_empty());
    // Asleep at their caps, their watches come due.
    tokio::time::sleep(Duration::from_millis(1200)).await;
    e.control.shutdown().await.unwrap();
    let [(kept, ..), (lifted, user, pw)] = <[_; 2]>::try_from(made).unwrap();

    let r = start_on(&e, e.home.clone(), "cap-r", rotated_sealer()).await;
    let api_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", api_listener.local_addr().unwrap());
    let router = search_control::api::router(r.clone()).layer(axum::middleware::from_fn(as_person));
    tokio::spawn(async move { axum::serve(api_listener, router).await });
    r.store.backdate_reseal_heartbeats().unwrap();
    while r.store.reseal_page().unwrap() {}
    let far = i64::MAX / 4;
    let billed = async |id: &str| {
        r.sample().await.unwrap();
        let u = r.store.usage_since(id, 0, far).await.unwrap();
        (u.loaded_seconds, u.requests)
    };
    let kept_before = billed(&kept).await;
    let now_ms = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    let due = |c: &search_es::Cluster| search_es::opensearch::jobs::next_due(c, &c.state());

    // The pass wakes both, one after the other; `lifted`'s reseal waits here, so its instance
    // stays up at its cap past its watch's next run.
    let turn = r.hold_reseal(&lifted).await;
    let woken_from = now_ms();
    let pass = tokio::spawn({
        let r = r.clone();
        async move { r.reseal_sleeping(&mut String::new()).await.map_err(|e| e.to_string()) }
    });
    let up = until("the reseal wakes the capped cluster", || r.node.get_loaded("lifted").map(|l| l.cluster.clone())).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(due(&up).is_some_and(|d| d <= woken_from), "its due watch ran at its cap: next due {:?}, woken from {woken_from}", due(&up));
    assert!(up.jobs.held(), "at its cap, its scheduler is held");

    // The owner raises the cap while the reseal's instance is up: its jobs run there.
    let lifted_at = now_ms();
    let v: Value = e.http.patch(format!("{api}/v1/search/clusters/{lifted}")).json(&json!({ "spend_cap_usd": 1000.0 })).send().await.unwrap().json().await.unwrap();
    assert!(v["spend_capped_at"].is_null(), "{v}");
    until("the watch runs once the cap lifts", || (!up.jobs.held() && due(&up).is_some_and(|d| d > lifted_at)).then_some(())).await;
    drop(up);
    drop(turn);
    assert_eq!(pass.await.unwrap(), Ok(()));

    // Both resealed; the one still at its cap is asleep again and was billed nothing.
    assert_eq!(r.resealed().unwrap()["clusters"]["pending"], 0);
    assert!(r.node.get_loaded("kept").is_none(), "asleep again at its cap");
    assert_eq!(billed(&kept).await, kept_before, "woken for roll's reseal at its cap: nothing billed");
    assert!(r.store.get(&kept).await.unwrap().unwrap().spend_capped_at.is_some());

    // A later load of the one whose cap lifted runs its jobs as ever.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while r.node.get_loaded("lifted").is_some() {
        assert!(std::time::Instant::now() < deadline, "it never unloaded");
        r.node.unload("lifted").await;
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let asleep_at = now_ms();
    let res = e.http.get(format!("http://127.0.0.1:{}/_watcher/watch/tick", r.cfg.http_port)).basic_auth(&user, Some(&pw)).send().await.unwrap();
    assert_eq!(res.status().as_u16(), 200);
    until("its watch runs on its next load", || r.node.get_loaded("lifted").and_then(|l| (!l.cluster.jobs.held() && due(&l.cluster).is_some_and(|d| d > asleep_at)).then_some(()))).await;
    r.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(e.home.with_extension("cap-r"));
}

/// The reseal wakes a sleeping cluster only when the node has room for what it last held loaded:
/// one last measured over the node's free memory waits (no cluster in use is unloaded for it)
/// while a small one behind it is done, and it's woken once the node is empty.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reseal_wakes_a_cluster_only_when_the_node_has_room_for_its_size() {
    let mut e = old_key_test_env().await;
    let mut ids = Vec::new();
    for name in ["big", "small", "busy"] {
        let c = e.post("/v1/search/clusters", json!({ "name": name })).await;
        let (user, pw) = creds(&c);
        assert_eq!(e.es(&user, &pw, reqwest::Method::PUT, "/docs/_doc/1?refresh=true", Some(json!({ "n": 1 }))).await.0, 201);
        ids.push((c["id"].as_str().unwrap().to_string(), user, pw));
    }
    // Unloading meters each at its size (a few MiB over the meter's base).
    e.control.shutdown().await.unwrap();
    // One of the two was last measured at 4 GiB, by an interval after that: the one the pass
    // comes to first (it goes by id), so the small one is behind a cluster there's no room for.
    let at = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64 + 60;
    let sample = search_control::store::UsageSample { at, seconds: 60, loaded_bytes: 4 << 30, ..Default::default() };
    let first = ids[..2].iter().map(|(id, ..)| id).min().unwrap();
    e.control.store.record_usage(first, &sample).await.unwrap();

    // The rotated node holds at most 1 GiB.
    e.cfg.memory_budget = Some(1 << 30);
    let r = start_on(&e, e.home.clone(), "room-r", rotated_sealer()).await;
    r.store.backdate_reseal_heartbeats().unwrap();
    while r.store.reseal_page().unwrap() {}
    let pending = || r.resealed().unwrap()["clusters"]["pending"].as_i64().unwrap();
    // A cluster in use here: its own load reseals it.
    let (_, user, pw) = &ids[2];
    let res = e.http.get(format!("http://127.0.0.1:{}/docs/_count", r.cfg.http_port)).basic_auth(user, Some(pw)).send().await.unwrap();
    assert_eq!(res.status().as_u16(), 200);
    until("the cluster in use is resealed by its load", || (pending() == 2).then_some(())).await;

    let mut after = String::new();
    r.reseal_sleeping(&mut after).await.unwrap();
    assert_eq!(pending(), 1, "the small one is done; no room for the big one");
    assert_eq!(r.node.loaded(), ["busy"], "nothing in use was unloaded for it, and it wasn't woken");
    assert_ne!(r.resealed().unwrap()["resealed"], "all");

    // The node empties: there's nobody to take room from, and the next pass wakes it.
    assert!(r.node.unload("busy").await);
    r.reseal_sleeping(&mut after).await.unwrap();
    assert_eq!(pending(), 0);
    assert!(r.node.loaded().is_empty(), "asleep again");
    r.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(e.home.with_extension("room-r"));
}

/// A cold start on a rotating node serves before its reseal: the request that wakes the cluster is
/// answered (a secret under the previous key reads as ever) while the reseal hasn't run, the
/// cluster counts as pending until it has, and then everything opens with the new key alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cold_start_on_a_rotating_node_serves_before_its_reseal() {
    let e = old_key_test_env().await;
    let c = e.post("/v1/search/clusters", json!({"name": "cold"})).await;
    let (id, (user, pw)) = (c["id"].as_str().unwrap().to_string(), creds(&c));
    let (s, v) = e.es(&user, &pw, reqwest::Method::POST, "/_connector/_secret", Some(json!({"value": "conn-1"}))).await;
    assert_eq!(s, 200, "{v}");
    let secret = v["id"].as_str().unwrap().to_string();
    e.control.shutdown().await.unwrap();

    let r = start_on(&e, e.home.clone(), "cold-r", rotated_sealer()).await;
    r.store.backdate_reseal_heartbeats().unwrap();
    // The catalog's pass moved the cluster's password, so a pass that moves none confirms.
    while r.store.reseal_page().unwrap() {}
    while r.store.reseal_page().unwrap() {}
    let read = async |c: &Control| {
        let get = e.http.get(format!("http://127.0.0.1:{}/_connector/_secret/{secret}", c.cfg.http_port)).basic_auth(&user, Some(&pw)).send();
        let res = tokio::time::timeout(Duration::from_secs(30), get).await.expect("the request waited for the reseal").unwrap();
        (res.status().as_u16(), res.json::<Value>().await.unwrap()["value"].clone())
    };
    // The reseal can't start: the request that wakes the cluster is answered all the same.
    let turn = r.hold_reseal(&id).await;
    assert_eq!(read(&r).await, (200, json!("conn-1")));
    let status = r.resealed().unwrap();
    assert!(status["clusters"]["pending"] == 1 && status["resealed"] != "all", "serving, not resealed: never counted as done: {status}");
    drop(turn);
    until("the load's reseal runs once it may", || (r.resealed().unwrap()["clusters"]["pending"] == 0).then_some(())).await;
    assert_eq!(r.resealed().unwrap()["resealed"], "all");
    assert_eq!(read(&r).await, (200, json!("conn-1")));
    r.shutdown().await.unwrap();
    drop(r);

    // The previous key gone: the secret opens.
    let n = start_on(&e, e.home.with_extension("cold-r"), "cold-n", search_control::Sealer::from_secret(RESEAL_NEW)).await;
    let got = read(&n).await;
    n.shutdown().await.unwrap();
    for h in ["cold-r", "cold-n"] {
        let _ = std::fs::remove_dir_all(e.home.with_extension(h));
    }
    assert_eq!(got, (200, json!("conn-1")));
}
