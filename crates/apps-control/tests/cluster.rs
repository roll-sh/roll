//! roll apps on several nodes in one process: each an `Apps` with its own HTTP server on a
//! random port (rolld's internal API as it mounts it: apps' API, `public::with_forwarded` and
//! `accept_forwarded`), sharing one SQLite store, one workspace and one `roll_cluster` Memory
//! store. Each node has a fake runtime of its own; a service's instances run on its owner.
//! (On Postgres with `ROLL_CODE_TEST_DATABASE`, as are `api.rs`, `fargate.rs` and the store's own.)
//!
//! Covered: a visitor's request that reaches a node not owning the service is served by the
//! owner (the forward lands on the owner's internal API, which hands it to the public router),
//! and so is an API call through either node, a call through roll's MCP server still marked as
//! one there.

use apps_control::integrations::{NoResources, NoSecrets, NoTls, Resources, StaticDns, StreamRecord};
use apps_control::runtime::fake::Fake;
use apps_control::store::{Sealer, Store};
use apps_control::{Apps, AppsConfig, Deps};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

const SECRET: &[u8] = b"0123456789abcdef0123456789abcdef";

struct Node {
    /// Its internal API's address (`127.0.0.1:<port>`).
    addr: String,
    apps: Arc<Apps>,
    api: axum::Router,
    public: axum::Router,
    fake: Arc<Fake>,
    _home: tempfile::TempDir,
    server: tokio::task::AbortHandle,
}

impl Drop for Node {
    fn drop(&mut self) {
        self.server.abort();
    }
}

struct Fleet {
    nodes: Vec<Node>,
    project: String,
    ws: Arc<roll_workspace::Workspace>,
    db: code_sql::Db,
    members: roll_cluster::MemoryStore,
    /// One runtime for every node (Fargate, one host's Docker): what a dead node ran keeps running.
    shared: Option<Arc<Fake>>,
    /// The data products every node reaches (one roll stream for push), else none.
    resources: Option<Arc<dyn Resources>>,
    /// How long a handoff may take, unless as in every test.
    handoff: Option<Duration>,
    /// Where every node reads repos, else nowhere.
    sources: Option<Arc<dyn apps_control::integrations::Sources>>,
    _dir: tempfile::TempDir,
}

async fn fleet(n: usize) -> Fleet {
    fleet_on(n, None).await
}

async fn fleet_on(n: usize, shared: Option<Arc<Fake>>) -> Fleet {
    if let Some(f) = &shared {
        f.shared.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    let dir = tempfile::tempdir().unwrap();
    let ws = Arc::new(roll_workspace::Workspace::open(&code_sql::Target::Sqlite(dir.path().join("ws.db")), Default::default()).unwrap());
    let project = ws.create("", "acme", "", None).unwrap().id;
    let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("apps.db")), "apps").unwrap();
    let members = roll_cluster::MemoryStore::new();
    let mut f = Fleet { nodes: Vec::new(), project, ws, db, members, shared, resources: None, handoff: None, sources: None, _dir: dir };
    for i in 0..n {
        f.join(&format!("n{i}")).await;
    }
    f
}

impl Fleet {
    /// One more node: its own server, runtime and home, on the fleet's store and membership.
    async fn join(&mut self, id: &str) {
        let (ws, db, members) = (self.ws.clone(), self.db.clone(), self.members.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let url = format!("http://{addr}");
        let cluster = {
            let mut c = roll_cluster::ClusterConfig::for_tests(id, url, SECRET.to_vec());
            c.handoff_timeout = self.handoff.unwrap_or(c.handoff_timeout);
            roll_cluster::Cluster::join(Box::new(roll_cluster::Memory::new(members)), c).unwrap()
        };
        let home = tempfile::tempdir().unwrap();
        let mut cfg = AppsConfig::new(home.path().to_path_buf());
        cfg.live.worker_grace = Duration::from_millis(20);
        cfg.live.probe_every = Duration::from_millis(2);
        cfg.live.drain = Duration::from_millis(50);
        cfg.allow_private = true;
        cfg.epochs_kept = true;
        let fake = self.shared.clone().unwrap_or_default();
        let deps = Deps {
            runtime: fake.clone(),
            builder: fake.clone(),
            sources: self.sources.clone(),
            secrets: Arc::new(NoSecrets),
            resources: self.resources.clone().unwrap_or_else(|| Arc::new(NoResources)),
            resolver: Arc::new(StaticDns::default()),
            tls: Arc::new(NoTls),
            // One object store for every node (a site's files, logs): what a takeover reads.
            objects: Some(pg_storage::Objects::new(&pg_storage::StorageConfig::Local(self._dir.path().join("objects"))).unwrap()),
            cluster: cluster.clone(),
            workspace: Some(ws.clone()),
        };
        let apps = Apps::new(cfg, Store::new(db.clone(), Sealer::new("0123456789abcdef0123456789abcdef").unwrap()).unwrap(), deps);
        apps.start();
        let api = apps_control::api::router(apps.clone()).layer(axum::middleware::from_fn(mcp_mark));
        let internal = apps_control::public::with_forwarded(api.clone(), apps.clone()).layer(axum::middleware::from_fn_with_state(cluster.clone(), roll_cluster::accept_forwarded));
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, internal.into_make_service_with_connect_info::<std::net::SocketAddr>()).await;
        })
        .abort_handle();
        self.nodes.push(Node { addr, public: apps_control::public::router(apps.clone()), api, apps, fake, _home: home, server });
    }
}

/// What rolld's gate and roll's MCP server put on a tool call, in its place: a request with
/// `x-test-mcp: mcp` (or `agent`, an agent's) reached at this node is a call through roll's MCP
/// server. One that reached this node by a forward answers `x-test-hop` with the mark it carries
/// here (`roll_auth::mcp::hop_mark`; `none`).
async fn mcp_mark(mut req: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    let forwarded = req.extensions().get::<roll_cluster::Forwarded>().is_some();
    if !forwarded && let Some(kind) = req.headers().get("x-test-mcp").and_then(|v| v.to_str().ok()).map(str::to_string) {
        req.extensions_mut().insert(roll_auth::mcp::McpCall { tool: "apps_get_environment".into(), args: Arc::new(json!({})), ip: None, elicits: false, client: None, connection: None, quiet: false, unattended: false, egress: false, sent: None });
        if kind == "agent" {
            req.extensions_mut().insert(roll_auth::AgentCall);
        }
    }
    let seen = roll_auth::mcp::hop_mark(req.extensions()).unwrap_or("none");
    let mut resp = next.run(req).await;
    if forwarded {
        resp.headers_mut().insert("x-test-hop", axum::http::HeaderValue::from_static(seen));
    }
    resp
}

async fn call(r: &axum::Router, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let req = Request::builder().method(method).uri(path).header("content-type", "application/json");
    let req = req.body(body.map(|b| Body::from(b.to_string())).unwrap_or_else(Body::empty)).unwrap();
    let resp = r.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let b = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

fn host(url: &Value) -> String {
    url.as_str().unwrap().trim_start_matches("http://").split(':').next().unwrap().to_string()
}

impl Fleet {
    /// The node that owns `service` now, and one that doesn't.
    fn owner_and_other(&self, service: &str) -> (&Node, &Node) {
        let key = apps_control::lease_key(service);
        let owner = self.nodes.iter().position(|n| n.apps.deps.cluster.owns(&key)).expect("an owner");
        (&self.nodes[owner], &self.nodes[(owner + 1) % self.nodes.len()])
    }

    /// A service made from an upload of `files` (asked through `via`): its id and its deployment's.
    async fn upload(&self, via: &Node, files: &[(&str, &str)]) -> (String, String) {
        let (_, svc) = call(&via.api, "POST", "/v1/apps/services", Some(json!({ "project": self.project, "name": "site", "source": {"kind": "upload"} }))).await;
        let id = svc["id"].as_str().unwrap().to_string();
        let dep = self.up(via, &id, files).await;
        (id, dep)
    }

    /// `files` uploaded to a service: the deployment's id.
    async fn up(&self, via: &Node, id: &str, files: &[(&str, &str)]) -> String {
        let tree = tempfile::tempdir().unwrap();
        for (name, text) in files {
            std::fs::write(tree.path().join(name), text).unwrap();
        }
        let mut bundle = Vec::new();
        roll_fetch::pack(&mut bundle, &Default::default(), Some(tree.path()), roll_fetch::Limits::default()).unwrap();
        let req = Request::post(format!("/v1/apps/services/{id}/environments/production/deploys")).header("content-type", "application/gzip").body(Body::from(bundle)).unwrap();
        let d: Value = serde_json::from_slice(&via.api.clone().oneshot(req).await.unwrap().into_body().collect().await.unwrap().to_bytes()).unwrap();
        d["id"].as_str().unwrap_or_else(|| panic!("{d}")).to_string()
    }

    /// A static site from an upload (the fake's built files), deployed (asked through `via`):
    /// its id and hostname.
    async fn static_site(&self, via: &Node) -> (String, String) {
        let (site, dep) = self.upload(via, &[("index.html", "<h1>hi</h1>")]).await;
        for _ in 0..1000 {
            let (_, d) = call(&via.api, "GET", &format!("/v1/apps/services/{site}/environments/production/deploys/{dep}"), None).await;
            if d["status"] == "active" {
                let (_, e) = call(&via.api, "GET", &format!("/v1/apps/services/{site}/environments/production"), None).await;
                return (site, host(&e["url"]));
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the site didn't deploy");
    }

    /// An image service, deployed (asked through `via`).
    async fn image_service(&self, via: &Node, name: &str) -> (String, String) {
        let (st, svc) = call(&via.api, "POST", "/v1/apps/services", Some(json!({ "project": self.project, "name": name, "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 80} }))).await;
        assert_eq!(st, StatusCode::CREATED, "{svc}");
        let id = svc["id"].as_str().unwrap().to_string();
        let dep = svc["environments"][0]["latest"]["id"].as_str().unwrap().to_string();
        let path = format!("/v1/apps/services/{id}/environments/production/deploys/{dep}");
        for _ in 0..1000 {
            let (_, d) = call(&via.api, "GET", &path, None).await;
            if d["status"] == "active" {
                return (id, host(&svc["environments"][0]["url"]));
            }
            assert!(!["failed", "canceled"].contains(&d["status"].as_str().unwrap_or("")), "{d}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{name} didn't deploy");
    }
}

/// A visitor (a WebSocket's too), an API call or a tunnel (`roll apps proxy`: a WebSocket carrying one
/// TCP connection, its upgrade forwarded) at a node that doesn't own the service reaches the owner;
/// a static site's `service:` rewrite reaches the project's service where it lives.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_visitor_at_a_node_that_doesnt_own_the_service_gets_the_owners_answer() {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let f = fleet(2).await;
    let (id, h) = f.image_service(&f.nodes[0], "web").await;
    let (owner, other) = f.owner_and_other(&id);
    // Through the node that doesn't own it: forwarded, served by the owner's instance.
    let req = Request::builder().uri("/hello").header("host", h.as_str()).body(Body::empty()).unwrap();
    let resp = other.public.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let body: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null);
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["path"], "/hello");
    let instance = body["instance"].as_str().unwrap();
    assert!(owner.fake.instances(&id).iter().any(|(n, ..)| n == instance), "the owner's instance answered");
    assert!(other.fake.instances(&id).is_empty(), "nothing ran on the other node");
    // The API through either node.
    for n in &f.nodes {
        let (st, env) = call(&n.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None).await;
        assert_eq!((st, env["active"].is_object()), (StatusCode::OK, true), "{env}");
    }
    // A tool call through roll's MCP server (an agent's too) reaches the owner still marked as one,
    // as roll secrets and the flow guard read it there (#3016); a plain request arrives unmarked.
    for (kind, mark) in [(Some("mcp"), "mcp"), (Some("agent"), "agent"), (None, "none")] {
        let mut req = Request::get(format!("/v1/apps/services/{id}/environments/production"));
        if let Some(k) = kind {
            req = req.header("x-test-mcp", k);
        }
        let resp = other.api.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!((resp.status(), resp.headers().get("x-test-hop").and_then(|v| v.to_str().ok())), (StatusCode::OK, Some(mark)), "{kind:?}");
    }
    // A tunnel through the node that doesn't own it.
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/v1/apps/services/{id}/environments/production/tunnel", other.addr)).await.unwrap();
    ws.send(Message::Binary(b"GET /through HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n".to_vec().into())).await.unwrap();
    let mut got = Vec::new();
    while let Some(Ok(m)) = ws.next().await {
        match m {
            Message::Binary(b) if b.is_empty() => break,
            Message::Binary(b) => got.extend_from_slice(&b),
            Message::Close(_) => break,
            _ => {}
        }
    }
    let text = String::from_utf8_lossy(&got);
    assert!(text.starts_with("HTTP/1.1 200") && text.contains(r#""path":"/through""#), "{text}");
    assert!(owner.fake.instances(&id).iter().any(|(n, ..)| text.contains(n.as_str())), "the owner's instance answered: {text}");
    // A visitor's WebSocket to the app through that node.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut req = tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(format!("ws://{}/ws", listener.local_addr().unwrap())).unwrap();
    req.headers_mut().insert("host", h.parse().unwrap());
    let public = other.public.clone();
    tokio::spawn(async move { axum::serve(listener, public).await });
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
    for said in ["one", "two"] {
        ws.send(Message::Text(said.into())).await.unwrap();
        assert_eq!(ws.next().await.unwrap().unwrap(), Message::Text(said.into()));
    }
    ws.close(None).await.unwrap();
    // The site on one node, the api on the other: an upload the fake builds into a static site
    // whose `_redirects` sends `/api/*` to `service:api/v1/:splat`.
    let via = &f.nodes[0];
    // The site: an upload the fake builds into a static site whose `_redirects` sends
    // `/api/*` to `service:api/v1/:splat`.
    let (site, h) = f.static_site(via).await;
    // The api on the node that doesn't own the site (made again until it is).
    let (site_owner, _) = f.owner_and_other(&site);
    let site_owner = site_owner.apps.deps.cluster.node_id().to_string();
    let mut api = None;
    for _ in 0..20 {
        let (id, _) = f.image_service(via, "api").await;
        let (o, _) = f.owner_and_other(&id);
        if o.apps.deps.cluster.node_id() != site_owner {
            api = Some(id);
            break;
        }
        // For good (a first delete keeps its name for a restore).
        for _ in 0..2 {
            assert_eq!(call(&via.api, "DELETE", &format!("/v1/apps/services/{id}"), None).await.0, StatusCode::NO_CONTENT);
        }
    }
    let api = api.expect("an api owned by the other node");
    let (api_owner, _) = f.owner_and_other(&api);
    // Asked at either node: the site's owner rewrites, the api's owner answers.
    for n in &f.nodes {
        let req = Request::builder().uri("/api/users?page=2").header("host", h.as_str()).body(Body::empty()).unwrap();
        let resp = n.public.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let body: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null);
        assert_eq!((status, body["path"].as_str()), (StatusCode::OK, Some("/v1/users")), "{body}");
        assert!(api_owner.fake.instances(&api).iter().any(|(i, ..)| body["instance"] == *i), "the api's owner answered");
    }
}

/// A killed owner (its port closed, its membership gone without a goodbye): once its lease
/// expires the other node takes the service, wakes it there for the next visitor, and deploys it;
/// a static site it owned is served there from its files' tar in object storage, nothing built
/// or run there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_killed_owners_service_moves_to_the_node_left() {
    let mut f = fleet(2).await;
    let (id, h) = f.image_service(&f.nodes[0], "web").await;
    let key = apps_control::lease_key(&id);
    let owner = f.nodes.iter().position(|n| n.apps.deps.cluster.owns(&key)).unwrap();
    // A static site on the same owner (made again until it is).
    let mut site = None;
    for _ in 0..20 {
        let (s, sh) = f.static_site(&f.nodes[0]).await;
        if f.nodes[owner].apps.deps.cluster.owns(&apps_control::lease_key(&s)) {
            site = Some((s, sh));
            break;
        }
        for _ in 0..2 {
            assert_eq!(call(&f.nodes[0].api, "DELETE", &format!("/v1/apps/services/{s}"), None).await.0, StatusCode::NO_CONTENT);
        }
    }
    let (site, site_host) = site.expect("a site on the same owner");
    let dead = f.nodes.remove(owner);
    dead.server.abort();
    dead.apps.deps.cluster.fault_kill();
    let left = &f.nodes[0];
    let builds = Fake::count(&left.fake.counts.builds);
    let mut owned = false;
    for _ in 0..300 {
        if left.apps.deps.cluster.owns(&key) {
            owned = true;
            break;
        }
        // A request routes the service, which takes its lease once the old one has expired.
        let _ = call(&left.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(owned, "the node left took the service");
    let mut ok = None;
    for _ in 0..100 {
        let req = Request::builder().uri("/").header("host", h.as_str()).body(Body::empty()).unwrap();
        let resp = left.public.clone().oneshot(req).await.unwrap();
        if resp.status() == StatusCode::OK {
            ok = Some(serde_json::from_slice::<Value>(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap());
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let body = ok.expect("a visitor gets the app on the node left");
    assert!(left.fake.instances(&id).iter().any(|(n, ..)| body["instance"] == *n), "woken there: {body}");
    let mut page = None;
    for _ in 0..300 {
        let req = Request::builder().uri("/").header("host", site_host.as_str()).body(Body::empty()).unwrap();
        let resp = left.public.clone().oneshot(req).await.unwrap();
        if resp.status() == StatusCode::OK {
            page = Some(String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap());
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(page.as_deref(), Some("<!doctype html><title>fake site</title>"));
    assert!(left.apps.deps.cluster.owns(&apps_control::lease_key(&site)));
    assert_eq!(Fake::count(&left.fake.counts.builds), builds, "nothing built again");
    assert!(left.fake.instances(&site).is_empty(), "nothing runs: its files answer");
    // And it deploys there.
    let (st, d) = call(&left.api, "POST", &format!("/v1/apps/services/{id}/environments/production/redeploy"), Some(json!({}))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    let path = format!("/v1/apps/services/{id}/environments/production/deploys/{}", d["id"].as_str().unwrap());
    let mut status = Value::Null;
    for _ in 0..1000 {
        status = call(&left.api, "GET", &path, None).await.1["status"].clone();
        if status == "active" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(status, "active");
    drop(dead);
}

/// A deploy in flight when its owner dies finishes on the node left, from the store: while its new
/// instance boots (one that's up before the next owner has the service, and one that's up after)
/// and while it builds (the build ends once the next owner runs it too, or is stopped with the
/// lease). The dead node, still running here as a partitioned process would, can't switch the
/// environment live any more, stores no end of a deploy that goes on, and leaves its upload alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deploy_in_flight_on_a_killed_owner_finishes_on_the_node_left() {
    for (boot, build, stopped) in [("1200", None, false), ("2000", None, false), ("0", Some("2500"), false), ("0", Some("2500"), true)] {
        let mut f = fleet(2).await;
        let (id, dep) = match build {
            None => {
                let (id, _) = f.image_service(&f.nodes[0], "web").await;
                let base = format!("/v1/apps/services/{id}/environments/production");
                call(&f.nodes[0].api, "PATCH", &format!("{base}/variables"), Some(json!({"set": {"FAKE_BOOT_MS": boot}}))).await;
                let (st, d) = call(&f.nodes[0].api, "POST", &format!("{base}/redeploy"), Some(json!({}))).await;
                assert_eq!(st, StatusCode::ACCEPTED, "{d}");
                (id, d["id"].as_str().unwrap().to_string())
            }
            Some(ms) => f.upload(&f.nodes[0], &[("package.json", r#"{"name":"web","scripts":{"start":"node ."}}"#), ("index.js", ""), ("SLOW_BUILD", ms)]).await,
        };
        let base = format!("/v1/apps/services/{id}/environments/production");
        let begun = if build.is_some() { "building" } else { "deploying" };
        for _ in 0..200 {
            if call(&f.nodes[0].api, "GET", &format!("{base}/deploys/{dep}"), None).await.1["status"] == begun {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let key = apps_control::lease_key(&id);
        let owner = f.nodes.iter().position(|n| n.apps.deps.cluster.owns(&key)).unwrap();
        let dead = f.nodes.remove(owner);
        dead.server.abort();
        // Its lease can't be renewed, and it's told so; or it's never told.
        match stopped {
            true => dead.apps.deps.cluster.fault_db(true),
            false => dead.apps.deps.cluster.fault_kill(),
        }
        let left = &f.nodes[0];
        let mut d = Value::Null;
        for _ in 0..600 {
            d = call(&left.api, "GET", &format!("{base}/deploys/{dep}"), None).await.1;
            if d["status"] == "active" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(d["status"], "active", "finished on the node left (boot {boot}, build {build:?}): {d}");
        assert!(left.apps.deps.cluster.owns(&key));
        // The live instances are the node left's: the dead one's rollout never took the switch.
        let (_, env) = call(&left.api, "GET", &base, None).await;
        assert_eq!(env["active"]["id"], dep.as_str(), "{env}");
        assert!(left.fake.instances(&id).iter().any(|(_, d, _)| *d == dep), "the new deployment's instance was made on the node left: {:?}", left.fake.instances(&id));
        let events = call(&left.api, "GET", "/v1/apps/events", None).await.1;
        if build.is_some() {
            assert_eq!(Fake::count(&dead.fake.counts.creates), 0, "the dead node went no further than its build");
            // Kept as the deployment's source, by the node that built it in the end.
            let (a, b) = (dep.clone(), dep.clone());
            let kept = left.apps.db(move |s| Ok((s.deployment_upload(&a)?, s.deployment_source(&b)?))).await.unwrap();
            assert!(matches!(&kept, (None, Some(key)) if key.ends_with(".tgz")), "{kept:?}");
        }
        assert!(!events["events"].as_array().unwrap().iter().any(|e| e["kind"] == "deploy.failed"), "nobody was told it failed (boot {boot}, build {build:?}): {events}");
        drop(dead);
    }
}

/// A deploy whose node dies under it is begun again by the next one, but not for ever: after the third it
/// fails and says why. Nodes that stop in good order don't count, however many.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deploy_whose_nodes_keep_dying_ends_and_one_that_is_handed_on_goes_on() {
    let run = async |die: bool, nodes: usize| {
        let mut f = fleet(nodes).await;
        let (id, dep) = f.upload(&f.nodes[0], &[("package.json", r#"{"name":"web","scripts":{"start":"node ."}}"#), ("index.js", ""), ("SLOW_BUILD", if die { "60000" } else { "4000" })]).await;
        let path = format!("/v1/apps/services/{id}/environments/production/deploys/{dep}");
        let mut gone = Vec::new();
        while f.nodes.len() > 1 {
            // (A node builds it: it has begun there.)
            let builds = |f: &Fleet| f.nodes.iter().position(|n| n.apps.owns(&id) && Fake::count(&n.fake.counts.builds) > 0);
            for _ in 0..600 {
                call(&f.nodes[0].api, "GET", &path, None).await;
                if builds(&f).is_some() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let node = f.nodes.remove(builds(&f).expect("begun by the next owner"));
            if die {
                node.server.abort();
                node.apps.deps.cluster.fault_kill();
            } else {
                node.apps.deps.cluster.drain(Duration::from_secs(5)).await;
            }
            gone.push(node);
        }
        let mut d = Value::Null;
        for _ in 0..600 {
            d = call(&f.nodes[0].api, "GET", &path, None).await.1;
            if d["status"] == "active" || d["status"] == "failed" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        (d, Fake::count(&f.nodes[0].fake.counts.builds))
    };
    let ((died, built), (moved, _)) = tokio::join!(run(true, 4), run(false, 5));
    assert_eq!((died["status"].as_str(), built), (Some("failed"), 0), "{died}");
    assert!(died["error"].as_str().unwrap().starts_with("the server it ran on stopped 3 times"), "{died}");
    assert_eq!(moved["status"], "active", "{moved}");
}

/// The node before may move a deploy on to `building` just as the next owner takes the service, too
/// late for the owner to have queued it again: the owner builds it all the same. (Here the other
/// node writes that while the deploy waits behind another in its owner's queue.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deploy_in_flight_that_the_node_before_moved_on_is_run_by_its_owner() {
    use apps_control::model::DeployStatus;
    let f = fleet(2).await;
    let (id, first) = f.upload(&f.nodes[0], &[("index.html", "one"), ("SLOW_BUILD", "1000")]).await;
    let second = f.up(&f.nodes[0], &id, &[("index.html", "two")]).await;
    let (owner, before) = f.owner_and_other(&id);
    let d = second.clone();
    assert!(before.apps.db(move |s| s.set_status(&d, &[DeployStatus::Queued], DeployStatus::Building, None)).await.unwrap(), "it waited in the queue");
    let base = format!("/v1/apps/services/{id}/environments/production/deploys");
    assert_eq!(call(&owner.api, "GET", &format!("{base}/{first}"), None).await.1["status"], "building", "the first one still builds");
    let mut d = Value::Null;
    for _ in 0..600 {
        d = call(&owner.api, "GET", &format!("{base}/{second}"), None).await.1;
        if d["status"] == "active" || d["status"] == "failed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(d["status"], "active", "{d}");
}

/// A switch that the owner sent before its lease ran out, and that lands once the next owner has
/// the service: refused, so what the store says is live is what serves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_switch_that_lands_after_a_takeover_is_refused() {
    let mut f = fleet(2).await;
    let (id, name) = f.image_service(&f.nodes[0], "web").await;
    let base = format!("/v1/apps/services/{id}/environments/production");
    call(&f.nodes[0].api, "PATCH", &format!("{base}/variables"), Some(json!({"set": {"FAKE_BOOT_MS": "2500"}}))).await;
    let was = call(&f.nodes[0].api, "GET", &base, None).await.1["active"]["id"].as_str().unwrap().to_string();
    let dep = call(&f.nodes[0].api, "POST", &format!("{base}/redeploy"), Some(json!({}))).await.1["id"].as_str().unwrap().to_string();
    let key = apps_control::lease_key(&id);
    let owner = f.nodes.iter().position(|n| n.apps.owns(&id)).unwrap();
    let epoch = f.nodes[owner].apps.deps.cluster.epoch(&key).unwrap();
    let dead = f.nodes.remove(owner);
    dead.server.abort();
    dead.apps.deps.cluster.fault_kill();
    let left = &f.nodes[0];
    // The next owner is at it: its own instance of the deployment boots.
    for _ in 0..600 {
        if left.fake.instances(&id).iter().any(|(_, d, _)| *d == dep) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (sid, to) = (id.clone(), dep.clone());
    let late = dead.apps.db(move |s| s.switch_active(&apps_control::store::Switch { service: &sid, env: "production", from: Some(&was), to: &to, ready_ms: None, epoch: Some(epoch), vars_hash: None, snapshot: None, seed: None })).await;
    assert!(!late.unwrap(), "the earlier owner's switch is refused");
    let mut d = Value::Null;
    for _ in 0..600 {
        d = call(&left.api, "GET", &format!("{base}/deploys/{dep}"), None).await.1;
        if d["status"] == "active" || d["status"] == "failed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(d["status"], "active", "{d}");
    let req = Request::builder().uri("/").header("host", name.as_str()).body(Body::empty()).unwrap();
    let body = left.public.clone().oneshot(req).await.unwrap().into_body().collect().await.unwrap().to_bytes();
    let said: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(said["deployment"], dep.as_str(), "what's live serves: {said}");
    drop(dead);
}

/// The cluster's table was made anew: every lease's epoch is lower than the fences that the store
/// kept. A takeover loads and serves what's live all the same, with the instances that run;
/// only deploys wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fence_that_cant_be_raised_stops_deploys_and_nothing_else() {
    let shared = Fake::new();
    let mut f = fleet_on(2, Some(shared.clone())).await;
    let (id, name) = f.image_service(&f.nodes[0], "web").await;
    let visit = |n: &Node| {
        let (public, h) = (n.public.clone(), name.clone());
        async move {
            let resp = public.oneshot(Request::builder().uri("/").header("host", h.as_str()).body(Body::empty()).unwrap()).await.unwrap();
            (resp.status(), serde_json::from_slice::<Value>(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
        }
    };
    let (st, before) = visit(&f.nodes[0]).await;
    assert_eq!(st, StatusCode::OK, "{before}");
    let sid = id.clone();
    assert!(f.nodes[0].apps.db(move |s| s.raise_fence(&sid, i64::MAX)).await.unwrap());
    let owner = f.nodes.iter().position(|n| n.apps.owns(&id)).unwrap();
    let dead = f.nodes.remove(owner);
    dead.server.abort();
    dead.apps.deps.cluster.fault_kill();
    dead.apps.shutdown().await;
    let running = || shared.instances(&id).into_iter().filter(|(_, _, s)| *s == apps_control::runtime::fake::FakeState::Running).map(|(n, _, _)| n).collect::<Vec<_>>();
    let (creates, was) = (Fake::count(&shared.counts.creates), running());
    let left = &f.nodes[0];
    let mut after = Value::Null;
    for _ in 0..300 {
        let (st, body) = visit(left).await;
        if st == StatusCode::OK && left.apps.owns(&id) {
            after = body;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(after["instance"], before["instance"], "the same instance answers: {after}");
    // A deploy waits, and what's live goes on.
    let base = format!("/v1/apps/services/{id}/environments/production");
    let (st, d) = call(&left.api, "POST", &format!("{base}/redeploy"), Some(json!({}))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    tokio::time::sleep(Duration::from_secs(1)).await;
    let d = call(&left.api, "GET", &format!("{base}/deploys/{}", d["id"].as_str().unwrap()), None).await.1;
    assert_eq!(d["status"], "queued", "{d}");
    assert_eq!(visit(left).await.1["instance"], before["instance"]);
    assert_eq!((Fake::count(&shared.counts.creates), running()), (creates, was), "nothing made, nothing removed");
    drop(dead);
}

/// Uploads left by ended deploys go though a hundred of other nodes' services come before them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn spent_uploads_go_though_others_come_first() {
    let f = fleet(1).await;
    let (id, dep) = f.upload(&f.nodes[0], &[("index.html", "one"), ("SLOW_BUILD", "60000")]).await;
    let path = format!("/v1/apps/services/{id}/environments/production/deploys/{dep}");
    let spent = |id: String, service: String, key: String| {
        f.db.execute(
            "INSERT INTO deployments (id, service, env, status, cause, message, run, vars_hash, upload, created_at) VALUES (?, ?, 'production', 'failed', 'upload', '', '{}', '', ?, 0)",
            code_sql::params![id, service, key],
        )
        .unwrap();
    };
    for i in 0..150 {
        spent(format!("dep_0{i:03}"), "svc_elsewhere".into(), format!("apps/uploads/elsewhere{i}.tgz"));
    }
    // (After them by its id, and of this node's service.)
    spent("dep_zzz".into(), id.clone(), "apps/uploads/ours.tgz".into());
    let app = &f.nodes[0].apps;
    app.sweep_uploads().await;
    let left = |d: String| app.db(move |s| s.deployment_upload(&d));
    assert_eq!(left("dep_zzz".into()).await.unwrap(), None, "the node's own is gone");
    assert!(left("dep_0149".into()).await.unwrap().is_some(), "another node's isn't touched");
    assert!(left(dep.clone()).await.unwrap().is_some(), "nor one that still builds");
    call(&f.nodes[0].api, "POST", &format!("{path}/cancel"), None).await;
}

/// A deploy whose image is built when its owner dies goes on with that image at the next owner, as
/// roll.toml has it: nothing is pulled or built again. The upload is its source as ever.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deploy_in_flight_goes_on_with_the_image_its_dead_owner_built() {
    let mut f = fleet(2).await;
    let made = json!({ "project": f.project, "name": "site", "source": {"kind": "upload"}, "variables": {"FAKE_BOOT_MS": "2500"} });
    let id = call(&f.nodes[0].api, "POST", "/v1/apps/services", Some(made)).await.1["id"].as_str().unwrap().to_string();
    let files = [("Dockerfile", "FROM alpine:3.20\nCMD [\"./web\"]\n"), ("roll.toml", "[app.run]\nport = 4321\n")];
    let dep = f.up(&f.nodes[0], &id, &files).await;
    let path = format!("/v1/apps/services/{id}/environments/production/deploys/{dep}");
    let mut d = Value::Null;
    for _ in 0..400 {
        d = call(&f.nodes[0].api, "GET", &path, None).await.1;
        if d["status"] == "deploying" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(d["status"], "deploying", "{d}");
    let image = d["image"].clone();
    let owner = f.nodes.iter().position(|n| n.apps.owns(&id)).unwrap();
    let dead = f.nodes.remove(owner);
    dead.server.abort();
    dead.apps.deps.cluster.fault_kill();
    let left = &f.nodes[0];
    for _ in 0..600 {
        d = call(&left.api, "GET", &path, None).await.1;
        if d["status"] == "active" || d["status"] == "failed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!((d["status"].as_str(), &d["image"]), (Some("active"), &image), "{d}");
    assert_eq!((Fake::count(&left.fake.counts.builds), Fake::count(&left.fake.counts.pulls)), (0, 0), "nothing built or pulled again");
    let (a, b) = (dep.clone(), dep.clone());
    let (port, source) = left.apps.db(move |s| Ok((s.deployment(&a)?.run.port, s.deployment_source(&b)?))).await.unwrap();
    assert_eq!(port, Some(4321), "as roll.toml says");
    assert!(source.is_some(), "its source is kept");
    // An image somebody names is pulled (and checked) as ever, whatever the service's source is.
    let deploys = path.rsplit_once('/').unwrap().0;
    let (st, d) = call(&left.api, "POST", deploys, Some(json!({ "image": "nginx:1.27" }))).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    for _ in 0..600 {
        if Fake::count(&left.fake.counts.pulls) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(Fake::count(&left.fake.counts.pulls), 1);
    drop(dead);
}

/// A repo whose host is slow to take the first commit status.
#[derive(Default)]
struct SlowHost {
    /// Statuses asked for so far.
    asked: std::sync::atomic::AtomicUsize,
    go: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl apps_control::integrations::Sources for SlowHost {
    async fn resolve(&self, _repo: &str, _branch: Option<&str>) -> anyhow::Result<apps_control::integrations::Revision> {
        Ok(apps_control::integrations::Revision { sha: "a1".repeat(20), message: "one".into() })
    }
    async fn default_branch(&self, _repo: &str) -> anyhow::Result<String> {
        Ok("main".into())
    }
    async fn revision(&self, repo: &str, _rev: &str) -> anyhow::Result<apps_control::integrations::Revision> {
        self.resolve(repo, None).await
    }
    async fn materialize(&self, _repo: &str, _revision: &str, dir: &std::path::Path) -> anyhow::Result<()> {
        Ok(std::fs::write(dir.join("Dockerfile"), "FROM alpine:3.20\nCMD [\"./web\"]\n")?)
    }
    async fn landings(&self, _after: i64, _limit: usize) -> anyhow::Result<Vec<apps_control::integrations::Landing>> {
        Ok(Vec::new())
    }
    async fn head(&self) -> anyhow::Result<i64> {
        Ok(0)
    }
    async fn set_status(&self, _repo: &str, _sha: &str, _status: &apps_control::integrations::CommitStatus) -> anyhow::Result<()> {
        if self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
            self.go.notified().await;
        }
        Ok(())
    }
}

/// A node that lost the service while it reported a deploy's begin doesn't begin it any more: the
/// next owner is rolling it out by then, and its status stays that owner's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deploy_in_flight_isnt_set_back_by_a_node_that_lost_it_first() {
    let mut f = fleet(0).await;
    let host = Arc::new(SlowHost::default());
    f.sources = Some(host.clone());
    f.join("n0").await;
    f.join("n1").await;
    let made = json!({ "project": f.project, "name": "web", "source": {"kind": "repo", "repo": "acme/site"}, "variables": {"FAKE_BOOT_MS": "2500"} });
    let (st, svc) = call(&f.nodes[0].api, "POST", "/v1/apps/services", Some(made)).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let path = format!("/v1/apps/services/{id}/environments/production/deploys/{}", svc["environments"][0]["latest"]["id"].as_str().unwrap());
    for _ in 0..400 {
        // (The first request for a service gives it its owner.)
        call(&f.nodes[0].api, "GET", &path, None).await;
        if host.asked.load(std::sync::atomic::Ordering::SeqCst) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let owner = f.nodes.iter().position(|n| n.apps.owns(&id)).unwrap();
    let dead = f.nodes.remove(owner);
    dead.server.abort();
    dead.apps.deps.cluster.fault_kill();
    let left = &f.nodes[0];
    let mut seen: Vec<String> = Vec::new();
    for _ in 0..1000 {
        let status = call(&left.api, "GET", &path, None).await.1["status"].as_str().unwrap_or("").to_string();
        if status == "deploying" && !seen.contains(&status) {
            host.go.notify_one();
        }
        if seen.last() != Some(&status) {
            seen.push(status.clone());
        }
        if status == "active" || status == "failed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let from = seen.iter().position(|s| s == "deploying").unwrap_or_else(|| panic!("{seen:?}"));
    assert_eq!(seen[from..], ["deploying", "active"], "{seen:?}");
    assert_eq!(Fake::count(&dead.fake.counts.builds), 0, "the node that lost it built nothing");
}

/// While a service has no owner (its node died, its lease hasn't run out), a visitor and a call to
/// the API wait for the next owner, each at the first node they reached.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn whoever_comes_while_a_service_has_no_owner_waits_for_the_next() {
    let mut f = fleet(2).await;
    let (id, name) = f.image_service(&f.nodes[0], "web").await;
    let owner = f.nodes.iter().position(|n| n.apps.owns(&id)).unwrap();
    let dead = f.nodes.remove(owner);
    dead.server.abort();
    dead.apps.deps.cluster.fault_kill();
    let left = &f.nodes[0];
    assert!(!left.apps.owns(&id));
    let visit = |method: &'static str| {
        let (public, h) = (left.public.clone(), name.clone());
        async move { public.oneshot(Request::builder().method(method).uri("/").header("host", h.as_str()).body(Body::from(if method == "POST" { "hello" } else { "" })).unwrap()).await.unwrap().status() }
    };
    let path = format!("/v1/apps/services/{id}/environments/production");
    let (get, post, api) = tokio::join!(visit("GET"), visit("POST"), call(&left.api, "GET", &path, None));
    assert_eq!((get, post, api.0), (StatusCode::OK, StatusCode::OK, StatusCode::OK), "{}", api.1);
    drop(dead);
}

/// What is under way to an app through another node when the service's owner stops: an answer that
/// comes bit by bit, one that comes at the end, and an upload. Each goes on whole, and reaches the
/// app once. Whoever comes meanwhile doesn't wait for them: the service has moved.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_is_under_way_when_the_owner_stops_ends_whole() {
    let shared = Fake::new();
    let mut f = fleet_on(0, Some(shared.clone())).await;
    f.handoff = Some(Duration::from_secs(20));
    f.join("n0").await;
    f.join("n1").await;
    let (id, name) = f.image_service(&f.nodes[0], "web").await;
    let (owner, other) = f.owner_and_other(&id);
    let ask = |method: &'static str, path: &'static str, body: Body| {
        let (public, h) = (other.public.clone(), name.clone());
        async move {
            let r = public.oneshot(Request::builder().method(method).uri(path).header("host", h.as_str()).body(body).unwrap()).await.unwrap();
            let status = r.status().as_u16();
            (status, r.into_body().collect().await.map(|b| String::from_utf8_lossy(&b.to_bytes()).into_owned()).map_err(|e| e.to_string()))
        }
    };
    assert_eq!(ask("GET", "/", Body::empty()).await.0, 200);
    let slowly = futures::stream::unfold(0u8, |n| async move {
        if n == 20 {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
        Some((Ok::<_, std::io::Error>(bytes::Bytes::from(format!("{n} "))), n + 1))
    });
    let all: String = (0..20).map(|n| format!("{n} ")).collect();
    let dripped = tokio::spawn(ask("GET", "/drip/5000", Body::empty()));
    let late = tokio::spawn(ask("POST", "/sleep/5000", Body::from("work")));
    let upload = tokio::spawn(ask("POST", "/echo", Body::from_stream(slowly)));
    tokio::time::sleep(Duration::from_millis(500)).await;
    let began = std::time::Instant::now();
    let drain = tokio::spawn({
        let (cluster, server) = (owner.apps.deps.cluster.clone(), owner.server.clone());
        // Once it has left, its process ends: nothing answers there any more.
        async move {
            cluster.drain(Duration::from_secs(30)).await;
            server.abort();
        }
    });
    // The next visitor is served by the next owner, long before those have ended.
    while !other.apps.owns(&id) {
        assert!(began.elapsed() < Duration::from_secs(4), "the service moves at once");
        assert_eq!(ask("GET", "/", Body::empty()).await.0, 200);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!dripped.is_finished() && !late.is_finished() && !upload.is_finished());
    assert_eq!(dripped.await.unwrap(), (200, Ok(all.clone())));
    let (status, said) = late.await.unwrap();
    assert_eq!(status, 200, "{said:?}");
    let (status, said) = upload.await.unwrap();
    assert_eq!((status, serde_json::from_str::<Value>(&said.clone().unwrap()).unwrap()["body"].as_str()), (201, Some(all.as_str())), "{said:?}");
    drain.await.unwrap();
    assert!(began.elapsed() < Duration::from_secs(12), "it leaves once they're sent: {:?}", began.elapsed());
    for (path, all) in [("/drip/5000", "/count?of=/drip/5000"), ("/sleep/5000", "/count?of=/sleep/5000"), ("/echo", "/count?of=/echo")] {
        assert_eq!(ask("GET", all, Body::empty()).await.1.as_deref(), Ok("1"), "{path} reached the app once");
    }
}

/// An app's own answer is the answer, whatever it says: a 508, or a 503 that looks like a node's.
/// The request ran, and isn't sent to it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_an_app_answers_is_never_asked_again() {
    let f = fleet(2).await;
    let (id, name) = f.image_service(&f.nodes[0], "web").await;
    let ask = |n: &Node, method: &'static str, path: &'static str| {
        let (public, h) = (n.public.clone(), name.clone());
        async move {
            let r = public.oneshot(Request::builder().method(method).uri(path).header("host", h.as_str()).body(Body::empty()).unwrap()).await.unwrap();
            let (status, marked) = (r.status().as_u16(), r.headers().contains_key("x-roll-code-unavailable"));
            (status, marked, String::from_utf8_lossy(&r.into_body().collect().await.unwrap().to_bytes()).into_owned())
        }
    };
    let (owner, other) = f.owner_and_other(&id);
    let count = async || ask(owner, "GET", "/count").await.2.parse::<u32>().unwrap();
    assert_eq!(ask(other, "GET", "/").await.0, 200);
    for (node, path, status) in [(other, "/says/508", 508), (owner, "/says/508", 508), (other, "/says/503", 503), (owner, "/says/503", 503)] {
        let before = count().await;
        assert_eq!(ask(node, "POST", path).await, (status, false, "the app's own".into()), "{path}");
        assert_eq!(count().await, before + 1, "{path} ran once");
    }
}

/// A cron run stopped because its node lost the service wasn't canceled by anybody: the node
/// stores no end of it, and the next owner says it failed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_stopped_with_its_nodes_lease_isnt_canceled() {
    let f = fleet(2).await;
    let made = json!({ "project": f.project, "name": "nightly", "source": {"kind": "image", "image": "busybox"}, "run": {"type": "cron", "schedule": "0 3 1 1 *", "start": "work"} });
    let (st, svc) = call(&f.nodes[0].api, "POST", "/v1/apps/services", Some(made)).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production");
    let dep = svc["environments"][0]["latest"]["id"].as_str().unwrap().to_string();
    for _ in 0..1000 {
        if call(&f.nodes[0].api, "GET", &format!("{base}/deploys/{dep}"), None).await.1["status"] == "active" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let (lost, next) = f.owner_and_other(&id);
    let (st, run) = call(&lost.api, "POST", &format!("{base}/runs"), None).await;
    assert_eq!((st, run["status"].as_str()), (StatusCode::ACCEPTED, Some("running")), "{run}");
    // Its lease can't be renewed: it gives the service up, and stops the run.
    lost.apps.deps.cluster.fault_db(true);
    let path = format!("{base}/runs/{}", run["id"].as_str().unwrap());
    let mut r = run;
    for _ in 0..600 {
        if next.apps.owns(&id) {
            r = call(&next.api, "GET", &path, None).await.1;
            if r["status"] != "running" {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(r["status"], "failed", "{r}");
    let events = call(&next.api, "GET", "/v1/apps/events", None).await.1;
    assert!(events["events"].as_array().unwrap().iter().any(|e| e["kind"] == "cron.failed" && e["data"]["run"] == r["id"]), "{events}");
}

/// A node that joins takes services over (the cluster rebalances), and no visitor's request
/// fails meanwhile: a handoff moves a service with its requests still answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_joining_node_takes_services_with_no_request_failing() {
    let mut f = fleet(1).await;
    // Placement hashes each service's key: with 12, the chance that none prefers the new node
    // is 1 in 4096 (with 4 it was 1 in 16, a flaky test).
    let mut svcs = Vec::new();
    for i in 0..12 {
        svcs.push(f.image_service(&f.nodes[0], &format!("web{i}")).await);
    }
    f.join("n1").await;
    let mut failed = Vec::new();
    let (mut moved, mut moved_at) = (false, None);
    for round in 0..600 {
        for (id, h) in &svcs {
            let req = Request::builder().uri("/").header("host", h.as_str()).body(Body::empty()).unwrap();
            let resp = f.nodes[round % 2].public.clone().oneshot(req).await.unwrap();
            let st = resp.status();
            if st != StatusCode::OK {
                let body = String::from_utf8_lossy(&resp.into_body().collect().await.unwrap().to_bytes()).to_string();
                let why = body.split("<h1>").nth(1).and_then(|t| t.split("</p>").next()).unwrap_or("").chars().filter(|c| !c.is_control()).collect::<String>();
                failed.push((round, id.clone(), st, why));
            }
        }
        moved = svcs.iter().any(|(id, _)| f.nodes[1].apps.deps.cluster.owns(&apps_control::lease_key(id)));
        if moved && round >= *moved_at.get_or_insert(round) + 5 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(moved, "the new node took at least one service");
    assert!(failed.is_empty(), "requests failed during the handoff: {failed:?}");
}

/// A cron service whose owner dies keeps its schedule on the node that takes it over, and its
/// runs run there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cron_service_runs_on_the_node_that_takes_it_over() {
    let mut f = fleet(2).await;
    let via = &f.nodes[0];
    let (st, svc) = call(&via.api, "POST", "/v1/apps/services", Some(json!({ "project": f.project, "name": "nightly", "source": {"kind": "image", "image": "busybox"}, "run": {"type": "cron", "schedule": "0 3 * * *"}, "variables": {"FAKE_EXIT": "0"} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production");
    let dep = svc["environments"][0]["latest"]["id"].as_str().unwrap().to_string();
    for _ in 0..1000 {
        if call(&via.api, "GET", &format!("{base}/deploys/{dep}"), None).await.1["status"] == "active" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let key = apps_control::lease_key(&id);
    let owner = f.nodes.iter().position(|n| n.apps.deps.cluster.owns(&key)).unwrap();
    // A run the owner was in the middle of when it died.
    let (sid, d) = (id.clone(), dep.clone());
    let orphan = f.nodes[owner].apps.db(move |s| s.start_run(&apps_control::model::new_id("run"), &sid, "production", &d, 3_600_000, 1)).await.unwrap();
    let dead = f.nodes.remove(owner);
    dead.server.abort();
    dead.apps.deps.cluster.fault_kill();
    let left = &f.nodes[0];
    let mut env = Value::Null;
    // Taken over: the lease, the schedule, and the dead owner's run failed (the takeover's
    // resume does that a moment after the lease; a run started before it would be skipped).
    let orphan_failed = |runs: &Value| runs.as_array().is_some_and(|a| a.iter().any(|r| r["id"] == orphan.id.as_str() && r["status"] == "failed"));
    for _ in 0..300 {
        env = call(&left.api, "GET", &base, None).await.1;
        if left.apps.deps.cluster.owns(&key) && env["next_run_at"].is_i64() && orphan_failed(&call(&left.api, "GET", &format!("{base}/runs"), None).await.1) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(left.apps.deps.cluster.owns(&key) && env["next_run_at"].is_i64(), "its schedule moved: {env}");
    let made = apps_control::runtime::fake::Fake::count(&left.fake.counts.creates);
    let (st, run) = call(&left.api, "POST", &format!("{base}/runs"), None).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{run}");
    let mut last = Value::Null;
    for _ in 0..500 {
        last = call(&left.api, "GET", &format!("{base}/runs"), None).await.1[0].clone();
        if last["status"] != "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!((last["status"].as_str(), last["exit_code"].as_i64()), (Some("succeeded"), Some(0)), "{last}");
    assert!(apps_control::runtime::fake::Fake::count(&left.fake.counts.creates) > made, "the run's container was made on the node left");
    // The dead owner's run failed, said so, and didn't hold the schedule back (not skipped).
    let runs = call(&left.api, "GET", &format!("{base}/runs"), None).await.1;
    let o = runs.as_array().unwrap().iter().find(|r| r["id"] == orphan.id.as_str()).cloned().unwrap_or_default();
    assert_eq!(o["status"], "failed", "{runs}");
    let events = call(&left.api, "GET", "/v1/apps/events", None).await.1;
    assert!(events["events"].as_array().unwrap().iter().any(|e| e["kind"] == "cron.failed" && e["data"]["run"] == orphan.id.as_str()), "{events}");
    drop(dead);
}

/// Only a node reaches a service through another node's route for public traffic: a visitor
/// who calls it, or who puts roll's headers on a request another product forwards (an API
/// call), gets no app and no way past a private environment's access.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_visitor_cant_reach_a_service_through_the_internal_route() {
    let f = fleet(2).await;
    let (id, _) = f.image_service(&f.nodes[0], "web").await;
    let (owner, other) = f.owner_and_other(&id);
    let base = format!("/v1/apps/services/{id}/environments/production");
    assert_eq!(call(&owner.api, "PUT", &base, Some(json!({"access": {"token": "private-token-0123456789"}}))).await.0, StatusCode::OK);
    let target = format!("{id}/production");
    // Straight at the owner's route, unsigned.
    let direct = reqwest::Client::new().get(format!("http://{}/internal/apps/public", owner.addr)).header("x-roll-apps-target", &target).header("x-roll-apps-uri", "/").header("x-roll-via-site", "1").send().await.unwrap();
    assert_eq!(direct.status().as_u16(), 401, "only a node's signed request gets in");
    // Only that route: any other path no route has is still the API's 404, not the check's 401
    // (a layer on the merged router would wrap its fallback too).
    let other_path = reqwest::Client::new().get(format!("http://{}/v1/nothing/here", owner.addr)).send().await.unwrap();
    assert_eq!(other_path.status().as_u16(), 404);
    // On an API call another node forwards to the owner: answered by the API, not the app.
    // (Before 2026-11-14's fix the owner trusted these as plain headers on any forward.)
    let (st, env) = call_with(&other.api, &base, &[("x-roll-apps-target", &target), ("x-roll-apps-uri", "/"), ("x-roll-via-site", "1"), ("x-roll-apps-public", "1"), ("x-roll-rewrite-to", &target)]).await;
    assert_eq!(st, StatusCode::OK);
    assert!(env["name"] == "production" && env.get("instance").is_none(), "the API's answer: {env}");
}

async fn call_with(r: &axum::Router, path: &str, headers: &[(&str, &str)]) -> (StatusCode, Value) {
    let mut req = Request::builder().uri(path);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let resp = r.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap();
    let status = resp.status();
    (status, serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
}

/// On a runtime the nodes share (Fargate, one host's Docker), the node that takes a dead owner's
/// service over keeps its instance running: the next visitor gets the same instance, nothing
/// made or started again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_takeover_keeps_the_instances_the_dead_owner_ran() {
    let shared = Fake::new();
    let mut f = fleet_on(2, Some(shared.clone())).await;
    let (id, h) = f.image_service(&f.nodes[0], "web").await;
    let visit = |n: &Node| {
        let (public, h) = (n.public.clone(), h.clone());
        async move {
            let resp = public.oneshot(Request::builder().uri("/").header("host", h.as_str()).body(Body::empty()).unwrap()).await.unwrap();
            (resp.status(), serde_json::from_slice::<Value>(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
        }
    };
    let (st, before) = visit(&f.nodes[0]).await;
    assert_eq!(st, StatusCode::OK, "{before}");
    let key = apps_control::lease_key(&id);
    let owner = f.nodes.iter().position(|n| n.apps.deps.cluster.owns(&key)).unwrap();
    let dead = f.nodes.remove(owner);
    dead.server.abort();
    dead.apps.deps.cluster.fault_kill();
    // Its loops stop too: a dead process tends nothing (here it would stop what it ran).
    dead.apps.shutdown().await;
    let (creates, starts) = (Fake::count(&shared.counts.creates), Fake::count(&shared.counts.starts));
    let left = &f.nodes[0];
    let mut after = Value::Null;
    for _ in 0..300 {
        let (st, body) = visit(left).await;
        if st == StatusCode::OK && left.apps.deps.cluster.owns(&key) {
            after = body;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(after["instance"], before["instance"], "the same instance answers: {after}");
    assert_eq!((Fake::count(&shared.counts.creates), Fake::count(&shared.counts.starts)), (creates, starts), "nothing made or started again: {:?}", shared.instances(&id));
    drop(dead);
}

/// On a runtime the nodes share, a handoff (a node joining) moves services with their
/// instances: the old owner lets them go, the new one keeps them, nothing new is made and no
/// request fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_handoff_on_a_shared_runtime_keeps_the_instances() {
    let shared = Fake::new();
    let mut f = fleet_on(1, Some(shared.clone())).await;
    let mut svcs = Vec::new();
    for i in 0..12 {
        svcs.push(f.image_service(&f.nodes[0], &format!("web{i}")).await);
    }
    // Each awake (one instance each).
    for (_, h) in &svcs {
        let req = Request::builder().uri("/").header("host", h.as_str()).body(Body::empty()).unwrap();
        assert_eq!(f.nodes[0].public.clone().oneshot(req).await.unwrap().status(), StatusCode::OK);
    }
    let made = Fake::count(&shared.counts.creates);
    f.join("n1").await;
    let mut failed = Vec::new();
    let (mut moved, mut moved_at) = (Vec::new(), None);
    for round in 0..600 {
        for (id, h) in &svcs {
            let req = Request::builder().uri("/").header("host", h.as_str()).body(Body::empty()).unwrap();
            let st = f.nodes[round % 2].public.clone().oneshot(req).await.unwrap().status();
            if st != StatusCode::OK {
                failed.push((round, id.clone(), st));
            }
        }
        moved = svcs.iter().filter(|(id, _)| f.nodes[1].apps.deps.cluster.owns(&apps_control::lease_key(id))).map(|(id, _)| id.clone()).collect();
        if !moved.is_empty() && round >= *moved_at.get_or_insert(round) + 5 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(!moved.is_empty(), "the new node took at least one service");
    assert!(failed.is_empty(), "requests failed during the handoff: {failed:?}");
    assert_eq!(Fake::count(&shared.counts.creates), made, "the moved services kept their instances: {:?}", moved.iter().map(|m| shared.instances(m)).collect::<Vec<_>>());
    // The node it left doesn't take them back (a request that reached it as the service moved).
    let id = &moved[0];
    assert!(f.nodes[0].apps.load_live(id, "production").await.is_err());
    let req = Request::builder().uri("/").header("host", svcs.iter().find(|(s, _)| s == id).unwrap().1.as_str()).body(Body::empty()).unwrap();
    assert_eq!(f.nodes[1].public.clone().oneshot(req).await.unwrap().status(), StatusCode::OK);
    assert_eq!(Fake::count(&shared.counts.creates), made, "the new owner still has its instance");
}

/// One roll stream every node reads, as the broker's group leases do: a partition held by a
/// consumer that read within the last moment, committed offsets shared.
#[derive(Default)]
struct SharedStream {
    records: parking_lot::Mutex<Vec<StreamRecord>>,
    committed: parking_lot::Mutex<std::collections::HashMap<i32, i64>>,
    /// Partition → (consumer, when it last read).
    held: parking_lot::Mutex<std::collections::HashMap<i32, (String, std::time::Instant)>>,
}

#[async_trait::async_trait]
impl Resources for SharedStream {
    async fn link_vars(&self, kind: apps_control::model::LinkKind, _ref: &str) -> anyhow::Result<Vec<(String, String)>> {
        anyhow::bail!("no {}", kind.as_str())
    }
    async fn read_group(&self, _stream: &str, _topic: &str, _group: &str, consumer: &str, _wait_ms: u64, limit: usize) -> anyhow::Result<Vec<StreamRecord>> {
        let next: Vec<StreamRecord> = {
            let committed = self.committed.lock();
            let mut held = self.held.lock();
            let now = std::time::Instant::now();
            let mut mine = |p: i32| {
                let h = held.entry(p).or_insert_with(|| (consumer.to_string(), now));
                // A consumer that stopped reading lets its partitions go (the broker's lease).
                if h.0 != consumer && now.duration_since(h.1) > Duration::from_millis(300) {
                    *h = (consumer.to_string(), now);
                }
                if h.0 == consumer {
                    h.1 = now;
                }
                h.0 == consumer
            };
            self.records.lock().iter().filter(|r| r.offset >= committed.get(&r.partition).copied().unwrap_or(0) && mine(r.partition)).take(limit).cloned().collect()
        };
        if next.is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(next)
    }
    async fn commit(&self, _stream: &str, _topic: &str, _group: &str, _consumer: &str, partition: i32, offset: i64) -> anyhow::Result<()> {
        let mut c = self.committed.lock();
        let e = c.entry(partition).or_default();
        *e = (*e).max(offset);
        Ok(())
    }
}

/// `run.push` across a takeover: the owner delivers, dies, and records that come after reach the
/// app only from the node that took the service over (the dead node's loops end with its lease),
/// every one committed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pushed_stream_is_delivered_by_the_node_that_takes_the_service_over() {
    let stream = Arc::new(SharedStream::default());
    let record = |offset: i64| StreamRecord { partition: 0, offset, timestamp: 1, value: Some(format!("r{offset}").into_bytes()), ..Default::default() };
    stream.records.lock().extend((0..3).map(record));
    let mut f = fleet_on(0, None).await;
    f.resources = Some(stream.clone());
    f.join("n0").await;
    f.join("n1").await;
    f.ws.place(roll_workspace::Scope::All, &f.project, roll_workspace::Kind::Stream, "st_ag2345678abc", 0.0, 0.0).unwrap();
    let via = &f.nodes[0];
    let push = json!([{ "stream": "st_ag2345678abc", "topic": "orders", "group": "web", "path": "/events", "max_in_flight": 1 }]);
    let (st, svc) = call(&via.api, "POST", "/v1/apps/services", Some(json!({ "project": f.project, "name": "web", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 80, "push": push} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let dep = svc["environments"][0]["latest"]["id"].as_str().unwrap().to_string();
    for _ in 0..1000 {
        if call(&via.api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys/{dep}"), None).await.1["status"] == "active" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let key = apps_control::lease_key(&id);
    let committed = |n: i64| stream.committed.lock().get(&0).copied().unwrap_or(0) >= n;
    for _ in 0..400 {
        for n in &f.nodes {
            n.apps.cron_pass(code_sql::now_ms()).await;
        }
        if committed(3) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    if !committed(3) {
        let logs: Vec<String> = f.nodes.iter().flat_map(|n| n.apps.logs.follow(&format!("env:{id}/production"), 50).0.into_iter().map(|l| l.text)).collect();
        let env = call(&via.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None).await.1;
        panic!("the owner delivered nothing: {:?}\nlog {logs:?}\nenv active {} latest {}", stream.committed.lock(), env["active"], env["latest"]["status"]);
    }
    let owner = f.nodes.iter().position(|n| n.apps.deps.cluster.owns(&key)).unwrap();
    let dead = f.nodes.remove(owner);
    dead.server.abort();
    dead.apps.deps.cluster.fault_kill();
    stream.records.lock().extend((3..6).map(record));
    let left = &f.nodes[0];
    for _ in 0..600 {
        left.apps.cron_pass(code_sql::now_ms()).await;
        if committed(6) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(left.apps.deps.cluster.owns(&key) && committed(6), "taken over and delivered: {:?}", stream.committed.lock());
    let got = |n: &Node| n.apps.logs.follow(&format!("env:{id}/production"), 500).0.into_iter().map(|l| l.text).filter(|t| t.starts_with("got event")).collect::<Vec<_>>();
    let (theirs, mine) = (got(&dead), got(left));
    for o in 3..6 {
        let want = format!("got event orders/0/{o} ");
        assert!(mine.iter().any(|t| t.starts_with(&want)), "{want}: {mine:?}");
        assert!(!theirs.iter().any(|t| t.starts_with(&want)), "the dead node delivered {want}: {theirs:?}");
    }
    drop(dead);
}

/// A product that gives each link a key of its own, and may be away, or not answer, when one is to be ended.
#[derive(Default)]
struct Keys {
    made: std::sync::atomic::AtomicUsize,
    alive: parking_lot::Mutex<std::collections::BTreeSet<String>>,
    away: std::sync::atomic::AtomicBool,
    silent: std::sync::atomic::AtomicBool,
    /// Done with what the next link is given, before it's given.
    first: parking_lot::Mutex<Option<First>>,
}

type First = Box<dyn FnOnce(&apps_control::integrations::Minted) + Send>;

#[async_trait::async_trait]
impl Resources for Keys {
    async fn link_vars(&self, _: apps_control::model::LinkKind, _: &str) -> anyhow::Result<Vec<(String, String)>> {
        Ok(vec![("ELASTICSEARCH_URL".into(), "https://logs.search.roll.test".into())])
    }
    async fn link(&self, _: apps_control::model::LinkKind, _: &str, _: &str, _: &apps_control::integrations::LinkOptions) -> anyhow::Result<Option<apps_control::integrations::Minted>> {
        let key = format!("key-{}", self.made.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
        self.alive.lock().insert(key.clone());
        let minted = apps_control::integrations::Minted { vars: vec![("ELASTICSEARCH_API_KEY".into(), format!("{key}-secret"))], kept: key };
        if let Some(first) = self.first.lock().take() {
            first(&minted);
        }
        Ok(Some(minted))
    }
    async fn unlink(&self, _: apps_control::model::LinkKind, _: &str, kept: &str) -> anyhow::Result<()> {
        if self.silent.load(std::sync::atomic::Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        anyhow::ensure!(!self.away.load(std::sync::atomic::Ordering::SeqCst), "the product is away");
        self.alive.lock().remove(kept);
        Ok(())
    }
}

impl Keys {
    fn alive(&self) -> Vec<String> {
        self.alive.lock().iter().cloned().collect()
    }
}

/// Fleet, product, service id and the path of its link, which is made.
async fn linked(nodes: usize) -> (Fleet, Arc<Keys>, String, String) {
    let keys = Arc::new(Keys::default());
    let mut f = fleet_on(0, None).await;
    f.resources = Some(keys.clone());
    for i in 0..nodes {
        f.join(&format!("n{i}")).await;
    }
    let (st, svc) = call(&f.nodes[0].api, "POST", "/v1/apps/services", Some(json!({ "project": f.project, "name": "web", "source": {"kind": "image", "image": "nginx:1.27"}, "run": {"port": 80} }))).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let path = format!("/v1/apps/services/{id}/links/search/logs");
    let (st, l) = call(&f.nodes[0].api, "PUT", &path, Some(json!({}))).await;
    assert_eq!((st, keys.alive()), (StatusCode::OK, vec!["key-0".to_string()]), "{l}");
    (f, keys, id, path)
}

const HOUR: i64 = 3_600_000;

/// Unlinked while the product is away, and linked again meanwhile: the old key ends once the product is back, though the node
/// that had the service is gone and nobody calls it, and the new one stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unlinked_key_ends_once_its_product_is_back_and_the_new_one_stays() {
    let (mut f, keys, id, path) = linked(2).await;
    keys.away.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(call(&f.nodes[0].api, "DELETE", &path, None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(call(&f.nodes[0].api, "PUT", &path, Some(json!({}))).await.0, StatusCode::OK);
    assert_eq!(keys.alive(), ["key-0", "key-1"]);
    let key = apps_control::lease_key(&id);
    let owner = f.nodes.iter().position(|n| n.apps.deps.cluster.owns(&key)).unwrap();
    let dead = f.nodes.remove(owner);
    dead.server.abort();
    dead.apps.deps.cluster.fault_kill();
    keys.away.store(false, std::sync::atomic::Ordering::SeqCst);
    let left = &f.nodes[0];
    for _ in 0..400 {
        left.apps.revoke_pass(code_sql::now_ms() + 2 * HOUR).await;
        if keys.alive().len() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(keys.alive(), ["key-1"]);
    assert!(!left.apps.deps.cluster.owns(&key), "nobody had to take the service for it");
}

/// The service is deleted for good while the product is away: its project hears after an hour, once, and the key ends later.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deleted_services_key_ends_too_and_its_project_hears() {
    let (f, keys, id, _) = linked(1).await;
    let got = Arc::new(parking_lot::Mutex::new(Vec::<Value>::new()));
    let g = got.clone();
    let router = axum::Router::new().route("/hook", axum::routing::post(move |axum::Json(b): axum::Json<Value>| async move { g.lock().push(b) }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await });
    let n = &f.nodes[0];
    let (st, t) = call(&n.api, "POST", &format!("/v1/apps/projects/{}/notifications", f.project), Some(json!({ "url": format!("http://{at}/hook"), "events": ["link.revoke_failed"] }))).await;
    assert!(st.is_success(), "{t}");
    keys.away.store(true, std::sync::atomic::Ordering::SeqCst);
    for _ in 0..2 {
        assert_eq!(call(&n.api, "DELETE", &format!("/v1/apps/services/{id}"), None).await.0, StatusCode::NO_CONTENT);
    }
    assert_eq!(call(&n.api, "GET", &format!("/v1/apps/services/{id}"), None).await.0, StatusCode::NOT_FOUND);
    let now = code_sql::now_ms();
    for h in 1..=3 {
        n.apps.revoke_pass(now + 2 * h * HOUR).await;
    }
    assert_eq!(keys.alive(), ["key-0"]);
    for _ in 0..400 {
        if !got.lock().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let said = got.lock().clone();
    assert_eq!(said.len(), 1, "once: {said:?}");
    assert!(said[0].to_string().contains(&id) && said[0].to_string().contains("search logs") && !said[0].to_string().contains("key-0"), "which, and never the key: {}", said[0]);
    keys.away.store(false, std::sync::atomic::Ordering::SeqCst);
    n.apps.revoke_pass(now + 9 * HOUR).await;
    assert!(keys.alive().is_empty());
}

/// Whoever unlinks goes away while the product doesn't answer: nobody else tries just then, and it ends minutes later.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_unlink_nobody_waits_for_is_finished() {
    let (f, keys, id, path) = linked(1).await;
    keys.silent.store(true, std::sync::atomic::Ordering::SeqCst);
    let (api, p) = (f.nodes[0].api.clone(), path.clone());
    let asked = tokio::spawn(async move { call(&api, "DELETE", &p, None).await });
    let links = format!("/v1/apps/services/{id}/links");
    for _ in 0..400 {
        if call(&f.nodes[0].api, "GET", &links, None).await.1 == json!([]) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!asked.is_finished());
    asked.abort();
    keys.silent.store(false, std::sync::atomic::Ordering::SeqCst);
    let now = code_sql::now_ms();
    f.nodes[0].apps.revoke_pass(now).await;
    assert_eq!(keys.alive(), ["key-0"], "it's claimed");
    f.nodes[0].apps.revoke_pass(now + 301_000).await;
    assert!(keys.alive().is_empty());
}

/// A service goes to another owner while the product is away: who gets it hears nothing of what its old owner used, and the
/// old owner does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_moved_services_old_key_is_its_old_owners_to_hear_of() {
    let (f, keys, id, _) = linked(1).await;
    let n = &f.nodes[0];
    let theirs = f.ws.create("usr_bob", "theirs", "", None).unwrap().id;
    let got = Arc::new(parking_lot::Mutex::new(Vec::<(String, Value)>::new()));
    let g = got.clone();
    let router = axum::Router::new().route("/{to}", axum::routing::post(move |axum::extract::Path(to): axum::extract::Path<String>, axum::Json(b): axum::Json<Value>| async move { g.lock().push((to, b)) }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await });
    for (p, to) in [(&f.project, "old"), (&theirs, "new")] {
        let (st, t) = call(&n.api, "POST", &format!("/v1/apps/projects/{p}/notifications"), Some(json!({ "url": format!("http://{at}/{to}"), "events": ["link.revoke_failed"] }))).await;
        assert!(st.is_success(), "{t}");
    }
    keys.away.store(true, std::sync::atomic::Ordering::SeqCst);
    let (_, t) = call(&n.api, "POST", &format!("/v1/apps/services/{id}/transfer"), Some(json!({ "project": theirs }))).await;
    let (st, moved) = call(&n.api, "POST", &format!("/v1/apps/transfers/{}/accept", t["id"].as_str().unwrap_or_else(|| panic!("{t}"))), None).await;
    assert_eq!(st, StatusCode::OK, "{moved}");
    let now = code_sql::now_ms();
    for h in 1..=2 {
        n.apps.revoke_pass(now + 2 * h * HOUR).await;
    }
    for _ in 0..400 {
        if !got.lock().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(got.lock().iter().map(|(to, _)| to.as_str()).collect::<Vec<_>>(), ["old"], "{:?}", got.lock());
    let (_, act) = call(&n.api, "GET", &format!("/v1/apps/services/{id}/activity"), None).await;
    assert!(!act.to_string().contains("revoke_failed"), "{act}");
    keys.away.store(false, std::sync::atomic::Ordering::SeqCst);
    n.apps.revoke_pass(now + 9 * HOUR).await;
    assert!(keys.alive().is_empty());
}

/// The write that gives a link its new key is done, and its answer is lost: the caller is told of an error, the key the link has
/// now stays, and the one it had ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_key_the_link_took_stays_though_the_write_failed_unlink_nobody() {
    let (f, keys, id, path) = linked(1).await;
    let s = Store::new(f.db.clone(), Sealer::new("0123456789abcdef0123456789abcdef").unwrap()).unwrap();
    let sid = id.clone();
    *keys.first.lock() = Some(Box::new(move |new| {
        s.swap_link_minted(&sid, apps_control::model::LinkKind::Search, "logs", "key-0", new, "{}").unwrap();
    }));
    let n = &f.nodes[0];
    let (st, e) = call(&n.api, "PUT", &path, Some(json!({ "indices": ["a"], "access": "read" }))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{e}");
    n.apps.revoke_pass(code_sql::now_ms() + HOUR).await;
    assert_eq!(keys.alive(), ["key-1"]);
    // One that no link took goes.
    let (st, l) = call(&n.api, "PUT", &path, Some(json!({ "indices": ["a"], "access": "read" }))).await;
    assert_eq!((st, keys.alive()), (StatusCode::OK, vec!["key-2".to_string()]), "{l}");
}

/// Buckets and search clusters that give each drain a key of its own, and may be away when one is to be ended.
#[derive(Default)]
struct DrainKeys {
    made: std::sync::atomic::AtomicUsize,
    alive: parking_lot::Mutex<std::collections::BTreeSet<String>>,
    away: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl Resources for DrainKeys {
    async fn link_vars(&self, _: apps_control::model::LinkKind, r#ref: &str) -> anyhow::Result<Vec<(String, String)>> {
        let at = "http://127.0.0.1:9";
        Ok(vec![("S3_BUCKET".into(), r#ref.into()), ("AWS_ENDPOINT_URL".into(), at.into()), ("ELASTICSEARCH_URL".into(), at.into())])
    }
    async fn link(&self, _: apps_control::model::LinkKind, _: &str, _: &str, _: &apps_control::integrations::LinkOptions) -> anyhow::Result<Option<apps_control::integrations::Minted>> {
        let key = format!("key-{}", self.made.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
        self.alive.lock().insert(key.clone());
        Ok(Some(apps_control::integrations::Minted { vars: vec![("AWS_ACCESS_KEY_ID".into(), key.clone()), ("AWS_SECRET_ACCESS_KEY".into(), "s".into()), ("ELASTICSEARCH_API_KEY".into(), "k".into())], kept: key }))
    }
    async fn log_stream(&self, _: &str, _: &str, _: u32) -> anyhow::Result<()> {
        Ok(())
    }
    async fn metric_stream(&self, _: &str, _: &str, _: u32) -> anyhow::Result<()> {
        Ok(())
    }
    async fn unlink(&self, _: apps_control::model::LinkKind, _: &str, kept: &str) -> anyhow::Result<()> {
        anyhow::ensure!(!self.away.load(std::sync::atomic::Ordering::SeqCst), "the product is away");
        self.alive.lock().remove(kept);
        Ok(())
    }
}

/// No `what` of a drain from now on, until what this gives is called.
fn refuse(db: &code_sql::Db, what: &str) -> impl FnOnce() {
    let (made, gone) = match db.backend() {
        code_sql::Backend::Sqlite => (format!("CREATE TRIGGER refused BEFORE {what} ON log_drains BEGIN SELECT RAISE(ABORT, 'not now'); END"), "DROP TRIGGER refused"),
        code_sql::Backend::Postgres => (
            format!("CREATE FUNCTION refused() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RAISE EXCEPTION ''not now''; END'; CREATE TRIGGER refused BEFORE {what} ON log_drains FOR EACH ROW EXECUTE FUNCTION refused()"),
            "DROP TRIGGER refused ON log_drains; DROP FUNCTION refused()",
        ),
    };
    let ddl = |sql: &str| db.write(|c| c.execute_batch(sql)).unwrap();
    ddl(&made);
    let db = db.clone();
    move || db.write(|c| c.execute_batch(gone)).unwrap()
}

/// A drain that can't be kept, while its bucket's product is away: the key made for it ends once that is back. A drain's own
/// key stays for as long as the drain is there.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_key_no_drain_got_ends_and_a_drains_own_stays() {
    const HOUR: i64 = 3_600_000;
    let keys = Arc::new(DrainKeys::default());
    let mut f = fleet_on(0, None).await;
    f.resources = Some(keys.clone());
    f.join("n0").await;
    f.ws.place(roll_workspace::Scope::All, &f.project, roll_workspace::Kind::Bucket, "logs", 0.0, 0.0).unwrap();
    let n = &f.nodes[0];
    let alive = || keys.alive.lock().iter().cloned().collect::<Vec<_>>();
    let drains = format!("/v1/apps/projects/{}/drains", f.project);
    let none_kept = refuse(&f.db, "INSERT");
    keys.away.store(true, std::sync::atomic::Ordering::SeqCst);
    let (st, e) = call(&n.api, "POST", &drains, Some(json!({ "bucket": "logs" }))).await;
    assert!(st.is_server_error() && alive() == ["key-0"], "{st} {e}");
    keys.away.store(false, std::sync::atomic::Ordering::SeqCst);
    let now = code_sql::now_ms();
    n.apps.retired_drain_keys_pass(now + HOUR).await;
    assert!(alive().is_empty(), "{:?}", alive());

    none_kept();
    let (st, d) = call(&n.api, "POST", &drains, Some(json!({ "bucket": "logs" }))).await;
    assert!(st.is_success(), "{d}");
    n.apps.retired_drain_keys_pass(now + 2 * HOUR).await;
    assert_eq!(alive(), ["key-1"], "the drain has it");
    assert!(call(&n.api, "DELETE", &format!("{drains}/{}", d["id"].as_str().unwrap()), None).await.0.is_success());
    assert!(alive().is_empty());
}

/// The same for a search cluster's, which come two ways: with a new drain, and in place of a drain's own when that gets a metrics
/// stream. The one it had ends then, and the one nobody got ends too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_search_drains_keys_end_when_no_drain_has_them() {
    const HOUR: i64 = 3_600_000;
    let keys = Arc::new(DrainKeys::default());
    let mut f = fleet_on(0, None).await;
    f.resources = Some(keys.clone());
    f.join("n0").await;
    f.ws.place(roll_workspace::Scope::All, &f.project, roll_workspace::Kind::Search, "logs", 0.0, 0.0).unwrap();
    let n = &f.nodes[0];
    let alive = || keys.alive.lock().iter().cloned().collect::<Vec<_>>();
    let away = |on: bool| keys.away.store(on, std::sync::atomic::Ordering::SeqCst);
    let drains = format!("/v1/apps/projects/{}/drains", f.project);
    let now = code_sql::now_ms();

    // A drain that can't be kept.
    let none_kept = refuse(&f.db, "INSERT");
    away(true);
    let (st, e) = call(&n.api, "POST", &drains, Some(json!({ "search": "logs", "metrics": false }))).await;
    assert!(st.is_server_error() && alive() == ["key-0"], "{st} {e}");
    away(false);
    n.apps.retired_drain_keys_pass(now + HOUR).await;
    assert!(alive().is_empty(), "{:?}", alive());
    none_kept();
    let (st, d) = call(&n.api, "POST", &drains, Some(json!({ "search": "logs", "metrics": false }))).await;
    assert!(st.is_success(), "{d}");
    let drain = format!("{drains}/{}", d["id"].as_str().unwrap());

    // One that can't be given its new key keeps the one it has.
    let none_changed = refuse(&f.db, "UPDATE OF metrics_stream");
    away(true);
    let (st, e) = call(&n.api, "PATCH", &drain, Some(json!({ "metrics": true }))).await;
    assert!(st.is_server_error() && alive() == ["key-1", "key-2"], "{st} {e} {:?}", alive());
    away(false);
    n.apps.retired_drain_keys_pass(now + 2 * HOUR).await;
    assert_eq!(alive(), ["key-1"], "the drain has it still");
    none_changed();
    let (st, e) = call(&n.api, "PATCH", &drain, Some(json!({ "metrics": true }))).await;
    assert!(st.is_success(), "{e}");
    n.apps.retired_drain_keys_pass(now + 3 * HOUR).await;
    assert_eq!(alive(), ["key-3"], "the new one, and not the one before");
    assert!(call(&n.api, "DELETE", &drain, None).await.0.is_success());
    assert!(alive().is_empty(), "{:?}", alive());
}

/// A node keeps what it made of a picture of another node's service, whose owner says that it's everyone's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_picture_is_kept_at_the_node_that_was_asked() {
    let f = fleet(2).await;
    let (id, h) = f.image_service(&f.nodes[0], "pics").await;
    let (owner, other) = f.owner_and_other(&id);
    let mut how = Vec::new();
    for n in [other, other, owner, owner] {
        let r = Request::builder().uri("/__roll/image?url=/portraits/a%3Fh%3Dcache-control:public&w=640&f=png").header("host", h.as_str()).body(Body::empty()).unwrap();
        let r = n.public.clone().oneshot(r).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        how.push(r.headers()["x-roll-image"].to_str().unwrap().to_string());
    }
    assert_eq!(how, ["miss", "hit", "miss", "hit"]);
}
