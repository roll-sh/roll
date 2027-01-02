//! roll search on a roll-cluster fleet, nodes in one process (docs/search/architecture.md, "On
//! the fleet"): one catalog, one object store, one membership backend. A cluster is served by
//! the holder of its lease; any node's REST front takes its requests; a drain hands it over with
//! every acknowledged write; an idle cluster's lease is given up.

use roll_cluster::{Cluster, ClusterConfig, Memory, MemoryStore};
use search_control::{Control, SearchConfig};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

const SECRET: &str = "0123456789abcdef0123456789abcdef";

#[path = "control/grpc.rs"]
mod grpc;
use base64::Engine as _;
use grpc::grpc;

struct Node {
    control: Arc<Control>,
    cluster: Arc<Cluster>,
    api: String,
    rest: String,
    /// What the node's handlers put in roll's audit log (roll-access's, behind the real gate).
    events: Arc<Events>,
    /// roll streams on the node, when it runs them ([`StreamsFleet`]).
    broker: Option<Arc<stream_broker::Broker>>,
    _home: tempfile::TempDir,
}

/// roll's audit log as this test's gate stand-in hands it to products ([`gate`]).
#[derive(Default)]
struct Events(parking_lot::Mutex<Vec<(roll_auth::Actor, roll_auth::ProductEvent)>>);

impl roll_auth::AuditLog for Events {
    fn record(&self, by: &roll_auth::Actor, e: roll_auth::ProductEvent) {
        self.0.lock().push((by.clone(), e));
    }
}

async fn node(id: &str, leases: &MemoryStore, objects: &search_store::Objects, catalog: &Arc<search_control::store::Store>) -> Node {
    node_with(id, leases, objects, catalog, |_| {}).await
}

/// roll streams on the fleet beside search, as rolld runs both on a node: every node's broker on
/// one streams catalog and one object store, sharing the node's membership and API port.
struct StreamsFleet {
    db: code_sql::Db,
    base: stream_broker::Config,
    _dir: tempfile::TempDir,
}

impl StreamsFleet {
    fn new() -> StreamsFleet {
        let dir = tempfile::tempdir().unwrap();
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("streams.db")), "streams").unwrap();
        StreamsFleet { db, base: stream_broker::Config::local(dir.path().to_path_buf()), _dir: dir }
    }
}

/// No Kafka connection reaches these nodes (the connector reads over HTTP).
struct NoSplice;

impl stream_broker::fleet::Splicer for NoSplice {
    fn connect(&self, _: &roll_cluster::Node, _: stream_broker::fleet::Hop) -> futures::future::BoxFuture<'static, std::io::Result<Box<dyn stream_broker::fleet::Io>>> {
        Box::pin(async { Err(std::io::Error::other("no Kafka connections in this test")) })
    }
}

/// [`node`] with `f` applied to its config.
async fn node_with(id: &str, leases: &MemoryStore, objects: &search_store::Objects, catalog: &Arc<search_control::store::Store>, f: impl FnOnce(&mut SearchConfig)) -> Node {
    node_full(id, leases, objects, catalog, f, None).await
}

/// [`node_with`], running roll streams too when `streams` is given: its records route is what
/// `roll_stream` connectors read, in process as rolld wires it, roll-access letting the operator
/// read every stream.
async fn node_full(id: &str, leases: &MemoryStore, objects: &search_store::Objects, catalog: &Arc<search_control::store::Store>, f: impl FnOnce(&mut SearchConfig), streams: Option<&StreamsFleet>) -> Node {
    let home = tempfile::tempdir().unwrap();
    let api_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", api_listener.local_addr().unwrap());
    let mut cc = ClusterConfig::for_tests(id, api.clone(), SECRET.as_bytes());
    // A cluster's unload (a flush) fits in a handoff.
    cc.handoff_timeout = Duration::from_secs(10);
    let backend: Box<dyn roll_cluster::Backend> = Box::new(Memory::new(leases.clone()));
    let cluster = tokio::task::spawn_blocking(move || Cluster::join(backend, cc)).await.unwrap().unwrap();
    let rest_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rest = format!("http://{}", rest_listener.local_addr().unwrap());
    let mut cfg = SearchConfig::local(home.path().to_path_buf());
    cfg.node_name = id.into();
    cfg.http_port = rest_listener.local_addr().unwrap().port();
    cfg.sync_objects = true;
    cfg.gc_interval = None;
    f(&mut cfg);
    let control = Control::with_catalog(cfg, objects.clone(), catalog.clone()).await.unwrap();
    control.join(cluster.clone()).unwrap();
    let events = Arc::new(Events::default());
    let mut router = search_control::api::router(control.clone())
        .merge(search_control::cluster::internal_router(control.clone(), cluster.clone()))
        .layer(axum::middleware::from_fn_with_state(events.clone(), gate))
        .layer(axum::middleware::from_fn_with_state(cluster.clone(), roll_cluster::accept_forwarded));
    let mut broker = None;
    if let Some(sf) = streams {
        let mut cfg = sf.base.clone();
        cfg.home = home.path().join("streams");
        cfg.listen = "127.0.0.1:0".parse().unwrap();
        cfg.http_url = api.clone();
        let mut fleet = stream_broker::fleet::Fleet::new(cluster.clone(), Arc::new(NoSplice));
        fleet.linger = Duration::from_millis(5);
        let b = stream_broker::Broker::on_fleet(cfg, sf.db.clone(), fleet).await.unwrap();
        tokio::spawn(b.clone().run());
        let streams_router = stream_broker::http::router(b.clone());
        let routes = Arc::new(std::sync::OnceLock::new());
        let _ = routes.set(streams_router.clone());
        let found = b.clone();
        control.set_streams(Arc::new(search_control::streams::Routed {
            routes,
            resolve: Arc::new(move |s: &str, t: &str| {
                let find = || found.find_stream(s).filter(|x| x.topic(t).is_some()).map(|x| x.id.clone());
                find().or_else(|| found.refresh_streams().ok().and_then(|_| find())).ok_or_else(|| search_control::streams::Failure::Refused(format!("no topic {t} in {s}")))
            }),
            reaches: Arc::new(|maker: &str, _: &str| maker == "operator"),
            may_link: Arc::new(|_, _, _| Box::pin(async { true })),
        }));
        router = router.merge(streams_router);
        broker = Some(b);
    }
    tokio::spawn(async move { axum::serve(api_listener, router).await });
    // As rolld serves a fleet node's REST port; `x-test-client` from loopback (this test's
    // "load balancer") names the client.
    let opts = search_server::ListenOptions { client: search_server::ClientAddresses::new(Some("x-test-client"), Some("127.0.0.0/8")).unwrap(), ..Default::default() };
    let front = control.clone();
    tokio::spawn(async move { search_control::cluster::serve_front(rest_listener, front, &opts, std::future::pending()).await });
    Node { control, cluster, api, rest, events, broker, _home: home }
}

/// What rolld's gate does on every node, behind `accept_forwarded` (rolld's outermost layer), from
/// what crosses a hop: the client address (`roll_auth::ClientIp`) from the signed forward, else
/// `x-test-from` (the connection's peer here); the person from `x-test-as` (a header, as the
/// session cookie the real gate resolves is: an admin, who sees the operator's clusters); and
/// where products' events go (`roll_auth::AuditTo`). A request with no address is roll's own.
/// `x-test-writes` names the one cluster a scoped token may read and write, not administer.
/// `x-test-connector` names an MCP-only grant (an OAuth connector's `rlo_`): on the node that took
/// it, roll's MCP server's call, decided for that grant; on a node a forward reaches, taken only as
/// decided for it by the node that sent it (roll-access's `mcp_only`) and still a call through
/// roll's MCP server (what roll secrets and `session_only` read there), else 401.
async fn gate(axum::extract::State(events): axum::extract::State<Arc<Events>>, mut req: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    let ip = match req.extensions().get::<roll_cluster::Forwarded>() {
        Some(f) => f.client.as_deref().and_then(|c| c.parse().ok()),
        None => req.headers().get("x-test-from").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok()),
    };
    if let Some(ip) = ip {
        req.extensions_mut().insert(roll_auth::ClientIp(ip));
    }
    if let Some(who) = req.headers().get("x-test-as").and_then(|v| v.to_str().ok()).map(str::to_string) {
        req.extensions_mut().insert(roll_auth::Operator);
        req.extensions_mut().insert(roll_auth::SignedIn { user: format!("usr_{who}"), handle: who, admin: true, code_owner: None, fresh_until: 0, session: "ses_test".into() });
    }
    if let Some(id) = req.headers().get("x-test-writes").and_then(|v| v.to_str().ok()) {
        let rules = serde_json::from_value(json!([{ "product": "search", "resources": [{ "id": id }], "actions": { "read": "allow", "write": "allow" } }])).unwrap();
        req.extensions_mut().insert(roll_auth::Operator);
        req.extensions_mut().insert(roll_auth::Grant { id: "tok_t".into(), name: "t".into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(rules), user: None, ask_otherwise: false, consented: false });
    }
    if let Some(grant) = req.headers().get("x-test-connector").and_then(|v| v.to_str().ok()).map(str::to_string) {
        match req.extensions().get::<roll_cluster::Forwarded>() {
            None => {
                let call = roll_auth::mcp::McpCall { tool: "search_create_cluster".into(), args: Arc::new(json!({})), ip: None, elicits: false, client: None, connection: None, quiet: false, unattended: false, egress: false, sent: None };
                req.extensions_mut().insert(call);
                req.extensions_mut().insert(roll_cluster::Decided(grant));
            }
            Some(f) if f.decided.as_deref() == Some(grant.as_str()) && roll_auth::mcp::through_mcp_server(req.extensions()) => {}
            Some(_) => return axum::response::IntoResponse::into_response((axum::http::StatusCode::UNAUTHORIZED, "this token is for roll's MCP server only")),
        }
    }
    req.extensions_mut().insert(roll_auth::AuditTo::new(events));
    next.run(req).await
}

async fn call(http: &reqwest::Client, method: reqwest::Method, url: String, auth: Option<(&str, &str)>, body: Option<Value>) -> (u16, Value) {
    let mut r = http.request(method, url);
    if let Some((u, p)) = auth {
        r = r.basic_auth(u, Some(p));
    }
    if let Some(b) = body {
        r = r.json(&b);
    }
    let r = r.send().await.unwrap();
    let s = r.status().as_u16();
    let t = r.text().await.unwrap();
    (s, serde_json::from_str(&t).unwrap_or(Value::String(t)))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cluster_runs_on_its_owner_and_moves_on_a_drain() {
    let leases = MemoryStore::new();
    let objects = search_store::test_objects("fleet");
    let catalog = Arc::new(search_control::store::Store::memory().unwrap());
    let a = node("a", &leases, &objects, &catalog).await;
    let b = node("b", &leases, &objects, &catalog).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while a.cluster.nodes().len() != 2 || b.cluster.nodes().len() != 2 {
        assert!(tokio::time::Instant::now() < deadline, "the nodes never saw each other");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let http = reqwest::Client::new();
    let created = std::time::Instant::now();
    let (s, c) = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": "shop"}))).await;
    assert_eq!(s, 200, "{c}");
    let pw = c["password"].as_str().unwrap().to_string();
    let auth = Some(("shop", pw.as_str()));

    // Writes and reads through either node's front land on the one owner.
    for (i, n) in [&a, &b, &a, &b].iter().enumerate() {
        let (s, v) = call(&http, reqwest::Method::PUT, format!("{}/items/_doc/{i}?refresh=true", n.rest), auth, Some(json!({"n": i}))).await;
        assert_eq!(s, 201, "{v}");
    }
    let key = search_control::cluster::key("shop");
    let owners: Vec<&Node> = [&a, &b].into_iter().filter(|n| n.cluster.owns(&key)).collect();
    assert_eq!(owners.len(), 1, "one owner");
    let (owner, other) = if a.cluster.owns(&key) { (&a, &b) } else { (&b, &a) };
    assert!(owner.control.node.loaded().iter().any(|n| &**n == "shop"), "loaded on its owner");
    assert!(other.control.node.loaded().is_empty(), "and nowhere else");
    let (s, v) = call(&http, reqwest::Method::GET, format!("{}/items/_count", other.rest), auth, None).await;
    assert_eq!((s, v["count"].as_i64()), (200, Some(4)), "{v}");
    // A list on the other node shows where it's loaded, from the catalog.
    let (_, list) = call(&http, reqwest::Method::GET, format!("{}/v1/search/clusters", other.api), None, None).await;
    let shop = list.as_array().unwrap().iter().find(|c| c["name"] == "shop").unwrap().clone();
    assert_eq!((shop["status"]["state"].as_str(), shop["status"]["node"].as_str()), (Some("loaded"), Some(owner.cluster.node_id())), "{shop}");
    // A wrong password is refused on the owner, wherever it came in.
    let (s, _) = call(&http, reqwest::Method::GET, format!("{}/items/_count", other.rest), Some(("shop", "nope")), None).await;
    assert_eq!(s, 401);
    // OTLP over gRPC through the node that doesn't own the cluster: its front turns the call into
    // the OTLP/HTTP request, the owner authenticates and writes it, and the owner's answer comes
    // back as the call's (ExportLogsServiceRequest { resource_logs { scope_logs { log_records {
    // body { string_value: "hi" } } } } }).
    let (rest, basic) = (other.rest.trim_start_matches("http://"), |pw: &str| format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("shop:{pw}"))));
    let export = || [&[0, 0, 0, 0, 12][..], &[0x0a, 10, 0x12, 8, 0x12, 6, 0x2a, 4, 0x0a, 2, b'h', b'i']].concat();
    const LOGS: &str = "/opentelemetry.proto.collector.logs.v1.LogsService/Export";
    assert_eq!(grpc(rest, LOGS, Some(&basic("nope")), None, export()).await.0, 16, "UNAUTHENTICATED, as the owner's 401");
    assert_eq!(grpc(rest, LOGS, Some(&basic(&pw)), None, export()).await, (0, String::new(), vec![], false));
    assert_eq!(call(&http, reqwest::Method::POST, format!("{}/logs-generic.otel-default/_refresh", owner.rest), auth, None).await.0, 200);
    let (s, v) = call(&http, reqwest::Method::GET, format!("{}/logs-generic.otel-default/_count", owner.rest), auth, None).await;
    assert_eq!((s, v["count"].as_i64()), (200, Some(1)), "{v}");
    // An app's link made through the other node (apps' glue runs wherever the service does): its
    // key is made on the owner, works, and stops working once revoked.
    let cred = other.control.mint_link("shop", "svc_1").await.unwrap();
    assert!(other.control.node.loaded().is_empty(), "made on the owner");
    let api_key = cred.vars.iter().find(|(k, _)| k == "ELASTICSEARCH_API_KEY").map(|(_, v)| format!("ApiKey {v}")).unwrap();
    let count = || http.get(format!("{}/items/_count", other.rest)).header("Authorization", &api_key).send();
    assert_eq!(count().await.unwrap().status(), 200);
    other.control.revoke_link("shop", &cred.kept).await.unwrap();
    assert_eq!(count().await.unwrap().status(), 401, "revoked");

    // The owner drains: the other node takes the cluster with every acknowledged document.
    owner.cluster.drain(Duration::from_secs(20)).await;
    let (s, v) = call(&http, reqwest::Method::GET, format!("{}/items/_count", other.rest), auth, None).await;
    assert_eq!((s, v["count"].as_i64()), (200, Some(4)), "{v}");
    assert!(other.cluster.owns(&key), "the other node owns it now");
    assert!(owner.control.node.loaded().is_empty(), "the drained node unloaded it");

    // Unloaded, the cluster belongs to nobody.
    let (s, v) = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters/shop/unload", other.api), None, Some(json!({}))).await;
    assert_eq!(s, 200, "{v}");
    // Each owner metered its own stay, and the two never overlapped: the loaded seconds billed
    // across both nodes fit in the time the cluster existed (each stay rounds up a second).
    let id = catalog.by_name("shop").await.unwrap().unwrap().id;
    let billed = catalog.usage_since(&id, 0, i64::MAX / 2).await.unwrap().loaded_seconds;
    assert!(billed > 0 && billed <= created.elapsed().as_secs() as i64 + 2, "{billed} s billed in {:?}", created.elapsed());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while other.cluster.owns(&key) {
        assert!(tokio::time::Instant::now() < deadline, "the idle lease was never given up");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // The next request loads it again, under a newer epoch, with everything in it.
    let (s, v) = call(&http, reqwest::Method::GET, format!("{}/items/_count", other.rest), auth, None).await;
    assert_eq!((s, v["count"].as_i64()), (200, Some(4)), "{v}");
    // Its request metrics followed it: each node hands what it recorded to the shared catalog.
    a.control.sample().await.unwrap();
    b.control.sample().await.unwrap();
    let (s, m) = call(&http, reqwest::Method::GET, format!("{}/v1/search/clusters/shop/metrics?range=1h", owner.api), None, None).await;
    assert_eq!((s, m["totals"]["index"]["requests"].as_u64()), (200, Some(4)), "{m}");
    assert!(m["totals"]["search"]["requests"].as_u64().unwrap_or(0) >= 3, "{m}");
}

/// Every cluster on the fleet has roll's default repository: a snapshot lifecycle policy takes
/// a snapshot into it with no setup, the snapshot restores on whichever node owns the cluster
/// next, and the repository can't be unregistered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_default_repository_snapshots_and_restores_on_the_fleet() {
    let leases = MemoryStore::new();
    let objects = search_store::test_objects("fleet-snapshots");
    let catalog = Arc::new(search_control::store::Store::memory().unwrap());
    let a = node("a", &leases, &objects, &catalog).await;
    let b = node("b", &leases, &objects, &catalog).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while a.cluster.nodes().len() != 2 || b.cluster.nodes().len() != 2 {
        assert!(tokio::time::Instant::now() < deadline, "the nodes never saw each other");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let http = reqwest::Client::new();
    let (s, c) = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": "shop"}))).await;
    assert_eq!(s, 200, "{c}");
    let pw = c["password"].as_str().unwrap().to_string();
    let auth = Some(("shop", pw.as_str()));
    for i in 0..3 {
        let (s, v) = call(&http, reqwest::Method::PUT, format!("{}/items/_doc/{i}?refresh=true", a.rest), auth, Some(json!({"n": i}))).await;
        assert_eq!(s, 201, "{v}");
    }
    let (s, v) = call(&http, reqwest::Method::GET, format!("{}/_snapshot", b.rest), auth, None).await;
    assert_eq!((s, v["found-snapshots"]["type"].as_str()), (200, Some("s3")), "{v}");

    let policy = json!({"schedule": "0 30 1 * * ?", "name": "<nightly-{now/d}>", "repository": "found-snapshots", "config": {"indices": ["items"]}});
    let (s, v) = call(&http, reqwest::Method::PUT, format!("{}/_slm/policy/nightly", b.rest), auth, Some(policy)).await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = call(&http, reqwest::Method::PUT, format!("{}/_slm/policy/nightly/_execute", a.rest), auth, None).await;
    assert_eq!(s, 200, "{v}");
    let name = v["snapshot_name"].as_str().unwrap().to_string();
    let (s, v) = call(&http, reqwest::Method::GET, format!("{}/_snapshot/found-snapshots/{name}", a.rest), auth, None).await;
    assert_eq!((s, v["snapshots"][0]["state"].as_str(), v["snapshots"][0]["metadata"]["policy"].as_str()), (200, Some("SUCCESS"), Some("nightly")), "{v}");

    // The owner drains; the next owner restores the deleted index from the snapshot.
    let key = search_control::cluster::key("shop");
    let (owner, other) = if a.cluster.owns(&key) { (&a, &b) } else { (&b, &a) };
    owner.cluster.drain(Duration::from_secs(20)).await;
    let (s, v) = call(&http, reqwest::Method::DELETE, format!("{}/items", other.rest), auth, None).await;
    assert_eq!(s, 200, "{v}");
    assert!(other.cluster.owns(&key), "the other node owns it now");
    let (s, v) = call(&http, reqwest::Method::POST, format!("{}/_snapshot/found-snapshots/{name}/_restore?wait_for_completion=true", owner.rest), auth, Some(json!({}))).await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = call(&http, reqwest::Method::GET, format!("{}/items/_count", owner.rest), auth, None).await;
    assert_eq!((s, v["count"].as_i64()), (200, Some(3)), "{v}");

    let (s, v) = call(&http, reqwest::Method::DELETE, format!("{}/_snapshot/found-snapshots", owner.rest), auth, None).await;
    assert_eq!((s, v["error"]["type"].as_str()), (400, Some("illegal_argument_exception")), "{v}");
}

/// On a fleet a cluster's CORS settings travel with it: whichever node a browser's preflight
/// reaches, it is answered the same way (on the cluster's owner, as every request is), also right
/// after a change made through another node.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_node_answers_a_preflight_the_same_way() {
    let leases = MemoryStore::new();
    let objects = search_store::test_objects("fleet-cors");
    let catalog = Arc::new(search_control::store::Store::memory().unwrap());
    let domain = |c: &mut SearchConfig| c.domain = Some("search.test".into());
    let a = node_with("a", &leases, &objects, &catalog, domain).await;
    let b = node_with("b", &leases, &objects, &catalog, domain).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while a.cluster.nodes().len() != 2 || b.cluster.nodes().len() != 2 {
        assert!(tokio::time::Instant::now() < deadline, "the nodes never saw each other");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let http = reqwest::Client::new();
    let (s, c) = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": "web", "cors": {"allow_origin": ["https://shop.example"]}}))).await;
    assert_eq!(s, 200, "{c}");
    let pw = c["password"].as_str().unwrap().to_string();
    let r = http.get(format!("{}/", a.rest)).header("host", "web.search.test").basic_auth("elastic", Some(&pw)).send().await.unwrap();
    assert_eq!(r.status(), 200, "loaded on its owner");
    let preflight = |base: &str, origin: &str| {
        http.request(reqwest::Method::OPTIONS, format!("{base}/products/_search"))
            .header("host", "web.search.test")
            .header("origin", origin)
            .header("access-control-request-method", "POST")
            .send()
    };
    let allowed = |r: &reqwest::Response| r.headers().get("access-control-allow-origin").map(|v| v.to_str().unwrap().to_string());
    for node in [&a, &b] {
        let r = preflight(&node.rest, "https://shop.example").await.unwrap();
        assert_eq!((r.status().as_u16(), allowed(&r).as_deref()), (200, Some("https://shop.example")), "through {}", node.api);
    }
    // Changed through the other node: every node answers with the new origins at once.
    let (s, v) = call(&http, reqwest::Method::PATCH, format!("{}/v1/search/clusters/web", b.api), None, Some(json!({"cors": {"allow_origin": ["https://new.example"]}}))).await;
    assert_eq!(s, 200, "{v}");
    for node in [&a, &b] {
        let r = preflight(&node.rest, "https://shop.example").await.unwrap();
        assert_eq!((r.status().as_u16(), allowed(&r)), (403, None), "through {}", node.api);
        let r = preflight(&node.rest, "https://new.example").await.unwrap();
        assert_eq!(r.status().as_u16(), 200, "through {}", node.api);
    }
}

/// A cluster's IP allowlist is checked on its owner against the client's own address, which the
/// node the client reached carries in the signed forward (not the forwarding node's address),
/// and the internal route the forwards arrive on takes signed requests only.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forward_carries_the_clients_address_to_the_owner() {
    let leases = MemoryStore::new();
    let objects = search_store::test_objects("fleet-allow");
    let catalog = Arc::new(search_control::store::Store::memory().unwrap());
    let a = node("a", &leases, &objects, &catalog).await;
    let b = node("b", &leases, &objects, &catalog).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while a.cluster.nodes().len() != 2 || b.cluster.nodes().len() != 2 {
        assert!(tokio::time::Instant::now() < deadline, "the nodes never saw each other");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let http = reqwest::Client::new();
    let (s, c) = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": "vault", "ip_allowlist": ["203.0.113.0/24"]}))).await;
    assert_eq!(s, 200, "{c}");
    let pw = c["password"].as_str().unwrap().to_string();
    let get = |base: &str, client: Option<&str>| {
        let mut r = http.get(format!("{base}/")).basic_auth("vault", Some(&pw));
        if let Some(ip) = client {
            r = r.header("x-test-client", ip);
        }
        r.send()
    };
    // Loaded on whichever node takes it, from an allowed client.
    assert_eq!(get(&a.rest, Some("203.0.113.5")).await.unwrap().status(), 200);
    let key = search_control::cluster::key("vault");
    let (owner, other) = if a.cluster.owns(&key) { (&a, &b) } else { (&b, &a) };
    // Through the other node: the owner sees the client, not the node that forwarded it (127.0.0.1).
    assert_eq!(get(&other.rest, Some("203.0.113.5")).await.unwrap().status(), 200);
    let r = get(&other.rest, Some("198.51.100.1")).await.unwrap();
    assert_eq!(r.status(), 403);
    assert_eq!(r.text().await.unwrap(), r#"{"ok":false,"message":"Forbidden due to traffic filtering"}"#);
    assert_eq!(get(&other.rest, None).await.unwrap().status(), 403, "the forwarding node's own address isn't on the list");
    assert!(other.control.node.loaded().is_empty(), "checked on the owner");
    // roll's own request through the other node (a link's key, made on the owner) isn't filtered.
    other.control.mint_link("vault", "svc_1").await.unwrap();
    // A person's console request through the other node: the owner decides it by the address
    // that node's gate decided, and records it once, as the person, in the cluster's log and in
    // roll's (from the actor its own gate rebuilt), never on the node that forwarded it.
    other.events.0.lock().clear();
    owner.events.0.lock().clear();
    let console = |from: &'static str| http.post(format!("{}/v1/search/clusters/vault/request", other.api)).header("x-test-from", from).header("x-test-as", "ana").json(&json!({"method": "GET", "path": "/"})).send();
    assert_eq!(console("198.51.100.1").await.unwrap().status(), 403);
    assert_eq!(console("203.0.113.5").await.unwrap().status(), 200);
    let (s, log) = call(&http, reqwest::Method::GET, format!("{}/v1/search/clusters/vault/audit?event=roll_control&actor=usr_ana", other.api), None, None).await;
    assert_eq!(s, 200, "{log}");
    let mut seen: Vec<(&str, &str)> = log["entries"].as_array().unwrap().iter().map(|x| (x["entry"]["event.outcome"].as_str().unwrap(), x["entry"]["origin.address"].as_str().unwrap())).collect();
    seen.sort_unstable();
    assert_eq!(seen, [("refused", "198.51.100.1"), ("success", "203.0.113.5")], "{log}");
    assert!(other.events.0.lock().is_empty(), "the forwarding node records nothing");
    let vault = c["id"].as_str().unwrap();
    let mut rows: Vec<_> = owner
        .events
        .0
        .lock()
        .iter()
        .map(|(by, e)| (by.user.clone(), by.ip.map(|i| i.to_string()), e.action.clone(), e.resource.clone(), e.route.clone(), e.outcome))
        .collect();
    rows.sort_by(|a, b| a.1.cmp(&b.1));
    let row = |ip: &str, outcome| (Some("usr_ana".to_string()), Some(ip.to_string()), "cluster.console.request".to_string(), Some(vault.to_string()), Some("/v1/search/clusters/{id}/request".to_string()), outcome);
    assert_eq!(rows, [row("198.51.100.1", roll_auth::EventOutcome::Refused), row("203.0.113.5", roll_auth::EventOutcome::Done)]);
    // A connector's tool call (an MCP-only grant) branching vault through the other node: search's
    // own forward to the parent's owner carries the gate's decision and the MCP mark, so the owner
    // takes it.
    let branch = http.post(format!("{}/v1/search/clusters", other.api)).header("x-test-from", "203.0.113.5").header("x-test-connector", "tok_conn").json(&json!({"name": "vault-pv", "parent": "vault"}));
    let r = branch.send().await.unwrap();
    assert_eq!(r.status(), 200, "{}", r.text().await.unwrap());

    // The internal route takes only signed forwards: a client can't name its own address there,
    // nor reach an open cluster unsigned.
    let (s, c) = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": "open"}))).await;
    assert_eq!(s, 200, "{c}");
    let open_pw = c["password"].as_str().unwrap().to_string();
    for (cluster, p) in [("open", open_pw.as_str()), ("vault", pw.as_str())] {
        let r = http.get(format!("{}/internal/search/rest/", owner.api)).basic_auth(cluster, Some(p)).send().await.unwrap();
        assert_eq!(r.status(), 401, "{cluster}");
        assert!(r.text().await.unwrap().contains("signature"), "refused as unsigned, not by the cluster");
    }
    let r = http.get(format!("{}/internal/search/rest/", owner.api)).basic_auth("vault", Some(&pw)).header("x-roll-code-client", "203.0.113.5").send().await.unwrap();
    assert_eq!(r.status(), 401, "a client's own x-roll-code-client");
}

/// The deployment's key on every node of the fleet: a derivable browser key's secret, sealed
/// where it was made, opens on whichever node owns the cluster.
fn sealed(c: &mut SearchConfig) {
    c.sealer = search_control::Sealer::from_secret(SECRET);
}

/// A derived browser key's request through a node that doesn't own its cluster: forwarded to the
/// owner, which verifies it there and answers with its narrowed view.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_derived_key_is_verified_and_narrowed_on_the_owner() {
    let leases = MemoryStore::new();
    let objects = search_store::test_objects("fleet-derived");
    let catalog = Arc::new(search_control::store::Store::memory().unwrap());
    let a = node_with("a", &leases, &objects, &catalog, sealed).await;
    let b = node_with("b", &leases, &objects, &catalog, sealed).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while a.cluster.nodes().len() != 2 || b.cluster.nodes().len() != 2 {
        assert!(tokio::time::Instant::now() < deadline, "the nodes never saw each other");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let http = reqwest::Client::new();
    let (s, c) = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": "shop"}))).await;
    assert_eq!(s, 200, "{c}");
    let path = format!("{}/v1/search/clusters/{}", a.api, c["id"].as_str().unwrap());
    let bulk = [("products", "1", "acme", true), ("products", "2", "globex", true), ("products", "3", "acme", false), ("products-archive", "4", "acme", true)]
        .iter()
        .map(|(i, id, t, public)| format!("{}\n{}\n", json!({"index": {"_index": i, "_id": id}}), json!({"tenant": t, "public": public})))
        .collect::<String>();
    let (s, r) = call(&http, reqwest::Method::POST, format!("{path}/request"), None, Some(json!({"method": "POST", "path": "/_bulk?refresh=true", "body": bulk}))).await;
    assert!(s == 200 && r["status"] == 200, "{r}");
    let (s, parent) = call(&http, reqwest::Method::POST, format!("{path}/browser-keys"), None, Some(json!({"name": "saas", "indices": ["products*"], "filter": {"term": {"public": true}}, "derivable": true}))).await;
    assert_eq!(s, 200, "{parent}");
    let exp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() + 600;
    let payload = json!({"key": parent["id"], "cluster": "shop", "exp": exp, "indices": ["products"], "filter": {"term": {"tenant": "acme"}}, "user": "acme"});
    let derived = search_es::xpack::security::derived::sign(parent["signing_secret"].as_str().unwrap(), &payload.to_string());
    let key = search_control::cluster::key("shop");
    let (_, other) = if a.cluster.owns(&key) { (&a, &b) } else { (&b, &a) };
    let r = http.post(format!("{}/products*/_search", other.rest)).header("authorization", format!("ApiKey {derived}")).json(&json!({"query": {"match_all": {}}})).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    let ids: Vec<&str> = v["hits"]["hits"].as_array().unwrap().iter().filter_map(|h| h["_id"].as_str()).collect();
    assert_eq!(ids, ["1"], "products only, acme's only, public only: {v}");
    assert!(other.control.node.loaded().is_empty(), "verified on the owner");
}

/// A linked remote owned by another node is searched on that node through the signed forward:
/// roll's own request, which the remote's IP allowlist doesn't filter, and which loads the
/// remote only on its owner.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_remote_on_another_node_is_searched_through_the_signed_forward() {
    let leases = MemoryStore::new();
    let objects = search_store::test_objects("fleet-ccs");
    let catalog = Arc::new(search_control::store::Store::memory().unwrap());
    let a = node("a", &leases, &objects, &catalog).await;
    let b = node("b", &leases, &objects, &catalog).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while a.cluster.nodes().len() != 2 || b.cluster.nodes().len() != 2 {
        assert!(tokio::time::Instant::now() < deadline, "the nodes never saw each other");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let http = reqwest::Client::new();
    let owner_of = |name: &str| if a.cluster.owns(&search_control::cluster::key(name)) { "a" } else { "b" };
    let (s, c) = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": "near"}))).await;
    assert_eq!(s, 200, "{c}");
    let near_pw = c["password"].as_str().unwrap().to_string();
    assert_eq!(call(&http, reqwest::Method::GET, format!("{}/", a.rest), Some(("near", &near_pw)), None).await.0, 200);
    // A remote that lands on the other node, with an allowlist no client is on.
    let mut far = None;
    for i in 0..16 {
        let name = format!("far-{i}");
        let (s, c) = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": name, "ip_allowlist": ["203.0.113.0/24"]}))).await;
        assert_eq!(s, 200, "{c}");
        let pw = c["password"].as_str().unwrap().to_string();
        let (s, v) = call(&http, reqwest::Method::PUT, format!("{}/items/_doc/1?refresh=true", a.rest), Some((&name, &pw)), Some(json!({"n": i}))).await;
        assert_eq!(s, 403, "filtered: {v}");
        // Written as roll itself (the console), which loads it on its owner.
        let (s, v) = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters/{name}/request", a.api), None, Some(json!({"method": "PUT", "path": "/items/_doc/1?refresh=true", "body": {"n": i}}))).await;
        assert_eq!(s, 200, "{v}");
        if owner_of(&name) != owner_of("near") {
            far = Some(name);
            break;
        }
    }
    let far = far.expect("some cluster lands on the other node");
    let (s, v) = call(&http, reqwest::Method::PUT, format!("{}/v1/search/clusters/near/remotes/far", b.api), None, Some(json!({"cluster": far}))).await;
    assert_eq!(s, 200, "{v}");
    let (near_node, far_node) = if owner_of("near") == "a" { (&a, &b) } else { (&b, &a) };
    // Through either front: the remote part runs on the remote's owner, never loaded elsewhere.
    for front in [&a, &b] {
        let (s, v) = call(&http, reqwest::Method::GET, format!("{}/far:items/_search", front.rest), Some(("near", &near_pw)), None).await;
        assert_eq!((s, v["hits"]["total"]["value"].as_i64(), v["_clusters"]["details"]["far"]["status"].as_str()), (200, Some(1), Some("successful")), "{v}");
        assert_eq!(v["hits"]["hits"][0]["_index"], "far:items", "{v}");
    }
    assert!(!near_node.control.node.loaded().iter().any(|n| **n == *far), "the remote isn't loaded on the local cluster's node");
    assert!(far_node.control.node.loaded().iter().any(|n| **n == *far), "it runs on its owner");
}

/// Two nodes that see each other, sharing `leases`, objects and a catalog, each with `f` applied.
async fn two_nodes(name: &str, f: impl Fn(&mut SearchConfig)) -> (Node, Node) {
    two_nodes_with(name, f, None).await
}

/// [`two_nodes`], both running roll streams too when `streams` is given.
async fn two_nodes_with(name: &str, f: impl Fn(&mut SearchConfig), streams: Option<&StreamsFleet>) -> (Node, Node) {
    let leases = MemoryStore::new();
    let objects = search_store::test_objects(name);
    let catalog = Arc::new(search_control::store::Store::memory().unwrap());
    let a = node_full("a", &leases, &objects, &catalog, &f, streams).await;
    let b = node_full("b", &leases, &objects, &catalog, &f, streams).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while a.cluster.nodes().len() != 2 || b.cluster.nodes().len() != 2 {
        assert!(tokio::time::Instant::now() < deadline, "the nodes never saw each other");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    (a, b)
}

/// Until `check` holds, for at most `secs` seconds: what it last saw, if it never did.
async fn eventually<T: std::fmt::Debug>(secs: u64, mut check: impl AsyncFnMut() -> (bool, T)) -> Result<T, T> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    loop {
        let (ok, seen) = check().await;
        if ok {
            return Ok(seen);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(seen);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Whoever names a cluster that isn't there is refused by any node as with a wrong password, over gRPC too, and a cluster that gets that
/// name on another node is found by the next request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_name_nobody_has_is_refused_until_a_cluster_has_it() {
    let (a, b) = two_nodes("fleet-nobody", |_| {}).await;
    let http = reqwest::Client::new();
    let count = async |n: &Node, name: &str, pw: &str| call(&http, reqwest::Method::GET, format!("{}/_cat/indices?format=json", n.rest), Some((name, pw)), None).await;
    for _ in 0..3 {
        for n in [&a, &b] {
            for name in ["late", "Late", "no such name"] {
                let (s, v) = count(n, name, "secret").await;
                assert_eq!((s, v["error"]["type"].as_str()), (401, Some("security_exception")), "{name}: {v}");
            }
        }
    }
    let basic = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("late:secret"));
    let said = grpc(b.rest.trim_start_matches("http://"), "/opentelemetry.proto.collector.logs.v1.LogsService/Export", Some(&basic), None, vec![0; 5]).await;
    assert_eq!(said.0, 16, "UNAUTHENTICATED");
    let (s, c) = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": "late"}))).await;
    assert_eq!(s, 200, "{c}");
    let pw = c["password"].as_str().unwrap();
    // It sleeps, and is woken by the first request, on a node that hasn't heard of it.
    let (s, v) = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters/late/unload", a.api), None, Some(json!({}))).await;
    assert_eq!(s, 200, "{v}");
    assert!(a.control.node.loaded().is_empty() && b.control.node.loaded().is_empty());
    for n in [&b, &a] {
        let (s, v) = count(n, "late", pw).await;
        assert_eq!(s, 200, "{v}");
        assert_eq!(count(n, "late", "secret").await.0, 401);
    }
}

/// An answer that is still being streamed when the cluster's owner stops, to a client of the other
/// node's REST port and to the console: the cluster moves at once, so everybody else is answered,
/// and the owner leaves only once the answer is sent. Its tokens are metered all the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_owner_that_stops_stays_for_the_answers_it_streams() {
    use futures::StreamExt;
    // The model: half of its answer, and the other half when it's told to.
    let rest = Arc::new(tokio::sync::Notify::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let model = format!("http://{}/v1/chat/completions", listener.local_addr().unwrap());
    let told = rest.clone();
    let router = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move || async move {
            let said = |s: &str| format!("data: {}\n\n", json!({"choices": [{"index": 0, "delta": {"content": s}}]}));
            let usage = format!("data: {}\n\n", json!({"choices": [], "usage": {"prompt_tokens": 11, "completion_tokens": 7, "total_tokens": 18}}));
            let (first, last) = (said("first"), said("last") + &usage + "data: [DONE]\n\n");
            let pieces = futures::stream::once(async move { first }).chain(futures::stream::once(async move {
                told.notified().await;
                last
            }));
            ([("content-type", "text/event-stream")], axum::body::Body::from_stream(pieces.map(Ok::<_, std::convert::Infallible>)))
        }),
    );
    tokio::spawn(async move { axum::serve(listener, router).await });
    let http = reqwest::Client::new();
    for console in [false, true] {
        let (a, b) = two_nodes(if console { "fleet-stays-console" } else { "fleet-stays" }, |c| {
            sealed(c);
            c.node_settings.push((search_control::INFERENCE_ALLOW_PRIVATE.into(), "true".into()));
            c.node_settings.push(("xpack.inference.skip_validate_and_start".into(), "true".into()));
        })
        .await;
        let (s, c) = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": "chatty"}))).await;
        assert_eq!(s, 200, "{c}");
        let (id, pw) = (c["id"].as_str().unwrap().to_string(), c["password"].as_str().unwrap().to_string());
        let endpoint = json!({"service": "openai", "service_settings": {"api_key": "sk-1", "model_id": "gpt", "url": model}});
        let (s, v) = call(&http, reqwest::Method::PUT, format!("{}/_inference/completion/chat", a.rest), Some(("chatty", pw.as_str())), Some(endpoint)).await;
        assert_eq!(s, 200, "{v}");
        let key = search_control::cluster::key("chatty");
        let (owner, other) = if a.cluster.owns(&key) { (&a, &b) } else { (&b, &a) };
        let asked = if console {
            let ask = json!({"method": "POST", "path": "/_inference/completion/chat/_stream", "body": {"input": "hi"}});
            http.post(format!("{}/v1/search/clusters/{id}/request", other.api)).json(&ask)
        } else {
            http.post(format!("{}/_inference/completion/chat/_stream", other.rest)).basic_auth("chatty", Some(&pw)).json(&json!({"input": "hi"}))
        };
        let r = asked.send().await.unwrap();
        assert_eq!(r.status(), 200, "console {console}");
        let mut pieces = r.bytes_stream();
        let mut got = String::new();
        while !got.contains("first") {
            let piece = tokio::time::timeout(Duration::from_secs(20), pieces.next()).await.expect("the first half").expect(&got).unwrap();
            got += &String::from_utf8_lossy(&piece);
        }

        let mut drain = tokio::spawn({
            let cluster = owner.cluster.clone();
            async move { cluster.drain(Duration::from_secs(20)).await }
        });
        let began = std::time::Instant::now();
        while owner.cluster.owns(&key) && began.elapsed() < Duration::from_secs(1) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // Somebody else, who asks until there's an answer.
        let (mut refused, mut last) = (0, 0);
        while last != 200 && began.elapsed() < Duration::from_secs(30) {
            last = call(&http, reqwest::Method::GET, format!("{}/_cluster/health", other.rest), Some(("chatty", pw.as_str())), None).await.0;
            refused += usize::from(last != 200);
        }
        let waited = began.elapsed();
        println!("console {console}: another request was answered after {waited:?}, {refused} refused before");
        assert!(last == 200 && waited < Duration::from_secs(5), "another request got {last} after {waited:?} ({refused} refused before)");
        assert!(!owner.cluster.owns(&key) && other.cluster.owns(&key));
        assert!(tokio::time::timeout(Duration::from_secs(1), &mut drain).await.is_err(), "it left with half an answer sent (console {console})");
        rest.notify_one();
        while let Some(piece) = pieces.next().await {
            got += &String::from_utf8_lossy(&piece.unwrap());
        }
        assert!(got.contains("last") && got.ends_with("data: [DONE]\n\n"), "console {console}: {got}");
        tokio::time::timeout(Duration::from_secs(10), drain).await.expect("it leaves once the answer is sent").unwrap();
        owner.control.sample().await.unwrap();
        let (_, usage) = call(&http, reqwest::Method::GET, format!("{}/v1/search/clusters/{id}/usage", other.api), None, None).await;
        assert_eq!((&usage["input_tokens"], &usage["output_tokens"]), (&json!(11), &json!(7)), "console {console}: {usage}");
    }
}

/// A cluster in use when its owner stops: what runs on it ends and is answered, and then it's handed over in order. Its background
/// task says so, the next owner reads nothing back from the log, and has every write that was confirmed. One that runs on for long is
/// ended after two seconds and says how far it got; it doesn't hold the others up for longer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cluster_in_use_is_handed_over_in_order() {
    use reqwest::Method;
    for long in [false, true] {
        let (a, b) = two_nodes(if long { "fleet-in-use-long" } else { "fleet-in-use" }, |_| {}).await;
        let http = reqwest::Client::new();
        let (s, c) = call(&http, Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": "busy"}))).await;
        assert_eq!(s, 200, "{c}");
        let pw = c["password"].as_str().unwrap().to_string();
        let auth = || Some(("busy", pw.as_str()));
        for (index, i) in ["of-the-task", "of-the-request"].into_iter().flat_map(|x| (0..5).map(move |i| (x, i))) {
            let (s, v) = call(&http, Method::PUT, format!("{}/{index}/_doc/{i}?refresh=true", a.rest), auth(), Some(json!({"n": i}))).await;
            assert_eq!(s, 201, "{v}");
        }
        let docs: String = (0..200).map(|i| format!("{{\"index\":{{}}}}\n{{\"n\":{i}}}\n")).collect();
        let r = http.post(format!("{}/of-the-search/_bulk?refresh=true", a.rest)).basic_auth("busy", Some(&pw)).header("content-type", "application/x-ndjson").body(docs).send();
        assert!(r.await.unwrap().status().is_success());
        let key = search_control::cluster::key("busy");
        let (owner, other) = if a.cluster.owns(&key) { (&a, &b) } else { (&b, &a) };
        // One document at a time, with breaks between: a request that runs for a second, or for much longer, and a task that nobody waits for.
        let update = |index: &str, rate: f64, wait: bool| {
            let path = format!("{}/{index}/_update_by_query?scroll_size=1&requests_per_second={rate}&wait_for_completion={wait}", other.rest);
            http.post(path).basic_auth("busy", Some(&pw)).json(&json!({"query": {"match_all": {}}})).send()
        };
        let task = update("of-the-task", 0.01, false).await.unwrap().json::<Value>().await.unwrap()["task"].as_str().unwrap().to_string();
        let runs = tokio::spawn(update("of-the-request", if long { 0.01 } else { 4.0 }, true));
        // And a search that takes long, for each of many documents.
        let searches = long.then(|| {
            let (http, url, pw) = (http.clone(), format!("{}/of-the-search/_search", other.rest), pw.clone());
            tokio::spawn(async move {
                let slowly = json!({"query": {"script_score": {"query": {"match_all": {}}, "script": {"source": "double x = 0; for (int i = 0; i < 300000; i++) { x += i % 7; } return 1;"}}}});
                let r = http.post(url).basic_auth("busy", Some(&pw)).json(&slowly).send().await.unwrap();
                (r.status().as_u16(), r.headers().get("retry-after").cloned(), r.text().await.unwrap())
            })
        });
        // Writers that go on and on, each keeping what was confirmed.
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let writers: Vec<_> = (0..4)
            .map(|w| {
                let (http, url, pw, stop) = (http.clone(), other.rest.clone(), pw.clone(), stop.clone());
                tokio::spawn(async move {
                    let (mut confirmed, mut refused) = (Vec::new(), 0);
                    for i in 0.. {
                        if stop.load(std::sync::atomic::Ordering::SeqCst) {
                            break;
                        }
                        let id = format!("{w}-{i}");
                        let (s, _) = call(&http, Method::PUT, format!("{url}/writes/_doc/{id}"), Some(("busy", pw.as_str())), Some(json!({"w": w}))).await;
                        if s == 201 { confirmed.push(id) } else { refused += 1 }
                    }
                    (confirmed, refused)
                })
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(500)).await;
        let began = std::time::Instant::now();
        let drain = tokio::spawn({
            let cluster = owner.cluster.clone();
            async move { cluster.drain(Duration::from_secs(20)).await }
        });
        // Somebody else, who asks until there's an answer from the next owner.
        let mut last = 0;
        while (last != 200 || !other.cluster.owns(&key)) && began.elapsed() < Duration::from_secs(30) {
            last = call(&http, Method::GET, format!("{}/_cluster/health", other.rest), auth(), None).await.0;
        }
        let (waited, read_back) = (began.elapsed(), other.control.node.get_loaded("busy").unwrap().recovery.records);
        println!("long {long}: the next owner answered after {waited:?} and read {read_back} records back");
        assert!(last == 200 && waited < Duration::from_secs(15), "{last} after {waited:?}");
        drain.await.unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let (s, v) = call(&http, Method::GET, format!("{}/_tasks/{task}", other.rest), auth(), None).await;
        let r = runs.await.unwrap().unwrap();
        let (rs, rv) = (r.status().as_u16(), r.json::<Value>().await.unwrap());
        println!("long {long}: the request {rs} {rv}; the task {s} {}", v["response"]["canceled"]);
        assert_eq!(read_back, 0, "handed over in order");
        assert_eq!((s, &v["response"]["canceled"]), (200, &json!(search_server::HANDED_OVER)), "{v}");
        match long {
            false => assert_eq!((rs, rv["updated"].as_i64(), &rv["canceled"]), (200, Some(5), &Value::Null), "it ran to its end: {rv}"),
            true => assert_eq!((rs, &rv["canceled"], rv["updated"].as_i64() < Some(5)), (200, &json!(search_server::HANDED_OVER), true), "{rv}"),
        }
        if let Some(searches) = searches {
            let (s, later, said) = searches.await.unwrap();
            println!("long {long}: the search {s} {}", said.chars().take(200).collect::<String>());
            assert!(s == 503 && later.is_some_and(|l| l == "1") && said.contains("is moving to another node"), "{s} {said}");
        }
        let (mut confirmed, mut refused) = (Vec::new(), 0);
        for w in writers {
            let (c, r) = w.await.unwrap();
            confirmed.extend(c);
            refused += r;
        }
        println!("long {long}: {} writes confirmed, {refused} refused", confirmed.len());
        let mut lost = Vec::new();
        for ids in confirmed.chunks(500) {
            let (s, v) = call(&http, Method::POST, format!("{}/writes/_mget", other.rest), auth(), Some(json!({"ids": ids}))).await;
            assert_eq!(s, 200, "{v}");
            lost.extend(v["docs"].as_array().unwrap().iter().filter(|d| d["found"] != true).map(|d| d["_id"].to_string()));
        }
        assert!(confirmed.len() > 20 && lost.is_empty(), "confirmed and gone: {lost:?}");
    }
}

/// A cluster's due jobs move with it: after its owner drains, a watch on a one-second schedule
/// runs on the next owner with no request waking the cluster, and no scheduled run runs twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn due_jobs_run_once_on_the_next_owner() {
    let (a, b) = two_nodes("fleet-jobs", |c| c.job_wake_interval = Some(Duration::from_millis(200))).await;
    let http = reqwest::Client::new();
    let (s, c) = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": "jobs"}))).await;
    assert_eq!(s, 200, "{c}");
    let pw = c["password"].as_str().unwrap().to_string();
    let es = |n: &Node, method: reqwest::Method, path: &str, body: Option<Value>| call(&http, method, format!("{}{path}", n.rest), Some(("jobs", &pw)), body);
    let (s, v) = es(&a, reqwest::Method::PUT, "/_watcher/watch/tick", Some(json!({"trigger": {"schedule": {"interval": "1s"}}, "input": {"simple": {"n": 1}}, "actions": {"keep": {"index": {"index": "ticks"}}}}))).await;
    assert_eq!(s, 201, "{v}");
    let key = search_control::cluster::key("jobs");
    let (owner, other) = if a.cluster.owns(&key) { (&a, &b) } else { (&b, &a) };
    // The watch runs on its owner first. Every wait below ends as soon as its condition holds; its
    // bound only has to outlast a drain and a takeover on a loaded host (20 s didn't at load 56).
    let history = |n: &Node| {
        let search = es(n, reqwest::Method::POST, "/.watcher-history-*/_search", Some(json!({"size": 1000, "query": {"term": {"watch_id": "tick"}}})));
        async move {
            let (_, v) = search.await;
            v["hits"]["hits"].as_array().cloned().unwrap_or_default().iter().map(|h| h["_source"]["trigger_event"]["schedule"]["scheduled_time"].as_str().unwrap_or_default().to_string()).collect::<Vec<_>>()
        }
    };
    eventually(60, async || {
        let h = history(owner).await;
        (!h.is_empty(), h)
    })
    .await
    .expect("the watch runs on its owner");

    owner.cluster.drain(Duration::from_secs(60)).await;
    // Nothing asks for the cluster: its due jobs load it on the other node.
    eventually(60, async || {
        let loaded = other.control.node.loaded();
        (loaded.iter().any(|n| &**n == "jobs"), loaded)
    })
    .await
    .expect("the next owner loads the cluster for its due jobs");
    assert!(other.cluster.owns(&key) && owner.control.node.loaded().is_empty());
    // Loaded only there now, it keeps running.
    let ran = history(other).await.len();
    let after = eventually(60, async || {
        let h = history(other).await;
        (h.len() >= ran + 2, h)
    })
    .await
    .expect("the watch runs on the next owner");
    let mut times: Vec<&String> = after.iter().collect();
    let all = times.len();
    times.sort();
    times.dedup();
    assert_eq!(times.len(), all, "a scheduled run ran twice: {after:?}");
}

/// A cluster that's due while another node still has it (it's moving) stays due: it wakes where
/// it's placed as soon as the other one lets go, not a minute later.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wake_refused_while_a_cluster_moves_is_tried_again_at_the_next_look() {
    let leases = MemoryStore::new();
    let objects = search_store::test_objects("fleet-refused");
    let catalog = Arc::new(search_control::store::Store::memory().unwrap());
    let often = |c: &mut SearchConfig| c.job_wake_interval = Some(Duration::from_millis(200));
    let a = node_with("a", &leases, &objects, &catalog, often).await;
    let b = node_with("b", &leases, &objects, &catalog, often).await;
    eventually(20, async || (a.cluster.nodes().len() == 2 && b.cluster.nodes().len() == 2, ())).await.expect("the nodes see each other");
    let (s, c) = call(&reqwest::Client::new(), reqwest::Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": "jobs"}))).await;
    assert_eq!(s, 200, "{c}");
    let key = search_control::cluster::key("jobs");
    let (placed, other) = if a.cluster.preferred(&key).unwrap().id == a.cluster.node_id() { (&a, &b) } else { (&b, &a) };
    let loaded = || [&a, &b].map(|n| n.control.node.loaded().len());

    // The other node has it. A lease nobody uses goes back at the next look, so it's asked for until
    // it's held with something under way.
    let mut guard = None;
    for _ in 0..100 {
        let (cluster, k) = (other.cluster.clone(), key.clone());
        tokio::task::spawn_blocking(move || cluster.acquire(&k)).await.unwrap().unwrap();
        guard = other.cluster.guard(&key);
        if guard.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let guard = guard.expect("the other node has the cluster");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    catalog.set_wake_at("jobs", Some(now)).await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(loaded(), [0, 0], "loaded although another node has it");

    drop(guard);
    eventually(30, async || {
        let l = placed.control.node.loaded();
        (!l.is_empty(), l)
    })
    .await
    .expect("it wakes once the other node has let go");
}

/// ES|QL across clusters owned by two nodes (the remote's part runs on its owner), and a
/// migration copying when its cluster's owner drains is reported on the next owner as stopped by
/// the handover, never a task that just vanished.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn esql_and_a_migration_work_across_nodes() {
    let (a, b) = two_nodes("fleet-esql", |c| c.node_settings.push((search_control::REINDEX_ALLOW_PRIVATE.into(), "true".into()))).await;
    let http = reqwest::Client::new();
    let owner_of = |name: &str| if a.cluster.owns(&search_control::cluster::key(name)) { "a" } else { "b" };
    let create = |name: String| {
        let req = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": name})));
        async move {
            let (s, c) = req.await;
            assert_eq!(s, 200, "{c}");
            c["password"].as_str().unwrap().to_string()
        }
    };
    let near_pw = create("near".into()).await;
    let bulk = |name: String, pw: String, n: usize| {
        let body: String = (0..n).map(|i| format!("{{\"index\":{{\"_id\":\"{i}\"}}}}\n{{\"n\":{i}}}\n")).collect();
        let req = http.post(format!("{}/items/_bulk?refresh=true", a.rest)).basic_auth(name, Some(pw)).header("content-type", "application/x-ndjson").body(body);
        async move { assert_eq!(req.send().await.unwrap().status(), 200) }
    };
    bulk("near".into(), near_pw.clone(), 2).await;
    let mut far = None;
    for i in 0..16 {
        let name = format!("far-{i}");
        let pw = create(name.clone()).await;
        bulk(name.clone(), pw.clone(), 3).await;
        if owner_of(&name) != owner_of("near") {
            far = Some((name, pw));
            break;
        }
    }
    let (far, far_pw) = far.expect("some cluster lands on the other node");
    let (s, v) = call(&http, reqwest::Method::PUT, format!("{}/v1/search/clusters/near/remotes/far", b.api), None, Some(json!({"cluster": far}))).await;
    assert_eq!(s, 200, "{v}");
    for front in [&a, &b] {
        let (s, v) = call(&http, reqwest::Method::POST, format!("{}/_query", front.rest), Some(("near", &near_pw)), Some(json!({"query": "FROM items, far:items | STATS c = COUNT(*)"}))).await;
        assert_eq!((s, &v["values"]), (200, &json!([[5]])), "{v}");
    }
    let (near_node, far_node) = if owner_of("near") == "a" { (&a, &b) } else { (&b, &a) };
    assert!(!near_node.control.node.loaded().iter().any(|n| **n == *far), "the remote isn't loaded on the local cluster's node");
    assert!(far_node.control.node.loaded().iter().any(|n| **n == *far), "it runs on its owner");

    // A migration into `near` from `far` (another cluster's endpoint, read as a remote): one
    // document every 10 seconds, so it's always mid-copy when `near`'s owner drains.
    let source = json!({"host": a.rest, "username": far, "password": far_pw});
    let (s, v) = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters/near/migrate", a.api), None, Some(json!({"source": source, "indices": [{"index": "items", "dest": "copied"}], "requests_per_second": 0.1, "size": 1}))).await;
    assert_eq!(s, 200, "{v}");
    let task = v["indices"][0]["task"].as_str().unwrap_or_else(|| panic!("{v}")).to_string();
    let (owner, other) = if owner_of("near") == "a" { (&a, &b) } else { (&b, &a) };
    owner.cluster.drain(Duration::from_secs(20)).await;
    let reported = eventually(20, async || {
        let (s, v) = call(&http, reqwest::Method::GET, format!("{}/_tasks/{task}", other.rest), Some(("near", &near_pw)), None).await;
        (s == 200 && v["completed"] == true, (s, v))
    })
    .await;
    let (_, v) = reported.unwrap_or_else(|seen| panic!("the copy isn't reported on the next owner: {seen:?}"));
    // Stopped by the handover: the unload cancels its tasks, saying why.
    assert_eq!(v["response"]["canceled"], search_server::HANDED_OVER, "{v}");
}

/// A connector sync running when its cluster's owner drains isn't left `in_progress` for the
/// stale check: the owner records it `suspended` and stops it, and the next owner resumes it at
/// once. It runs exactly once across the hand-over: the first owner's run lets go of its
/// source, and the next owner's connects once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_drain_hands_a_running_sync_to_the_next_owner() {
    use tokio::io::AsyncReadExt;
    // A Postgres that holds the first owner's sync: silent until `hang` is cleared, then it
    // closes every connection (the resumed sync fails at once, on the next owner). `held`
    // counts the connections it holds open, until their client lets go.
    let hang = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let held = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pg = listener.local_addr().unwrap();
    let (h, n, open) = (hang.clone(), connections.clone(), held.clone());
    tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if h.load(std::sync::atomic::Ordering::SeqCst) {
                let open = open.clone();
                open.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::spawn(async move {
                    let _ = s.read_to_end(&mut Vec::new()).await;
                    open.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                });
            }
        }
    });
    let (a, b) = two_nodes("fleet-sync", |c| {
        c.sealer = search_control::Sealer::from_secret(SECRET);
        c.node_settings.push((search_es::xpack::entsearch::sync::ALLOW_PRIVATE.into(), "true".into()));
    })
    .await;
    let http = reqwest::Client::new();
    let (s, c) = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": "sync"}))).await;
    assert_eq!(s, 200, "{c}");
    let pw = c["password"].as_str().unwrap().to_string();
    let es = |n: &Node, method: reqwest::Method, path: &str, body: Option<Value>| call(&http, method, format!("{}{path}", n.rest), Some(("sync", &pw)), body);
    let (s, v) = es(&a, reqwest::Method::PUT, "/_connector/pg", Some(json!({"index_name": "content-pg", "is_native": true, "service_type": "postgresql"}))).await;
    assert_eq!(s, 201, "{v}");
    let values = json!({"values": {"host": "127.0.0.1", "port": pg.port(), "username": "roll", "password": "pw", "database": "shop", "tables": "*", "ssl_enabled": false}});
    let (s, v) = es(&a, reqwest::Method::PUT, "/_connector/pg/_configuration", Some(values)).await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = es(&a, reqwest::Method::POST, "/_connector/_sync_job", Some(json!({"id": "pg", "job_type": "full"}))).await;
    assert_eq!(s, 201, "{v}");
    let job = format!("/_connector/_sync_job/{}", v["id"].as_str().unwrap());
    eventually(20, async || {
        let (_, v) = es(&a, reqwest::Method::GET, &job, None).await;
        (v["status"] == "in_progress", v)
    })
    .await
    .expect("the sync runs on the owner");
    // `in_progress` comes before the sync dials: the hand-over starts once it holds the source.
    eventually(20, async || (held.load(std::sync::atomic::Ordering::SeqCst) == 1, ()))
        .await
        .expect("the first owner's sync holds its source");

    let key = search_control::cluster::key("sync");
    let (owner, other) = if a.cluster.owns(&key) { (&a, &b) } else { (&b, &a) };
    hang.store(false, std::sync::atomic::Ordering::SeqCst);
    owner.cluster.drain(Duration::from_secs(20)).await;
    // Long before the stale check (5 minutes), the next owner has run it again.
    let v = eventually(20, async || {
        let (_, v) = es(other, reqwest::Method::GET, &job, None).await;
        (v["status"] == "error", v)
    })
    .await
    .expect("the next owner resumes the sync");
    // Exactly once: the first owner's run stopped and let go of its source, and the next owner
    // connected once.
    eventually(20, async || (held.load(std::sync::atomic::Ordering::SeqCst) == 0, ()))
        .await
        .expect("the first owner's run let go of its source");
    assert_eq!(connections.load(std::sync::atomic::Ordering::SeqCst), 2, "the sync ran again once: {v}");
    assert!(!v["error"].as_str().unwrap_or_default().contains("stopped checking in"), "{v}");
    assert!(other.cluster.owns(&key));
}

/// A roll stream's topic into an index across the fleet (docs/search/guides/roll-streams.md): the
/// stream's owner and the cluster's owner are different nodes, so every page is read through the
/// records route's forward. The cluster's owner drains mid-sync and the next owner goes on from the
/// committed cursor: every record is in the index once, and no page before the cursor is sent
/// again. Asleep, the cluster is woken only once the topic has records past its cursor.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_link_moves_with_its_cluster_and_wakes_it() {
    let streams = StreamsFleet::new();
    let (a, b) = two_nodes_with(
        "fleet-stream",
        |c| {
            c.job_wake_interval = Some(Duration::from_millis(200));
            // Its every-second schedule is looked at that often while it sleeps (a minute at most
            // otherwise).
            c.stream_wake_look = Duration::from_millis(200);
            // Two pages a second: the drain lands mid-sync.
            c.node_settings.push((search_es::xpack::entsearch::sync::MAX_DOCS_PER_SECOND.into(), "1000".into()));
        },
        Some(&streams),
    )
    .await;
    let http = reqwest::Client::new();
    let (st, _, _) = a.broker.as_ref().unwrap().create_stream("shop", Default::default()).unwrap();
    let sid = st.id.clone();
    let (s, v) = call(&http, reqwest::Method::POST, format!("{}/v1/streams/{sid}/topics", a.api), None, Some(json!({"name": "orders", "partitions": 2}))).await;
    assert!(s < 300, "{s} {v}");
    let produce = |from: usize, to: usize| {
        let records: Vec<Value> = (from..to).map(|i| json!({"key": format!("o-{i}"), "value": {"n": i}})).collect();
        let req = call(&http, reqwest::Method::POST, format!("{}/v1/streams/{sid}/topics/orders/records", b.api), None, Some(json!({"records": records})));
        async move {
            let (s, v) = req.await;
            assert!(s < 300, "{s} {v}");
        }
    };
    const N: usize = 4000;
    for at in (0..N).step_by(500) {
        produce(at, at + 500).await;
    }
    // A cluster whose owner isn't the stream's.
    let stream_owner = a.cluster.preferred(&stream_broker::fleet::key(&sid)).unwrap().id;
    let name = (0..64).map(|i| format!("feed-{i}")).find(|n| a.cluster.preferred(&search_control::cluster::key(n)).is_some_and(|o| o.id != stream_owner)).unwrap();
    let (s, c) = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": name}))).await;
    assert_eq!(s, 200, "{c}");
    let pw = c["password"].as_str().unwrap().to_string();
    let es = |n: &Node, method: reqwest::Method, path: &str, body: Option<Value>| call(&http, method, format!("{}{path}", n.rest), Some((name.as_str(), pw.as_str())), body);
    let link = json!({"stream": "shop", "topic": "orders", "id": "feed", "interval": "* * * * * ?"});
    let (s, v) = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters/{name}/connectors/roll-stream", b.api), None, Some(link)).await;
    assert_eq!(s, 201, "{v}");
    let key = search_control::cluster::key(&name);
    let (owner, other) = if a.cluster.owns(&key) { (&a, &b) } else { (&b, &a) };
    assert_ne!(owner.cluster.node_id(), stream_owner, "the cluster's owner reads the stream through the forward");
    let jobs = |n: &Node| {
        let r = es(n, reqwest::Method::GET, "/_connector/_sync_job?connector_id=feed&size=100", None);
        async move { r.await.1["results"].as_array().cloned().unwrap_or_default() }
    };
    // Two pages in (more than one page is ever sent again), the owner drains.
    eventually(30, async || {
        let j = jobs(owner).await;
        (j.iter().any(|j| j["status"] == "in_progress" && j["indexed_document_count"].as_i64().unwrap_or(0) >= 1000), j)
    })
    .await
    .expect("the sync runs on the cluster's owner");
    owner.cluster.drain(Duration::from_secs(20)).await;
    let count = |n: &Node| {
        let refresh = es(n, reqwest::Method::POST, "/content-orders/_refresh", None);
        let counted = es(n, reqwest::Method::GET, "/content-orders/_count", None);
        async move {
            refresh.await;
            counted.await.1["count"].as_i64().unwrap_or(-1)
        }
    };
    eventually(60, async || {
        let n = count(other).await;
        (n == N as i64, n)
    })
    .await
    .expect("the next owner finishes the topic");
    // Every record once; only the page in flight at the drain was sent twice.
    let (_, hits) = es(other, reqwest::Method::POST, "/content-orders/_search", Some(json!({"size": N, "version": true, "_source": false}))).await;
    let hits = hits["hits"]["hits"].as_array().cloned().unwrap_or_default();
    assert_eq!(hits.len(), N);
    let again = hits.iter().filter(|h| h["_version"].as_i64() != Some(1)).count();
    assert!(again <= search_es::xpack::entsearch::sync::stream::PAGE_RECORDS, "{again} records indexed again: the next owner didn't resume from the cursor");

    // Asleep: nothing past the cursor keeps it asleep through the sweeps; records past it wake it.
    eventually(30, async || {
        let j = jobs(other).await;
        (!j.iter().any(|j| matches!(j["status"].as_str(), Some("pending" | "in_progress"))), j)
    })
    .await
    .expect("the sync settles");
    assert!(other.control.node.unload(&name).await);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(![&a, &b].iter().any(|n| n.control.node.loaded().iter().any(|l| **l == *name)), "woken with nothing to read");
    produce(N, N + 10).await;
    eventually(30, async || {
        let loaded = other.control.node.loaded();
        (loaded.iter().any(|l| **l == *name), loaded)
    })
    .await
    .expect("records past the cursor wake the cluster");
    eventually(30, async || {
        let n = count(other).await;
        (n == N as i64 + 10, n)
    })
    .await
    .expect("the woken cluster reads them");
}

/// A scroll and a point in time whose parts live on two owner nodes: the local cluster's on
/// its owner, the remote's on the other, each reached through the signed forward; pages go
/// through either front.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_scroll_over_clusters_on_two_nodes_pages_through_either_front() {
    let leases = MemoryStore::new();
    let objects = search_store::test_objects("fleet-ccs-scroll");
    let catalog = Arc::new(search_control::store::Store::memory().unwrap());
    let a = node("a", &leases, &objects, &catalog).await;
    let b = node("b", &leases, &objects, &catalog).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while a.cluster.nodes().len() != 2 || b.cluster.nodes().len() != 2 {
        assert!(tokio::time::Instant::now() < deadline, "the nodes never saw each other");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let http = reqwest::Client::new();
    let owner_of = |name: &str| if a.cluster.owns(&search_control::cluster::key(name)) { "a" } else { "b" };
    let (s, c) = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": "home"}))).await;
    assert_eq!(s, 200, "{c}");
    let pw = c["password"].as_str().unwrap().to_string();
    let index = |name: String, pw: String, ns: Vec<i64>| {
        let http = http.clone();
        let rest = a.rest.clone();
        async move {
            for n in ns {
                let (s, v) = call(&http, reqwest::Method::PUT, format!("{rest}/items/_doc/{n}?refresh=true"), Some((&name, &pw)), Some(json!({"n": n}))).await;
                assert_eq!(s, 201, "{v}");
            }
        }
    };
    index("home".into(), pw.clone(), vec![1, 3, 5, 7]).await;
    let mut away = None;
    for i in 0..16 {
        let name = format!("away-{i}");
        let (s, c) = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": name}))).await;
        assert_eq!(s, 200, "{c}");
        // Writing loads it on its owner.
        index(name.clone(), c["password"].as_str().unwrap().to_string(), vec![0, 2, 4, 6, 8]).await;
        if owner_of(&name) != owner_of("home") {
            away = Some(name);
            break;
        }
    }
    let away = away.expect("some cluster lands on the other node");
    let (s, v) = call(&http, reqwest::Method::PUT, format!("{}/v1/search/clusters/home/remotes/away", b.api), None, Some(json!({"cluster": away}))).await;
    assert_eq!(s, 200, "{v}");
    let fronts = [&a, &b];
    let (s, v) = call(&http, reqwest::Method::POST, format!("{}/items,away:items/_search?scroll=1m", a.rest), Some(("home", &pw)), Some(json!({"size": 3, "sort": [{"n": "asc"}]}))).await;
    assert_eq!(s, 200, "{v}");
    let id = v["_scroll_id"].as_str().unwrap().to_string();
    let mut seen: Vec<i64> = v["hits"]["hits"].as_array().unwrap().iter().map(|h| h["_source"]["n"].as_i64().unwrap()).collect();
    for i in 0.. {
        let (s, v) = call(&http, reqwest::Method::POST, format!("{}/_search/scroll", fronts[i % 2].rest), Some(("home", &pw)), Some(json!({"scroll_id": id, "scroll": "1m"}))).await;
        assert_eq!(s, 200, "{v}");
        let hits = v["hits"]["hits"].as_array().unwrap();
        if hits.is_empty() {
            break;
        }
        seen.extend(hits.iter().map(|h| h["_source"]["n"].as_i64().unwrap()));
    }
    assert_eq!(seen, (0..9).collect::<Vec<i64>>());
    let (s, v) = call(&http, reqwest::Method::DELETE, format!("{}/_search/scroll", b.rest), Some(("home", &pw)), Some(json!({"scroll_id": id}))).await;
    assert_eq!(s, 200, "{v}");
    // A point in time over both, searched and closed through the other front.
    let (s, v) = call(&http, reqwest::Method::POST, format!("{}/items,away:items/_pit?keep_alive=1m", a.rest), Some(("home", &pw)), None).await;
    assert_eq!(s, 200, "{v}");
    let pit = v["id"].as_str().unwrap().to_string();
    let (s, v) = call(&http, reqwest::Method::POST, format!("{}/_search", b.rest), Some(("home", &pw)), Some(json!({"pit": {"id": pit}, "size": 20, "sort": [{"n": "desc"}]}))).await;
    let ns: Vec<i64> = v["hits"]["hits"].as_array().map(|a| a.iter().map(|h| h["_source"]["n"].as_i64().unwrap()).collect()).unwrap_or_default();
    assert_eq!((s, ns), (200, (0..9).rev().collect::<Vec<i64>>()), "{v}");
    let (s, v) = call(&http, reqwest::Method::DELETE, format!("{}/_pit", b.rest), Some(("home", &pw)), Some(json!({"id": pit}))).await;
    assert_eq!((s, v["succeeded"].as_bool()), (200, Some(true)), "{v}");
    let (home_node, away_node) = if owner_of("home") == "a" { (&a, &b) } else { (&b, &a) };
    assert!(!home_node.control.node.loaded().iter().any(|n| **n == *away), "the remote's parts run only on its owner");
    assert!(away_node.control.node.loaded().iter().any(|n| **n == *away));
}

/// Index lifecycle management runs on its own on a node: an index under a policy whose `hot`
/// phase starts at once rolls over after its first document, with no request asking for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ilm_rolls_an_index_over_on_its_own() {
    let leases = MemoryStore::new();
    let objects = search_store::test_objects("fleet-ilm");
    let catalog = Arc::new(search_control::store::Store::memory().unwrap());
    let a = node("a", &leases, &objects, &catalog).await;
    let http = reqwest::Client::new();
    let (s, c) = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": "logs"}))).await;
    assert_eq!(s, 200, "{c}");
    let pw = c["password"].as_str().unwrap().to_string();
    let es = |method: reqwest::Method, path: &str, body: Option<Value>| call(&http, method, format!("{}{path}", a.rest), Some(("logs", &pw)), body);
    let (s, v) = es(reqwest::Method::PUT, "/_cluster/settings", Some(json!({"persistent": {"indices.lifecycle.poll_interval": "1s"}}))).await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = es(reqwest::Method::PUT, "/_ilm/policy/roll", Some(json!({"policy": {"phases": {"hot": {"min_age": "0ms", "actions": {"rollover": {"max_docs": 1}}}}}}))).await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = es(reqwest::Method::PUT, "/app-000001", Some(json!({"settings": {"index.lifecycle.name": "roll", "index.lifecycle.rollover_alias": "app"}, "aliases": {"app": {"is_write_index": true}}}))).await;
    assert_eq!(s, 200, "{v}");
    // The index enters `hot` by itself.
    eventually(10, async || {
        let (_, v) = es(reqwest::Method::GET, "/app-000001/_ilm/explain", None).await;
        (v["indices"]["app-000001"]["phase"] == "hot", v)
    })
    .await
    .expect("the index enters the hot phase");
    let (s, v) = es(reqwest::Method::POST, "/app/_doc?refresh=true", Some(json!({"n": 1}))).await;
    assert_eq!(s, 201, "{v}");
    eventually(10, async || {
        let (_, v) = es(reqwest::Method::GET, "/_alias/app", None).await;
        (v["app-000002"]["aliases"]["app"]["is_write_index"] == true, v)
    })
    .await
    .expect("the first document rolls the index over");
}

/// A node still on a shorter history configuration keeps what another node's promises: every
/// node keeps the largest window of the nodes recently seen, in its checks and in its store, from
/// its next refresh on, whatever singletons it holds (b and c start first: one takes them, the
/// other holds none).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_node_keeps_the_longest_window_the_fleet_promises() {
    let leases = MemoryStore::new();
    let objects = search_store::test_objects("windows");
    let catalog = Arc::new(search_control::store::Store::memory().unwrap());
    let (tick, two_days) = (Duration::from_millis(200), Duration::from_secs(2 * 86_400));
    let b = node_with("b", &leases, &objects, &catalog, |c| c.purge_interval = Some(tick)).await;
    let c = node_with("c", &leases, &objects, &catalog, |c| c.purge_interval = Some(tick)).await;
    let (s, v) = call(&reqwest::Client::new(), reqwest::Method::POST, format!("{}/v1/search/clusters", b.api), None, Some(json!({"name": "win"}))).await;
    assert_eq!((s, &v["history_window_s"]), (200, &json!(86_400)), "{v}");
    let a = node_with("a", &leases, &objects, &catalog, |c| (c.history_retention, c.history_max, c.purge_interval) = (two_days, two_days, Some(tick))).await;
    for (n, name) in [(&a, "a"), (&b, "b"), (&c, "c")] {
        let seen = eventually(10, async || {
            let w = (n.control.history_max_s(), n.control.data.history_window("win"), n.control.data.history_window("never-registered"));
            (w == (172_800, 172_800_000, 172_800_000), w)
        })
        .await;
        assert!(seen.is_ok(), "{name} never kept a's window: {seen:?}");
    }
}

/// A reset asked of a node that doesn't own the branch runs on its owner, whose load carries it
/// out under its claim (the commit points are fenced writes): either front reads the copy's data.
/// So does a reset to a moment, whose undo copy and point-in-time copy are made there too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_branch_resets_on_its_owner() {
    use reqwest::Method;
    let (a, b) = two_nodes("reset", |_| {}).await;
    let http = reqwest::Client::new();
    let (s, p) = call(&http, Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": "rsf"}))).await;
    assert_eq!(s, 200, "{p}");
    let (s, v) = call(&http, Method::PUT, format!("{}/docs/_doc/1?refresh=true", a.rest), Some(("rsf", p["password"].as_str().unwrap())), Some(json!({"v": "seed"}))).await;
    assert_eq!(s, 201, "{v}");
    let (s, br) = call(&http, Method::POST, format!("{}/v1/search/clusters/rsf/branches", a.api), None, Some(json!({"name": "pv-rsf"}))).await;
    assert_eq!(s, 200, "{br}");
    let auth = Some(("pv-rsf", br["password"].as_str().unwrap()));
    let put = async |v: &str| call(&http, Method::PUT, format!("{}/docs/_doc/1?refresh=true", a.rest), auth, Some(json!({"v": v}))).await.0;
    assert_eq!(put("A").await, 200);
    let (s, copy) = call(&http, Method::POST, format!("{}/v1/search/clusters/pv-rsf/branches", b.api), None, Some(json!({"name": "pv-rsf-copy"}))).await;
    assert_eq!(s, 200, "{copy}");
    assert_eq!(put("B").await, 200);
    let key = search_control::cluster::key("pv-rsf");
    let other = if a.cluster.owns(&key) { &b } else { &a };
    let (s, v) = call(&http, Method::POST, format!("{}/v1/search/clusters/pv-rsf/reset", other.api), None, Some(json!({"from": "pv-rsf-copy"}))).await;
    assert_eq!(s, 200, "{v}");
    for n in [&a, &b] {
        let (s, v) = call(&http, Method::GET, format!("{}/docs/_doc/1", n.rest), auth, None).await;
        assert_eq!((s, &v["_source"]["v"]), (200, &json!("A")), "{v}");
    }
    let t = search_control::control::now() + 1;
    while search_control::meter::now_ms() <= t * 1000 + 5 {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(put("C").await, 200);
    let (s, v) = call(&http, Method::POST, format!("{}/v1/search/clusters/pv-rsf/reset", other.api), None, Some(json!({"at": t}))).await;
    assert_eq!((s, &v["reset"]), (200, &json!("applied")), "{v}");
    for n in [&a, &b] {
        let (s, v) = call(&http, Method::GET, format!("{}/docs/_doc/1", n.rest), auth, None).await;
        assert_eq!((s, &v["_source"]["v"]), (200, &json!("A")), "{v}");
    }
}

/// Cross-cluster replication on the fleet (docs/search/cross-cluster-replication.md): a follower
/// whose cluster lives on another node than its leader is authorized on the leader's owner
/// through the signed forward, reads its leader from object storage where it runs, and when its
/// node drains the next owner continues from the follower's commit point, with every document
/// its leader has and none twice. Its poll is an hour away throughout: what moves it is the
/// leader's owner telling it, through the signed internal call to another node and in process
/// once the follower's cluster has moved to the leader's node.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_follower_follows_a_leader_on_another_node_and_moves_with_its_cluster() {
    let (a, b) = two_nodes("fleet-ccr", |c| {
        c.follow.poll = Duration::from_secs(3600);
        c.follow.idle_poll = Duration::from_secs(3600);
    })
    .await;
    let http = reqwest::Client::new();
    let owner_of = |name: &str| if a.cluster.owns(&search_control::cluster::key(name)) { "a" } else { "b" };
    let (s, c) = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": "lead"}))).await;
    assert_eq!(s, 200, "{c}");
    let lead_pw = c["password"].as_str().unwrap().to_string();
    for i in 0..3 {
        let (s, v) = call(&http, reqwest::Method::PUT, format!("{}/logs/_doc/{i}?refresh=true", a.rest), Some(("lead", &lead_pw)), Some(json!({"n": i}))).await;
        assert_eq!(s, 201, "{v}");
    }
    // A follower cluster that lands on the other node.
    let mut copy = None;
    for i in 0..16 {
        let name = format!("copy-{i}");
        let (s, c) = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": name}))).await;
        assert_eq!(s, 200, "{c}");
        let pw = c["password"].as_str().unwrap().to_string();
        assert_eq!(call(&http, reqwest::Method::GET, format!("{}/", a.rest), Some((&name, &pw)), None).await.0, 200);
        if owner_of(&name) != owner_of("lead") {
            copy = Some((name, pw));
            break;
        }
    }
    let (copy, copy_pw) = copy.expect("some cluster lands on the other node");
    let auth = Some((copy.as_str(), copy_pw.as_str()));
    let (s, v) = call(&http, reqwest::Method::PUT, format!("{}/v1/search/clusters/{copy}/remotes/leader", b.api), None, Some(json!({"cluster": "lead", "access": {"replication": [{"names": ["logs"]}]}}))).await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = call(&http, reqwest::Method::PUT, format!("{}/logs-copy/_ccr/follow?wait_for_active_shards=1", a.rest), auth, Some(json!({"remote_cluster": "leader", "leader_index": "logs"}))).await;
    assert_eq!((s, v["index_following_started"].as_bool()), (200, Some(true)), "{v}");
    let count = |front: &Node| {
        let (http, url) = (http.clone(), format!("{}/logs-copy/_count", front.rest));
        let auth = (copy.clone(), copy_pw.clone());
        async move { call(&http, reqwest::Method::GET, url, Some((&auth.0, &auth.1)), None).await.1["count"].as_i64() }
    };
    assert_eq!(count(&a).await, Some(3));
    // The grant is the catalog's: every node sees it, and the leader stays where it was.
    assert_eq!(b.control.follow_grants("lead").await.unwrap().len(), 1);
    let (lead_node, copy_node) = if owner_of("lead") == "a" { (&a, &b) } else { (&b, &a) };
    assert!(!copy_node.control.node.loaded().iter().any(|n| &**n == "lead"), "the follower reads objects: its leader isn't loaded on its node");

    // The leader goes on; its owner tells the follower's, on the other node.
    let (s, v) = call(&http, reqwest::Method::PUT, format!("{}/logs/_doc/3?refresh=true", a.rest), Some(("lead", &lead_pw)), Some(json!({"n": 3}))).await;
    assert_eq!(s, 201, "{v}");
    eventually(30, async || {
        let n = count(&a).await;
        (n == Some(4), n)
    })
    .await
    .expect("the leader's owner told the follower's owner");

    // The follower's node drains: the leader's node takes the follower's cluster at its next
    // request and continues from its commit point.
    copy_node.cluster.drain(Duration::from_secs(20)).await;
    let (s, v) = call(&http, reqwest::Method::PUT, format!("{}/logs/_doc/4?refresh=true", lead_node.rest), Some(("lead", &lead_pw)), Some(json!({"n": 4}))).await;
    assert_eq!(s, 201, "{v}");
    eventually(30, async || {
        let n = count(lead_node).await;
        (n == Some(5), n)
    })
    .await
    .expect("the next owner continues following");
    assert!(lead_node.cluster.owns(&search_control::cluster::key(&copy)), "the follower's cluster moved");
    let (s, v) = call(&http, reqwest::Method::GET, format!("{}/logs-copy/_ccr/info", lead_node.rest), auth, None).await;
    assert_eq!((s, v["follower_indices"][0]["status"].as_str()), (200, Some("active")), "{v}");
    // Told where it runs now.
    let (s, v) = call(&http, reqwest::Method::PUT, format!("{}/logs/_doc/5?refresh=true", copy_node.rest), Some(("lead", &lead_pw)), Some(json!({"n": 5}))).await;
    assert_eq!(s, 201, "{v}");
    eventually(30, async || {
        let n = count(copy_node).await;
        (n == Some(6), n)
    })
    .await
    .expect("the notification follows the follower's cluster to its new owner");
}

/// Cluster `lead` on node `b`, and `copy` on node `a` that follows indices of it, none of whose followers looks without a reason.
struct Followed {
    a: Node,
    b: Node,
    http: reqwest::Client,
    /// Name, password and id.
    lead: (String, String, String),
    copy: (String, String, String),
}

impl Followed {
    /// The longest a follower waits between two looks.
    const IDLE: Duration = Duration::from_millis(200);
    const RAISE: Duration = Duration::from_millis(300);

    async fn new(name: &str, catalog: &Arc<search_control::store::Store>, indices: &[&str]) -> Self {
        let (leases, objects) = (MemoryStore::new(), search_store::test_objects(name));
        let set = |c: &mut SearchConfig| {
            c.follow.poll = Duration::from_millis(50);
            c.follow.idle_poll = Self::IDLE;
            c.follow.check_ttl = Duration::ZERO;
            c.follow.raise_every = Self::RAISE;
            // None comes by itself during a test.
            c.follow.full_look = Duration::from_secs(400 * 86_400 * 365);
            c.sync_objects = true;
        };
        let a = node_with("a", &leases, &objects, catalog, set).await;
        let b = node_with("b", &leases, &objects, catalog, set).await;
        eventually(20, async || (a.cluster.nodes().len() == 2 && b.cluster.nodes().len() == 2, ())).await.expect("the nodes see each other");
        let http = reqwest::Client::new();
        let mut made = Vec::new();
        for (node, start) in [(&b, "lead"), (&a, "copy")] {
            let name = placed_on(node, start);
            let (s, c) = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": name}))).await;
            assert_eq!(s, 200, "{c}");
            made.push((name, c["password"].as_str().unwrap().to_string(), c["id"].as_str().unwrap().to_string()));
        }
        let (copy, lead) = (made.pop().unwrap(), made.pop().unwrap());
        let f = Self { a, b, http, lead, copy };
        for index in indices {
            f.on_lead(reqwest::Method::PUT, &format!("/{index}/_doc/0?refresh=true"), json!({"n": 0})).await;
        }
        let link = json!({"cluster": f.lead.0, "access": {"replication": [{"names": ["*"]}]}});
        let (s, v) = call(&f.http, reqwest::Method::PUT, format!("{}/v1/search/clusters/{}/remotes/leader", f.a.api, f.copy.0), None, Some(link)).await;
        assert_eq!(s, 200, "{v}");
        for index in indices {
            let follow = json!({"remote_cluster": "leader", "leader_index": index});
            let (s, v) = f.es(&f.copy, reqwest::Method::PUT, &format!("/{index}/_ccr/follow?wait_for_active_shards=1"), Some(follow)).await;
            assert_eq!(s, 200, "{v}");
        }
        f.quiet("after the follow").await;
        f
    }

    /// A request of `c`'s own user, through node `a`.
    async fn es(&self, c: &(String, String, String), method: reqwest::Method, path: &str, body: Option<Value>) -> (u16, Value) {
        call(&self.http, method, format!("{}{path}", self.a.rest), Some((&c.0, &c.1)), body).await
    }

    async fn on_lead(&self, method: reqwest::Method, path: &str, body: Value) {
        let (s, v) = self.es(&self.lead, method, path, Some(body).filter(|b| !b.is_null())).await;
        assert!(s < 300, "{path}: {s} {v}");
    }

    async fn add_field(&self, name: &str) {
        self.on_lead(reqwest::Method::PUT, "/logs/_mapping", json!({"properties": {name: {"type": "keyword"}}})).await;
    }

    async fn field_comes(&self, name: &str) {
        eventually(20, async || {
            let (_, v) = self.es(&self.copy, reqwest::Method::GET, "/logs/_mapping", None).await;
            (!v["logs"]["mappings"]["properties"][name].is_null(), v)
        })
        .await
        .unwrap_or_else(|v| panic!("the leader's field {name} never came: {v}"));
    }

    fn looks(&self) -> u64 {
        self.a.control.node.get_loaded(&self.copy.0).expect("the follower is loaded").data.as_ref().unwrap().follow_looks.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Until there was no look for ten times as long as a follower waits between two at most.
    async fn quiet(&self, when: &str) {
        eventually(30, async || {
            let before = self.looks();
            tokio::time::sleep(Self::IDLE * 10).await;
            (self.looks() == before, self.looks() - before)
        })
        .await
        .unwrap_or_else(|n| panic!("{when}: {n} looks, and nothing is new"));
    }

    /// The change numbers of the leader's grants.
    async fn numbers(&self) -> Vec<i64> {
        self.a.control.follow_grants(&self.lead.2).await.unwrap().iter().map(|g| g.change).collect()
    }
}

/// A catalog in `dir`, and another way in, as SQLite's own tools have. None where the tests run on Postgres.
fn catalog_in(dir: &std::path::Path) -> Option<(Arc<search_control::store::Store>, code_sql::Db)> {
    if std::env::var(code_sql::TEST_DATABASE_ENV).is_ok_and(|v| !v.is_empty()) {
        return None;
    }
    let path = dir.join("search.db");
    let store = search_control::store::Store::open(&path, search_control::control::node_key(dir).unwrap(), None).unwrap();
    Some((Arc::new(store), code_sql::Db::open_sqlite(&path, Default::default()).unwrap()))
}

/// The catalog takes no change number while this trigger is there, and everything else.
const REFUSES: &str = "CREATE TRIGGER refuses BEFORE UPDATE OF change ON search_follow_grants BEGIN SELECT RAISE(ABORT, 'not now'); END";

/// A follower whose leader says it wrote nothing new doesn't look at its storage, and it finds everything that is new: what no
/// message tells it (a mapping, a commit point, a deleted index), what it's told, and its leader's next owner. Under an owner that
/// doesn't say, it looks every time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_follower_looks_when_its_leader_has_something_new() {
    let f = Followed::new("fleet-ccr-mark", &Arc::new(search_control::store::Store::memory().unwrap()), &["logs", "gone"]).await;

    let before = f.looks();
    f.add_field("one").await;
    f.field_comes("one").await;
    assert!(f.looks() > before);
    f.quiet("after a mapping").await;

    let before = f.looks();
    // A write is told in a message, which can be lost: the number goes up all the same.
    let was = f.numbers().await;
    f.on_lead(reqwest::Method::PUT, "/logs/_doc/1?refresh=true", json!({"n": 1})).await;
    eventually(20, async || (f.numbers().await != was, ())).await.expect("a write raises the number");
    let has = async |n: i64| {
        eventually(20, async || {
            let (_, v) = f.es(&f.copy, reqwest::Method::GET, "/logs/_count", None).await;
            (v["count"].as_i64() == Some(n), v)
        })
        .await
        .unwrap_or_else(|v| panic!("{n} documents: {v}"));
    };
    has(2).await;
    f.quiet("after a write").await;
    let written = f.looks();
    assert!(written > before);
    f.on_lead(reqwest::Method::POST, "/logs/_flush?force=true", Value::Null).await;
    eventually(20, async || (f.looks() > written, ())).await.expect("a commit point is something new");
    f.quiet("after a commit point").await;

    // Changes while it looks: the last one comes, whatever it looked at meanwhile.
    for round in 0..12 {
        let wait = Duration::from_millis(37 * round % 290);
        tokio::time::sleep(wait).await;
        f.add_field(&format!("quick{round}")).await;
    }
    f.field_comes("quick11").await;
    f.quiet("after many mappings").await;

    f.on_lead(reqwest::Method::DELETE, "/gone", Value::Null).await;
    eventually(20, async || {
        let (_, v) = f.es(&f.copy, reqwest::Method::GET, "/gone/_ccr/stats", None).await;
        (v["indices"][0]["shards"][0]["fatal_exception"]["reason"].as_str().is_some_and(|r| r.contains("no such index")), v)
    })
    .await
    .expect("the follower of a deleted index stops");
    f.quiet("after a deletion").await;

    // The leader moves to the other node, which says so itself.
    let key = search_control::cluster::key(&f.lead.0);
    let before = f.b.cluster.epoch(&key).expect("the leader's node");
    f.b.cluster.drain(Duration::from_secs(20)).await;
    f.on_lead(reqwest::Method::PUT, "/logs/_doc/2?refresh=true", json!({"n": 2})).await;
    has(3).await;
    let now = f.a.cluster.epoch(&key).expect("it's here now");
    assert!(now > before);
    eventually(20, async || {
        let g = f.a.control.follow_grants(&f.lead.2).await.unwrap();
        (g.iter().all(|g| g.raised_by == Some(now)), g)
    })
    .await
    .expect("the next owner raises the number");
    f.quiet("under the next owner").await;

    // As if somebody raised it who isn't the owner any more, or the owner didn't: no mark to go by.
    let g = f.a.control.follow_grants(&f.lead.2).await.unwrap();
    let all: Vec<_> = g.iter().map(|g| (f.lead.2.clone(), g.index_uuid.clone(), now + 1)).collect();
    f.a.control.store.raise_changes(&all).await.unwrap();
    let before = f.looks();
    eventually(20, async || (f.looks() >= before + 10, f.looks() - before)).await.expect("it looks every time");
}

/// What the catalog didn't take is raised later, though nothing changes any more. And however much a leader writes, each of its
/// indices' numbers goes up once in so long at most.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_number_the_catalog_refused_is_raised_later() {
    let dir = tempfile::tempdir().unwrap();
    let Some((catalog, sql)) = catalog_in(dir.path()) else { return };
    let indices = ["logs", "i1", "i2", "i3", "i4", "i5"];
    let f = Followed::new("fleet-ccr-refused", &catalog, &indices).await;
    sql.execute(REFUSES, ()).unwrap();
    let was = f.numbers().await;
    f.add_field("late").await;
    tokio::time::sleep(Followed::RAISE * 5).await;
    assert_eq!(f.numbers().await, was, "the catalog refuses");
    sql.execute("DROP TRIGGER refuses", ()).unwrap();
    f.field_comes("late").await;
    f.quiet("after that").await;

    let (was, began) = (f.numbers().await, std::time::Instant::now());
    let mut n = 1;
    while began.elapsed() < Followed::RAISE * 10 {
        for index in indices {
            f.on_lead(reqwest::Method::PUT, &format!("/{index}/_doc/{n}"), json!({"n": n})).await;
        }
        n += 1;
    }
    let most = began.elapsed().as_millis() as i64 / Followed::RAISE.as_millis() as i64 + 1;
    let now = f.numbers().await;
    assert_eq!((was.len(), now.len()), (indices.len(), indices.len()));
    for (was, now) in was.iter().zip(&now) {
        // (A leader tells once in a second what it logged.)
        assert!((1..=most).contains(&(now - was)), "{} times in {n} rounds, {most} at most", now - was);
    }
}

/// A task that writes after its request was answered, with no request after it: its followers have all of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_a_background_task_writes_is_found() {
    let f = Followed::new("fleet-ccr-task", &Arc::new(search_control::store::Store::memory().unwrap()), &["logs"]).await;
    for n in 1..=30 {
        f.on_lead(reqwest::Method::PUT, &format!("/source/_doc/s{n}{}", if n == 30 { "?refresh=true" } else { "" }), json!({"n": n})).await;
    }
    // The first task makes the index that tasks' results are kept in, a change of the cluster's state, which followers find by
    // itself: so there's one before.
    let task = async |to: &str, a_second: u32| {
        let copy = json!({"source": {"index": "source", "size": 10}, "dest": {"index": to}});
        f.on_lead(reqwest::Method::POST, &format!("/_reindex?wait_for_completion=false&requests_per_second={a_second}"), copy).await;
    };
    task("elsewhere", 100).await;
    eventually(20, async || {
        let (_, v) = f.es(&f.lead, reqwest::Method::GET, "/.tasks/_count", None).await;
        (v["count"].as_i64() == Some(1), v)
    })
    .await
    .unwrap_or_else(|v| panic!("the first task never ended: {v}"));
    f.quiet("before the task").await;
    // Ten at a time, one every two and a half seconds: longer than the leader goes on telling after a write, so nothing that the
    // request's own writes began covers the rest.
    task("logs", 4).await;
    eventually(20, async || {
        let (_, v) = f.es(&f.copy, reqwest::Method::GET, "/logs/_count", None).await;
        (v["count"].as_i64() == Some(31), v)
    })
    .await
    .unwrap_or_else(|v| panic!("what the task wrote never came: {v}"));
}

/// A leader's owner that dies after it stored something and before it said so: its lease runs out, and its followers look.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_a_dead_owner_didnt_say_is_found() {
    let dir = tempfile::tempdir().unwrap();
    let Some((catalog, sql)) = catalog_in(dir.path()) else { return };
    let f = Followed::new("fleet-ccr-dead", &catalog, &["logs"]).await;
    sql.execute(REFUSES, ()).unwrap();
    let was = f.numbers().await;
    f.add_field("unsaid").await;
    f.b.cluster.fault_kill();
    f.field_comes("unsaid").await;
    assert_eq!(f.numbers().await, was, "nobody said so");
}

/// A resume whose follower cluster's owner drains while it runs: whatever the resume answered,
/// the record and what follows agree. An answered resume follows on the next owner; one that
/// didn't get that far leaves the follower paused, and a resume there works. Either way the
/// follower then has every document its leader has (told by the leader's owner: its poll is an
/// hour away).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resume_whose_owner_drains_mid_settle_follows_on_the_next_owner() {
    let (a, b) = two_nodes("fleet-ccr-resume-drain", |c| {
        c.follow.poll = Duration::from_secs(3600);
        c.follow.idle_poll = Duration::from_secs(3600);
    })
    .await;
    let http = reqwest::Client::new();
    let owner_of = |name: &str| if a.cluster.owns(&search_control::cluster::key(name)) { "a" } else { "b" };
    let (s, c) = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": "lead"}))).await;
    assert_eq!(s, 200, "{c}");
    let lead_pw = c["password"].as_str().unwrap().to_string();
    for i in 0..50 {
        let (s, v) = call(&http, reqwest::Method::PUT, format!("{}/logs/_doc/{i}", a.rest), Some(("lead", &lead_pw)), Some(json!({"n": i}))).await;
        assert_eq!(s, 201, "{v}");
    }
    let mut copy = None;
    for i in 0..16 {
        let name = format!("copy-{i}");
        let (s, c) = call(&http, reqwest::Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": name}))).await;
        assert_eq!(s, 200, "{c}");
        let pw = c["password"].as_str().unwrap().to_string();
        assert_eq!(call(&http, reqwest::Method::GET, format!("{}/", a.rest), Some((&name, &pw)), None).await.0, 200);
        if owner_of(&name) != owner_of("lead") {
            copy = Some((name, pw));
            break;
        }
    }
    let (copy, copy_pw) = copy.expect("some cluster lands on the other node");
    let auth = Some((copy.as_str(), copy_pw.as_str()));
    let (s, v) = call(&http, reqwest::Method::PUT, format!("{}/v1/search/clusters/{copy}/remotes/leader", b.api), None, Some(json!({"cluster": "lead", "access": {"replication": [{"names": ["logs"]}]}}))).await;
    assert_eq!(s, 200, "{v}");
    let (s, v) = call(&http, reqwest::Method::PUT, format!("{}/logs-copy/_ccr/follow?wait_for_active_shards=1", a.rest), auth, Some(json!({"remote_cluster": "leader", "leader_index": "logs"}))).await;
    assert_eq!(s, 200, "{v}");
    let (lead_node, copy_node) = if owner_of("lead") == "a" { (&a, &b) } else { (&b, &a) };
    let (s, v) = call(&http, reqwest::Method::POST, format!("{}/logs-copy/_ccr/pause_follow", copy_node.rest), auth, None).await;
    assert_eq!(s, 200, "{v}");
    // Paused: the leader goes on, with a flush in between (the resume rebases).
    for i in 50..100 {
        let (s, v) = call(&http, reqwest::Method::PUT, format!("{}/logs/_doc/{i}", lead_node.rest), Some(("lead", &lead_pw)), Some(json!({"n": i}))).await;
        assert_eq!(s, 201, "{v}");
    }
    call(&http, reqwest::Method::POST, format!("{}/logs/_flush", lead_node.rest), Some(("lead", &lead_pw)), None).await;
    for i in 100..120 {
        let (s, v) = call(&http, reqwest::Method::PUT, format!("{}/logs/_doc/{i}?refresh=true", lead_node.rest), Some(("lead", &lead_pw)), Some(json!({"n": i}))).await;
        assert_eq!(s, 201, "{v}");
    }
    // The resume, to the follower's owner, and its drain at once.
    let resume_url = format!("{}/logs-copy/_ccr/resume_follow", copy_node.rest);
    let t = std::time::Instant::now();
    let resume = {
        let (http, url, auth) = (http.clone(), resume_url.clone(), (copy.clone(), copy_pw.clone()));
        tokio::spawn(async move {
            let r = call(&http, reqwest::Method::POST, url, Some((&auth.0, &auth.1)), None).await;
            (r, t.elapsed())
        })
    };
    tokio::time::sleep(Duration::from_millis(5)).await;
    let drain_at = t.elapsed();
    copy_node.cluster.drain(Duration::from_secs(20)).await;
    let drained = t.elapsed();
    let ((s, v), took) = resume.await.unwrap();
    let _ = (took, drain_at, drained);
    let info = |front: &Node| {
        let (http, url) = (http.clone(), format!("{}/logs-copy/_ccr/info", front.rest));
        let auth = (copy.clone(), copy_pw.clone());
        async move { call(&http, reqwest::Method::GET, url, Some((&auth.0, &auth.1)), None).await.1["follower_indices"][0]["status"].as_str().map(str::to_string) }
    };
    let count = |front: &Node| {
        let (http, url) = (http.clone(), format!("{}/logs-copy/_count", front.rest));
        let auth = (copy.clone(), copy_pw.clone());
        async move { call(&http, reqwest::Method::GET, url, Some((&auth.0, &auth.1)), None).await.1["count"].as_i64() }
    };
    let status = info(lead_node).await;
    assert!(lead_node.cluster.owns(&search_control::cluster::key(&copy)), "the follower's cluster moved");
    if s == 200 {
        assert_eq!(status.as_deref(), Some("active"), "an answered resume follows on the next owner: {v}");
    } else if status.as_deref() != Some("active") {
        assert_eq!(status.as_deref(), Some("paused"), "{v}");
        let (s2, v2) = call(&http, reqwest::Method::POST, format!("{}/logs-copy/_ccr/resume_follow", lead_node.rest), auth, None).await;
        assert_eq!(s2, 200, "a resume on the next owner: {v2}");
    }
    let (s, v) = call(&http, reqwest::Method::PUT, format!("{}/logs/_doc/120?refresh=true", lead_node.rest), Some(("lead", &lead_pw)), Some(json!({"n": 120}))).await;
    assert_eq!(s, 201, "{v}");
    eventually(30, async || {
        let n = count(lead_node).await;
        (n == Some(121), n)
    })
    .await
    .expect("the follower follows on the next owner, caught up");
}

/// After a key rotation, a node reseals only the sleeping clusters placed on it: another node's
/// pass leaves a cluster asleep and pending, the node it's placed on wakes it, reseals it and puts
/// it back to sleep.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reseal_wakes_only_the_clusters_placed_on_the_node() {
    fn rotated(c: &mut SearchConfig) {
        let z = |k: &str| zeroize::Zeroizing::new(k.to_string());
        c.sealer = search_control::Sealer::from_keys(&roll_keyring::DeploymentKeys::new(z(&format!("{SECRET}-new")), Some(z(SECRET)), None).unwrap());
    }
    let leases = MemoryStore::new();
    let objects = search_store::test_objects("fleet-reseal");
    let catalog = Arc::new(search_control::store::Store::memory().unwrap());
    let a = node_with("a", &leases, &objects, &catalog, rotated).await;
    let b = node_with("b", &leases, &objects, &catalog, rotated).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while a.cluster.nodes().len() != 2 || b.cluster.nodes().len() != 2 {
        assert!(tokio::time::Instant::now() < deadline, "the nodes never saw each other");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (s, c) = call(&reqwest::Client::new(), reqwest::Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": "shop"}))).await;
    assert_eq!(s, 200, "{c}");
    let placed_on = a.cluster.preferred(&search_control::cluster::key("shop")).unwrap().id;
    let (placed, other) = if placed_on == a.cluster.node_id() { (&a, &b) } else { (&b, &a) };
    let pending = || a.control.resealed().unwrap()["clusters"]["pending"].clone();
    assert_eq!(pending(), 1);
    other.control.reseal_sleeping(&mut String::new()).await.unwrap();
    assert!(a.control.node.loaded().is_empty() && b.control.node.loaded().is_empty(), "not woken by a node it isn't placed on");
    assert_eq!(pending(), 1);
    placed.control.reseal_sleeping(&mut String::new()).await.unwrap();
    assert_eq!(pending(), 0);
    assert!(placed.control.node.loaded().is_empty(), "asleep again");
}

/// Object storage in memory that holds one request up.
#[derive(Clone, Debug, Default)]
struct Slow {
    inner: Arc<object_store::memory::InMemory>,
    hold: Arc<parking_lot::Mutex<Option<Hold>>>,
}

/// The first `put` (or delete) of a key with `part` in it says so on `arrived` and waits for `go`,
/// before it's carried out, or (`done`) before it's answered.
#[derive(Clone, Debug)]
struct Hold {
    put: bool,
    part: String,
    done: bool,
    arrived: Arc<tokio::sync::Notify>,
    go: Arc<tokio::sync::Notify>,
}

impl Slow {
    fn objects(&self) -> search_store::Objects {
        search_store::Objects::over(Arc::new(self.clone()), "in memory")
    }

    fn hold(&self, put: bool, part: &str, done: bool) -> Hold {
        let h = Hold { put, part: part.into(), done, arrived: Default::default(), go: Default::default() };
        *self.hold.lock() = Some(h.clone());
        h
    }

    async fn pass(&self, put: bool, key: &object_store::path::Path, done: bool) {
        let held = self.hold.lock().take_if(|h| h.put == put && h.done == done && key.as_ref().contains(&h.part));
        if let Some(h) = held {
            h.arrived.notify_one();
            h.go.notified().await;
        }
    }
}

impl std::fmt::Display for Slow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Slow")
    }
}

#[async_trait::async_trait]
impl object_store::ObjectStore for Slow {
    async fn put_opts(&self, at: &object_store::path::Path, data: object_store::PutPayload, opts: object_store::PutOptions) -> object_store::Result<object_store::PutResult> {
        self.pass(true, at, false).await;
        let r = self.inner.put_opts(at, data, opts).await;
        self.pass(true, at, true).await;
        r
    }

    async fn put_multipart_opts(&self, at: &object_store::path::Path, opts: object_store::PutMultipartOptions) -> object_store::Result<Box<dyn object_store::MultipartUpload>> {
        self.inner.put_multipart_opts(at, opts).await
    }

    async fn get_opts(&self, at: &object_store::path::Path, opts: object_store::GetOptions) -> object_store::Result<object_store::GetResult> {
        self.inner.get_opts(at, opts).await
    }

    fn delete_stream(&self, all: futures::stream::BoxStream<'static, object_store::Result<object_store::path::Path>>) -> futures::stream::BoxStream<'static, object_store::Result<object_store::path::Path>> {
        use futures::StreamExt;
        let s = self.clone();
        all.then(move |at| {
            let s = s.clone();
            async move {
                let at = at?;
                s.pass(false, &at, false).await;
                object_store::ObjectStoreExt::delete(&*s.inner, &at).await?;
                s.pass(false, &at, true).await;
                Ok(at)
            }
        })
        .boxed()
    }

    fn list(&self, prefix: Option<&object_store::path::Path>) -> futures::stream::BoxStream<'static, object_store::Result<object_store::ObjectMeta>> {
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(&self, prefix: Option<&object_store::path::Path>) -> object_store::Result<object_store::ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(&self, from: &object_store::path::Path, to: &object_store::path::Path, opts: object_store::CopyOptions) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, opts).await
    }
}

/// Two nodes on storage that can be held up, each with clocks of its own for its claims, which only
/// [`minutes`] moves: however long a test machine stands still, no claim lapses by itself.
async fn two_on_slow() -> (Slow, Arc<search_control::store::Store>, Node, Node) {
    let slow = Slow::default();
    let (leases, objects) = (MemoryStore::new(), slow.objects());
    let catalog = Arc::new(search_control::store::Store::memory().unwrap());
    let quick = |c: &mut SearchConfig| {
        c.purge_interval = None;
        c.claim_clock = search_control::Clock::by_hand();
    };
    let a = node_with("a", &leases, &objects, &catalog, quick).await;
    let b = node_with("b", &leases, &objects, &catalog, quick).await;
    // Before that `a` takes itself for the only node, and what is placed on it then moves later.
    eventually(20, async || (a.cluster.nodes().len() == 2 && b.cluster.nodes().len() == 2, ())).await.expect("the nodes see each other");
    (slow, catalog, a, b)
}

/// `n` minutes go by for the claims of `node`, and for no other: whoever hangs meanwhile hasn't
/// noticed yet. What `node` renews by then is renewed.
async fn minutes(node: &Node, n: u64) {
    node.control.cfg.claim_clock.pass(Duration::from_secs(60 * n)).await;
}

/// Makes cluster `name` with one document, and with `delete` deletes it. Its id and password.
async fn with_a_document(n: &Node, name: &str, text: &str, delete: bool) -> (String, String) {
    use reqwest::Method;
    let http = reqwest::Client::new();
    let (s, c) = call(&http, Method::POST, format!("{}/v1/search/clusters", n.api), None, Some(json!({"name": name}))).await;
    assert_eq!(s, 200, "{c}");
    let (id, pw) = (c["id"].as_str().unwrap().to_string(), c["password"].as_str().unwrap().to_string());
    put_document(n, name, &pw, "1", text).await;
    if delete {
        let (s, v) = call(&http, Method::DELETE, format!("{}/v1/search/clusters/{id}", n.api), None, None).await;
        assert_eq!(s, 200, "{v}");
    }
    (id, pw)
}

async fn put_document(n: &Node, name: &str, pw: &str, id: &str, text: &str) {
    let url = format!("{}/docs/_doc/{id}?refresh=true", n.rest);
    let (s, v) = call(&reqwest::Client::new(), reqwest::Method::PUT, url, Some((name, pw)), Some(json!({"text": text}))).await;
    assert_eq!(s, 201, "{v}");
}

/// Cluster `name` still has its document, read from object storage.
async fn still_there(n: &Node, name: &str, pw: &str, text: &str, when: &str) {
    use reqwest::Method;
    let http = reqwest::Client::new();
    let (s, v) = call(&http, Method::POST, format!("{}/v1/search/clusters/{name}/unload", n.api), None, Some(json!({}))).await;
    assert_eq!(s, 200, "{when}: {v}");
    let (s, v) = call(&http, Method::GET, format!("{}/docs/_doc/1", n.rest), Some((name, pw)), None).await;
    assert_eq!((s, &v["_source"]["text"]), (200, &json!(text)), "{when}: {v}");
}

/// A restore that hangs until its claim is taken over touches nothing any more: the second one
/// made the search live, under the same name, and the kept copy is gone. Held up in the middle of
/// copying, and right before it would be done.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restore_whose_claim_was_taken_over_leaves_the_live_search_alone() {
    for done in [false, true] {
        let when = if done { "held before it was done" } else { "held while copying" };
        let (slow, _, a, b) = two_on_slow().await;
        let (id, pw) = with_a_document(&a, "shop", "kept", true).await;
        let hold = slow.hold(true, if done { "search/c/shop/state/" } else { "search/c/shop/" }, done);
        let mut first = tokio::spawn({
            let (c, id) = (a.control.clone(), id.clone());
            async move { c.restore(&id, None, search_control::store::Caps::NONE).await.map(|c| c.name) }
        });
        tokio::time::timeout(Duration::from_secs(10), hold.arrived.notified()).await.expect(when);
        // Its server stands still. After 15 minutes the second try may take the claim over.
        minutes(&b, 16).await;
        b.control.restore(&id, None, search_control::store::Caps::NONE).await.unwrap();
        // It's live, and people write to it.
        put_document(&b, "shop", &pw, "2", "new").await;
        // It goes on, and stops as soon as it hears of it, not when the storage answers.
        minutes(&a, 1).await;
        let gave_up = tokio::time::timeout(Duration::from_secs(20), &mut first).await.ok();
        hold.go.notify_one();
        let after = if gave_up.is_none() { Some(first.await.unwrap()) } else { None };
        still_there(&b, "shop", &pw, "kept", when).await;
        let (s, v) = call(&reqwest::Client::new(), reqwest::Method::GET, format!("{}/docs/_doc/2", b.rest), Some(("shop", &pw)), None).await;
        assert_eq!((s, &v["_source"]["text"]), (200, &json!("new")), "{when}: {v}");
        assert!(matches!(gave_up, Some(Ok(Err(search_control::ControlError::Conflict(_))))), "{when}: {gave_up:?}, {after:?}");
    }
}

/// One that is only slow keeps its claim: a second try is told to wait, and the first one brings
/// the search back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_restore_keeps_its_claim() {
    let (slow, _, a, b) = two_on_slow().await;
    let (id, pw) = with_a_document(&a, "shop", "kept", true).await;
    let hold = slow.hold(true, "search/c/shop/", false);
    let first = tokio::spawn({
        let (c, id) = (a.control.clone(), id.clone());
        async move { c.restore(&id, None, search_control::store::Caps::NONE).await.map(|c| c.name) }
    });
    tokio::time::timeout(Duration::from_secs(10), hold.arrived.notified()).await.unwrap();
    // Longer than a claim holds, renewed every minute.
    for _ in 0..20 {
        minutes(&a, 1).await;
        minutes(&b, 1).await;
    }
    let second = b.control.restore(&id, None, search_control::store::Caps::NONE).await;
    assert!(matches!(second, Err(search_control::ControlError::Conflict(_))), "{second:?}");
    hold.go.notify_one();
    assert_eq!(first.await.unwrap().unwrap(), "shop");
    still_there(&b, "shop", &pw, "kept", "slow").await;
}

/// A purge that hangs until another node took it over doesn't clear the name a crashed restore had
/// reserved: somebody else may have a search with it by then.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_purge_whose_claim_was_taken_over_leaves_a_new_search_alone() {
    let (slow, catalog, a, b) = two_on_slow().await;
    let (id, _) = with_a_document(&a, "shop", "old", true).await;
    let kept = catalog.get_deleted(&id).await.unwrap().unwrap().stored_as;
    // A restore as "store" died, long ago.
    catalog.claim_deleted(&id, "crashed", Some("store"), 0, i64::MAX).await.unwrap();
    let later = search_control::control::now() + 8 * 86_400;
    let hold = slow.hold(false, &format!("/{kept}/"), false);
    let first = tokio::spawn({
        let c = a.control.clone();
        async move { c.purge_deleted(later).await }
    });
    tokio::time::timeout(Duration::from_secs(10), hold.arrived.notified()).await.unwrap();
    minutes(&b, 16).await;
    assert_eq!(b.control.purge_deleted(later).await.unwrap(), 1);
    let (_, pw) = with_a_document(&b, "store", "new", false).await;
    minutes(&a, 16).await;
    hold.go.notify_one();
    assert_eq!(first.await.unwrap().unwrap(), 0);
    still_there(&b, "store", &pw, "new", "a purge").await;
}

/// A name that is placed on node `n`.
fn placed_on(n: &Node, start: &str) -> String {
    let here = |name: &String| n.cluster.preferred(&search_control::cluster::key(name)).is_some_and(|o| o.id == n.cluster.node_id());
    (0..64).map(|i| format!("{start}-{i}")).find(here).unwrap()
}

async fn unload(n: &Node, name: &str) {
    let (s, v) = call(&reqwest::Client::new(), reqwest::Method::POST, format!("{}/v1/search/clusters/{name}/unload", n.api), None, Some(json!({}))).await;
    assert_eq!(s, 200, "{v}");
}

/// Deletes cluster `id`, named `name`, on node `n`, held up when its state is gone but nothing after
/// it: the name looks free, and the rest under it isn't listed yet.
async fn held_delete(slow: &Slow, n: &Node, id: &str, name: &str) -> (Hold, tokio::task::JoinHandle<Result<(), search_control::ControlError>>) {
    let state = format!("search/c/{name}/state/");
    let hold = slow.hold(false, &state, true);
    let run = tokio::spawn({
        let (c, id) = (n.control.clone(), id.to_string());
        async move { c.delete(&id).await }
    });
    tokio::time::timeout(Duration::from_secs(10), hold.arrived.notified()).await.expect("the delete clears its name");
    let gone = async {
        while !slow.objects().list(&state).await.unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), gone).await.expect("its state goes first");
    (hold, run)
}

/// Until a delete has cleared what was stored under its name, nothing can be made, branched or
/// brought back under it, on another node either: it would be cleared too. Then the name is free.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deletes_name_is_taken_until_its_storage_is_gone() {
    use search_control::store::Caps;
    let (slow, _, a, b) = two_on_slow().await;
    // Both are `b`'s; `a` had the lease of the one it deletes, and gave it up when it unloaded it.
    let (shop, other) = (placed_on(&b, "shop"), placed_on(&b, "other"));
    let (other, _) = with_a_document(&b, &other, "copied", false).await;
    let (id, pw) = with_a_document(&b, &shop, "kept", false).await;
    unload(&b, &shop).await;
    let (hold, run) = held_delete(&slow, &a, &id, &shop).await;
    let other = b.control.get(&other).await.unwrap();
    let made = b.control.create(&shop, Default::default(), None, Caps::NONE).await;
    let branched = b.control.branch(&other, &shop, None, Default::default(), None, Caps::NONE).await;
    let restored = b.control.restore(&id, None, Caps::NONE).await;
    hold.go.notify_one();
    run.await.unwrap().unwrap();
    for (what, r) in [("made", made), ("branched", branched), ("restored", restored)] {
        assert!(matches!(&r, Err(search_control::ControlError::Conflict(why)) if what == "restored" || why.contains("try again in a moment")), "{what}: {:?}", r.map(|c| c.name));
    }
    let why = b.control.create(&other.name, Default::default(), None, Caps::NONE).await.unwrap_err().to_string();
    assert_eq!(why, "That name isn't free");
    assert!(slow.objects().list(&format!("search/c/{shop}/")).await.unwrap().is_empty());
    // Free now, and each works.
    b.control.restore(&id, None, Caps::NONE).await.unwrap();
    still_there(&b, &shop, &pw, "kept", "restored").await;
    b.control.delete(&id).await.unwrap();
    let c = b.control.branch(&other, &shop, None, Default::default(), None, Caps::NONE).await.unwrap();
    still_there(&b, &shop, &c.password, "copied", "branched").await;
    b.control.delete(&c.id).await.unwrap();
    let (_, pw) = with_a_document(&b, &shop, "new", false).await;
    still_there(&b, &shop, &pw, "new", "made").await;
}

/// A delete that hangs until another node took its claim over clears nothing any more, whatever has
/// the name by then: the search brought back, or a new one after the sweep freed the name. The
/// deleted one can still be brought back under another name.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delete_that_hung_leaves_what_has_its_name_now_alone() {
    use search_control::store::Caps;
    for back in [true, false] {
        let when = if back { "brought back" } else { "a new one" };
        let (slow, _, a, b) = two_on_slow().await;
        let shop = placed_on(&b, "shop");
        let (id, old) = with_a_document(&b, &shop, "kept", false).await;
        unload(&b, &shop).await;
        let (hold, run) = held_delete(&slow, &a, &id, &shop).await;
        // Its server stands still for longer than a claim holds.
        minutes(&b, 16).await;
        let (pw, text) = if back {
            b.control.restore(&id, None, Caps::NONE).await.unwrap();
            (old.clone(), "kept")
        } else {
            assert_eq!(b.control.clear_left_names().await.unwrap(), 1);
            (with_a_document(&b, &shop, "new", false).await.1, "new")
        };
        put_document(&b, &shop, &pw, "2", "later").await;
        // Asleep, so what it has is what is stored.
        unload(&b, &shop).await;
        minutes(&a, 16).await;
        hold.go.notify_one();
        tokio::time::timeout(Duration::from_secs(20), run).await.unwrap().unwrap().unwrap();
        for (doc, text) in [("1", text), ("2", "later")] {
            let (s, v) = call(&reqwest::Client::new(), reqwest::Method::GET, format!("{}/docs/_doc/{doc}", b.rest), Some((&shop, &pw)), None).await;
            assert_eq!((s, &v["_source"]["text"]), (200, &json!(text)), "{when}: {v}");
        }
        if !back {
            b.control.restore(&id, Some("shop-old"), Caps::NONE).await.unwrap();
            still_there(&b, "shop-old", &old, "kept", when).await;
        }
    }
}

/// Two that want one name at the same time: the second is refused while the first still copies,
/// and nobody clears what isn't its own. The one that got the name keeps all it holds, whether the
/// other was a branch or a new search.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_branch_never_clears_a_name_somebody_else_has() {
    use search_control::store::Caps;
    for branched in [true, false] {
        let (slow, _, a, b) = two_on_slow().await;
        let (one, two) = (placed_on(&a, "one"), placed_on(&b, "two"));
        let (one, _) = with_a_document(&a, &one, "first", false).await;
        let (two, _) = with_a_document(&b, &two, "second", false).await;
        let (one, two) = (a.control.get(&one).await.unwrap(), b.control.get(&two).await.unwrap());
        let hold = slow.hold(true, "search/c/copy/", false);
        let first = tokio::spawn({
            let c = a.control.clone();
            async move { c.branch(&one, "copy", None, Default::default(), None, Caps::NONE).await }
        });
        tokio::time::timeout(Duration::from_secs(10), hold.arrived.notified()).await.expect("the first copies");
        assert!(b.control.list().await.unwrap().iter().all(|c| c.name != "copy") && b.control.get("copy").await.is_err(), "half made");
        let second = if branched {
            b.control.branch(&two, "copy", None, Default::default(), None, Caps::NONE).await
        } else {
            b.control.create("copy", Default::default(), None, Caps::NONE).await
        };
        // Whoever has it is used at once, and asleep again when the first goes on.
        if let Ok(c) = &second {
            if !branched {
                put_document(&b, "copy", &c.password, "1", "made").await;
            }
            put_document(&b, "copy", &c.password, "2", "later").await;
            unload(&b, "copy").await;
        }
        hold.go.notify_one();
        let first = tokio::time::timeout(Duration::from_secs(20), first).await.unwrap().unwrap();
        let (c, text, lost) = match (first, second) {
            (Ok(c), Err(e)) => (c, "first", e),
            (Err(e), Ok(c)) => (c, if branched { "second" } else { "made" }, e),
            (f, s) => panic!("one gets it: {:?}, {:?}", f.map(|c| c.id), s.map(|c| c.id)),
        };
        assert!(matches!(&lost, search_control::ControlError::Conflict(_)), "{lost}");
        assert_eq!(b.control.get("copy").await.unwrap().id, c.id);
        still_there(&b, "copy", &c.password, text, "the one that got the name").await;
    }
}

/// A branch that can't be finished goes again with what it copied, and its name is free: at once
/// when it's refused at the end, by the sweep when its server stopped. A server that only hung
/// clears nothing any more once the sweep had it, whatever has the name by then. A request that
/// went away stops nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_half_made_branch_goes_and_its_name_is_free() {
    use search_control::store::Caps;
    for how in ["went away", "refused", "hung"] {
        let (slow, catalog, a, b) = two_on_slow().await;
        let (id, _) = with_a_document(&a, &placed_on(&a, "one"), "first", false).await;
        let one = a.control.get(&id).await.unwrap();
        let hold = slow.hold(true, "search/c/copy/state/", true);
        let caps = if how == "refused" { Caps { clusters: 1, ..Caps::NONE } } else { Caps::NONE };
        let first = tokio::spawn({
            let c = a.control.clone();
            async move { c.branch(&one, "copy", None, Default::default(), Some("usr_one"), caps).await }
        });
        tokio::time::timeout(Duration::from_secs(10), hold.arrived.notified()).await.expect(how);
        assert_eq!(b.control.sweep_hidden().await.unwrap(), 0, "{how}: it's still being made");
        match how {
            "went away" => {
                first.abort();
                assert!(first.await.unwrap_err().is_cancelled());
                hold.go.notify_one();
                let made = eventually(20, async || {
                    let c = b.control.get("copy").await;
                    (c.is_ok(), c.map(|c| c.password).unwrap_or_default())
                });
                still_there(&b, "copy", &made.await.expect(how), "first", how).await;
                continue;
            }
            "refused" => {
                // Its maker is at their limit by the time it's whole.
                b.control.create("whole", Default::default(), Some("usr_one"), Caps::NONE).await.unwrap();
                hold.go.notify_one();
                let r = tokio::time::timeout(Duration::from_secs(20), first).await.unwrap().unwrap();
                assert!(matches!(&r, Err(search_control::ControlError::Conflict(_))), "{:?}", r.map(|c| c.id));
                assert!(catalog.name_holder("copy").await.unwrap().is_none() && slow.objects().list("search/c/copy/").await.unwrap().is_empty());
                continue;
            }
            _ => {}
        }
        // Its server stands still for longer than a claim holds.
        minutes(&b, 16).await;
        assert_eq!(catalog.left_hidden(i64::MAX).await.unwrap().iter().map(|(c, _)| c.name.as_str()).collect::<Vec<_>>(), ["copy"]);
        assert_eq!(b.control.sweep_hidden().await.unwrap(), 1);
        assert!(slow.objects().list("search/c/copy/").await.unwrap().is_empty());
        let (_, pw) = with_a_document(&b, "copy", "new", false).await;
        unload(&b, "copy").await;
        minutes(&a, 16).await;
        hold.go.notify_one();
        let r = tokio::time::timeout(Duration::from_secs(20), first).await.unwrap().unwrap();
        assert!(matches!(&r, Err(search_control::ControlError::Conflict(_))), "{:?}", r.map(|c| c.id));
        still_there(&b, "copy", &pw, "new", how).await;
        let one = a.control.get(&id).await.unwrap();
        still_there(&a, &one.name, &one.password, "first", how).await;
    }
}

/// A call about a cluster that comes while the cluster moves (its node is replaced, and a write still
/// runs there) waits for the next owner and is done there, through either node. So does making a branch.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_waits_while_its_cluster_moves() {
    use reqwest::Method;
    let (slow, _, a, b) = two_on_slow().await;
    let name = placed_on(&a, "one");
    let (id, pw) = with_a_document(&a, &name, "first", false).await;
    let hold = slow.hold(true, &search_store::keys::wal_prefix("a"), false);
    let write = tokio::spawn({
        let (url, name, pw) = (format!("{}/docs/_doc/2?refresh=true", a.rest), name.clone(), pw.clone());
        async move { call(&reqwest::Client::new(), Method::PUT, url, Some((&name, &pw)), Some(json!({"text": "second"}))).await }
    });
    tokio::time::timeout(Duration::from_secs(10), hold.arrived.notified()).await.expect("the write is on its way");
    let drained = tokio::spawn({
        let c = a.cluster.clone();
        async move { c.drain(Duration::from_secs(20)).await }
    });
    let key = search_control::cluster::key(&name);
    let leaves = async || (matches!(a.cluster.route_async(&key).await, Ok(roll_cluster::Route::Unavailable { .. })), ());
    eventually(10, leaves).await.expect("the cluster is on its way");
    let calls = [(&a, 70), (&b, 80)].map(|(n, per_minute)| {
        let url = format!("{}/v1/search/clusters/{id}", n.api);
        tokio::spawn(async move { call(&reqwest::Client::new(), Method::PATCH, url, None, Some(json!({"browser_per_minute": per_minute}))).await })
    });
    // Making a branch is a call to its parent's node, too.
    let branches = [&a, &b].map(|n| {
        let (url, body) = (format!("{}/v1/search/clusters", n.api), json!({"name": format!("{name}-{}", n.cluster.node_id()), "parent": id}));
        tokio::spawn(async move { call(&reqwest::Client::new(), Method::POST, url, None, Some(body)).await })
    });
    // Longer than a node asks again for by itself.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let early = calls.iter().chain(&branches).filter(|c| c.is_finished()).count();
    hold.go.notify_one();
    for c in calls.into_iter().chain(branches) {
        let (s, v) = tokio::time::timeout(Duration::from_secs(20), c).await.expect("the call ends").unwrap();
        assert_eq!((s, early), (200, 0), "{v}");
    }
    let (s, v) = write.await.unwrap();
    assert_eq!(s, 201, "{v}");
    drained.await.unwrap();
    assert!(matches!(b.control.get(&id).await.unwrap().browser_per_minute, Some(70 | 80)));
    still_there(&b, &name, &pw, "first", "after the move").await;
}

/// A request that came while its cluster was put to sleep, and has yet to open it, doesn't keep the cluster from its next owner, and is
/// answered by that one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_has_yet_to_open_a_cluster_doesnt_keep_it() {
    let (slow, _, a, b) = two_on_slow().await;
    let name = placed_on(&a, "one");
    let (_, pw) = with_a_document(&a, &name, "first", false).await;
    let key = search_control::cluster::key(&name);
    assert!(a.control.node.get_loaded(&name).is_some());
    // What it stores as it goes to sleep takes its time.
    let hold = slow.hold(true, &search_store::keys::cluster_prefix(&name), false);
    let sleeps = tokio::spawn({
        let (node, name) = (a.control.node.clone(), name.clone());
        async move { node.unload(&name).await }
    });
    tokio::time::timeout(Duration::from_secs(10), hold.arrived.notified()).await.expect("it goes to sleep");
    let reads = tokio::spawn({
        let (url, name, pw) = (format!("{}/docs/_doc/1", a.rest), name.clone(), pw.clone());
        async move { call(&reqwest::Client::new(), reqwest::Method::GET, url, Some((&name, &pw)), None).await }
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!reads.is_finished() && a.cluster.owns(&key));
    let drained = tokio::spawn({
        let c = a.cluster.clone();
        async move { c.drain(Duration::from_secs(20)).await }
    });
    eventually(10, async || (matches!(a.cluster.route_async(&key).await, Ok(roll_cluster::Route::Unavailable { .. })), ())).await.expect("the cluster is on its way");
    hold.go.notify_one();
    assert!(sleeps.await.unwrap());
    // (A lease waits ten seconds here for whoever holds it.)
    let (s, v) = tokio::time::timeout(Duration::from_secs(6), reads).await.expect("the request keeps the cluster").unwrap();
    assert_eq!((s, &v["_source"]["text"]), (200, &json!("first")), "{v}");
    assert!(b.cluster.owns(&key));
    drained.await.unwrap();
}

/// Who may reach a branch is what its parent says when the branch is whole: an address or a page
/// taken off the parent while it's copied isn't let in, unless whoever made the branch gave a list
/// for it. The copy a reset keeps for undoing it is the same.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_during_a_branchs_copy_holds_on_the_branch() {
    use reqwest::Method;
    use search_control::store::Caps;
    let (slow, _, a, _b) = two_on_slow().await;
    let (id, pw) = with_a_document(&a, &placed_on(&a, "one"), "first", false).await;
    let http = reqwest::Client::new();
    let url = format!("{}/v1/search/clusters/{id}", a.api);
    let open = json!({"ip_allowlist": ["127.0.0.0/8", "203.0.113.0/24"], "cors": {"allow_origin": ["https://old.example"]}, "browser_per_minute": 600});
    let shut = json!({"ip_allowlist": ["127.0.0.0/8"], "cors": null, "browser_per_minute": 60});
    let reach = |c: &search_control::store::SearchCluster| (c.ip_allowlist.iter().map(|r| r.cidr.clone()).collect::<Vec<_>>().join(" "), c.cors.is_some(), c.browser_per_minute);
    let (now, given) = (("127.0.0.0/8".to_string(), false, Some(60)), ("127.0.0.0/8 198.51.100.0/24".to_string(), true, Some(60)));
    for (name, opts, want) in [
        ("plain", json!({}), &now),
        ("chosen", json!({"ip_allowlist": ["127.0.0.0/8", "198.51.100.0/24"], "cors": {"allow_origin": ["https://mine.example"]}}), &given),
    ] {
        let (s, v) = call(&http, Method::PATCH, url.clone(), None, Some(open.clone())).await;
        assert_eq!(s, 200, "{v}");
        let one = a.control.get(&id).await.unwrap();
        let hold = slow.hold(true, &format!("search/c/{name}/"), false);
        let run = tokio::spawn({
            let (c, opts) = (a.control.clone(), serde_json::from_value(opts).unwrap());
            async move { c.branch(&one, name, None, opts, None, Caps::NONE).await }
        });
        tokio::time::timeout(Duration::from_secs(10), hold.arrived.notified()).await.expect(name);
        let (s, v) = call(&http, Method::PATCH, url.clone(), None, Some(shut.clone())).await;
        assert_eq!(s, 200, "{v}");
        hold.go.notify_one();
        let made = tokio::time::timeout(Duration::from_secs(20), run).await.unwrap().unwrap().unwrap();
        let stored = a.control.get(name).await.unwrap();
        assert_eq!((&reach(&made), &reach(&stored)), (want, want), "{name}: what it answers and what is stored");
        still_there(&a, name, &made.password, "first", name).await;
    }
    // Somebody who may write but not administer it can give no list but the parent's: theirs
    // follows it, through either route.
    for (name, route) in [("written", format!("{url}/branches")), ("created", format!("{}/v1/search/clusters", a.api))] {
        let (s, v) = call(&http, Method::PATCH, url.clone(), None, Some(open.clone())).await;
        assert_eq!(s, 200, "{v}");
        let hold = slow.hold(true, &format!("search/c/{name}/"), false);
        let mut body = json!({"name": name, "ip_allowlist": open["ip_allowlist"]});
        if name == "created" {
            body["parent"] = json!(id);
        }
        let run = tokio::spawn(http.post(route).header("x-test-writes", &id).json(&body).send());
        tokio::time::timeout(Duration::from_secs(10), hold.arrived.notified()).await.expect(name);
        let (s, v) = call(&http, Method::PATCH, url.clone(), None, Some(shut.clone())).await;
        assert_eq!(s, 200, "{v}");
        hold.go.notify_one();
        let r = tokio::time::timeout(Duration::from_secs(20), run).await.unwrap().unwrap().unwrap();
        assert_eq!(r.status(), 200, "{name}");
        assert_eq!(reach(&a.control.get(name).await.unwrap()), now, "{name}: the parent's own list, given by somebody who may only write");
    }
    // A reset to a moment, held up while it copies what it replaces.
    let (s, v) = call(&http, Method::PATCH, url.clone(), None, Some(open)).await;
    assert_eq!(s, 200, "{v}");
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let then = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let name = a.control.get(&id).await.unwrap().name;
    put_document(&a, &name, &pw, "2", "later").await;
    let hold = slow.hold(true, "-undo-", false);
    let run = tokio::spawn({
        let (http, url) = (http.clone(), format!("{url}/reset"));
        async move { call(&http, Method::POST, url, None, Some(json!({"at": then}))).await }
    });
    tokio::time::timeout(Duration::from_secs(20), hold.arrived.notified()).await.expect("the reset keeps a copy");
    let (s, v) = call(&http, Method::PATCH, url, None, Some(shut)).await;
    assert_eq!(s, 200, "{v}");
    hold.go.notify_one();
    let (s, v) = tokio::time::timeout(Duration::from_secs(30), run).await.unwrap().unwrap();
    assert_eq!((s, &v["reset"]), (200, &json!("applied")), "{v}");
    let undo = a.control.get(v["undo"]["id"].as_str().unwrap()).await.unwrap();
    assert_eq!(reach(&undo), now, "the copy a reset keeps");
}

/// A login and an address taken away from the parent while a branch of it is copied don't open the
/// branch, on either flavor: a key revoked, a user deleted, a password changed, an address off the
/// list. What the change left alone does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_login_and_an_address_taken_away_during_a_branchs_copy_dont_open_the_branch() {
    use reqwest::Method;
    use search_control::store::Caps;
    let (slow, _, a, _b) = two_on_slow().await;
    let http = reqwest::Client::new();
    let as_user = async |user: &str, pw: &str| call(&http, Method::GET, format!("{}/docs/_doc/1", a.rest), Some((user, pw)), None).await.0;
    let from = async |ip: &str, user: &str, pw: &str| http.get(format!("{}/docs/_doc/1", a.rest)).header("x-test-client", ip).basic_auth(user, Some(pw)).send().await.unwrap().status().as_u16();
    for flavor in ["elasticsearch", "opensearch"] {
        let os = flavor == "opensearch";
        let name = &placed_on(&a, flavor);
        let (s, c) = call(&http, Method::POST, format!("{}/v1/search/clusters", a.api), None, Some(json!({"name": name, "flavor": flavor, "ip_allowlist": ["127.0.0.0/8", "203.0.113.0/24", "198.51.100.0/24"]}))).await;
        assert_eq!(s, 200, "{c}");
        let (id, pw) = (c["id"].as_str().unwrap(), c["password"].as_str().unwrap());
        put_document(&a, name, pw, "1", "first").await;
        // Followers know a cluster by its history id: a branch keeps its parent's, whatever is
        // written to it before it's seen.
        let history = a.control.data.roll_history(name);
        let user = |who: &str, password: &str| match os {
            true => (format!("{}/_plugins/_security/api/internalusers/{who}", a.rest), json!({"password": password, "opendistro_security_roles": ["all_access"]})),
            false => (format!("{}/_security/user/{who}", a.rest), json!({"password": password, "roles": ["superuser"]})),
        };
        for who in ["ann", "ben", "cat"] {
            let (url, body) = user(who, "the-first-password-1");
            let (s, v) = call(&http, Method::PUT, url, Some((name, pw)), Some(body)).await;
            assert!(s < 300, "{v}");
        }
        // On OpenSearch roll's keys are users: revoking one is deleting it.
        let mut keys = Vec::new();
        for key in ["leaked", "kept"] {
            let (s, v) = call(&http, Method::POST, format!("{}/v1/search/clusters/{id}/keys", a.api), None, Some(json!({"name": key, "access": "read"}))).await;
            assert_eq!(s, 200, "{v}");
            keys.push(v);
        }
        let with_key = async |k: &Value, on: &str| {
            let of = |f: &str| k[f].as_str().unwrap_or_else(|| panic!("no {f}")).to_string();
            if os {
                return as_user(&format!("{}@{on}", of("id")), &of("password")).await;
            }
            // The answer is the header's value, which names the parent: the same key, naming `on`.
            let b64 = &base64::engine::general_purpose::STANDARD;
            let told = String::from_utf8(base64::Engine::decode(b64, of("api_key")).unwrap()).unwrap();
            let key = base64::Engine::encode(b64, format!("{}@{on}:{}", of("id"), told.split_once(':').unwrap().1));
            http.get(format!("{}/docs/_doc/1", a.rest)).header("authorization", format!("ApiKey {key}")).send().await.unwrap().status().as_u16()
        };
        let all = async |on: &str| {
            let of = |who: &str| format!("{who}@{on}");
            [
                with_key(&keys[0], on).await,
                as_user(&of("ann"), "the-first-password-1").await,
                as_user(&of("cat"), "the-first-password-1").await,
                from("203.0.113.9", &of("ben"), "the-first-password-1").await,
            ]
        };
        assert_eq!(all(name).await, [200; 4], "{flavor}: they open the parent");

        let branch = format!("{name}-copy");
        let one = a.control.get(id).await.unwrap();
        let hold = slow.hold(true, &format!("search/c/{branch}/"), false);
        let run = tokio::spawn({
            let (c, branch) = (a.control.clone(), branch.clone());
            async move { c.branch(&one, &branch, None, Default::default(), None, Caps::NONE).await }
        });
        tokio::time::timeout(Duration::from_secs(10), hold.arrived.notified()).await.expect(flavor);
        let (s, v) = call(&http, Method::DELETE, format!("{}/v1/search/clusters/{id}/keys/{}", a.api, keys[0]["id"].as_str().unwrap()), None, None).await;
        assert_eq!(s, 204, "{v}");
        let (url, body) = user("ann", "the-second-password-2");
        let (s, v) = call(&http, Method::PUT, url, Some((name, pw)), Some(body)).await;
        assert!(s < 300, "{v}");
        let (s, v) = call(&http, Method::DELETE, user("cat", "").0, Some((name, pw)), None).await;
        assert!(s < 300, "{v}");
        let (s, v) = call(&http, Method::PATCH, format!("{}/v1/search/clusters/{id}", a.api), None, Some(json!({"ip_allowlist": ["127.0.0.0/8", "198.51.100.0/24"]}))).await;
        assert_eq!(s, 200, "{v}");
        hold.go.notify_one();
        tokio::time::timeout(Duration::from_secs(20), run).await.unwrap().unwrap().unwrap();
        let stored = a.control.data.read_cluster(&branch).await.unwrap().unwrap();
        assert_eq!(stored.history, Some(history), "{flavor}");

        assert_eq!(all(name).await, [401, 401, 401, 403], "{flavor}: taken away on the parent");
        assert_eq!(all(&branch).await, [401, 401, 401, 403], "{flavor}: and on the branch, whose copy had begun before");
        let of = |who: &str| format!("{who}@{branch}");
        let open = [
            with_key(&keys[1], &branch).await,
            as_user(&of("ann"), "the-second-password-2").await,
            as_user(&of("ben"), "the-first-password-1").await,
            from("198.51.100.9", &of("ben"), "the-first-password-1").await,
        ];
        assert_eq!(open, [200; 4], "{flavor}: the other key, the new password, the other user, the other address");
    }
}

/// A search whose delete broke off never stays out of sight: before it counts as deleted it's back
/// in the list as it was, from then on it's under Recently deleted. Also one an older server left,
/// without a claim. It says so, and the time it was hidden costs nothing. A delete that only hung
/// does nothing more once the search is back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delete_that_broke_off_ends_in_the_list_or_under_deleted() {
    let (slow, catalog, a, b) = two_on_slow().await;
    let shop = placed_on(&b, "shop");
    let (id, pw) = with_a_document(&b, &shop, "kept", false).await;
    unload(&b, &shop).await;
    let listed = async || b.control.list().await.unwrap().iter().any(|c| c.id == id);
    let copies = async || slow.objects().list("search/c/").await.unwrap().into_iter().filter(|(k, _)| k.contains("/deleted_")).count();

    // Hidden, and nothing else yet.
    let hold = slow.hold(true, "search/c/deleted_", true);
    let run = tokio::spawn({
        let (c, id) = (a.control.clone(), id.clone());
        async move { c.delete(&id).await }
    });
    tokio::time::timeout(Duration::from_secs(10), hold.arrived.notified()).await.expect("the delete copies");
    assert!(!listed().await && b.control.list_deleted(None).await.unwrap().is_empty() && copies().await > 0);
    assert_eq!(b.control.sweep_hidden().await.unwrap(), 0, "the delete still runs");
    // Its server stands still for a day.
    minutes(&b, 24 * 60).await;
    assert_eq!(b.control.sweep_hidden().await.unwrap(), 1);
    assert!(listed().await, "in the list again");
    let (_, v) = call(&reqwest::Client::new(), reqwest::Method::GET, format!("{}/v1/search/clusters/{id}", b.api), None, None).await;
    let (began, shown) = (v["delete_stopped"]["began_at"].as_i64().unwrap(), v["delete_stopped"]["shown_at"].as_i64().unwrap());
    assert!(shown - began >= 24 * 3600, "{v}");
    // Its clock stood still from its start, a little before the documents were put.
    let paid = async |until: i64| catalog.storage_byte_seconds(&id, began + 600, until).await.unwrap();
    assert!(paid(shown).await == 0.0 && paid(shown + 60).await > 0.0, "a day nobody pays for");
    still_there(&b, &shop, &pw, "kept", "shown again").await;
    assert_eq!(copies().await, 0);
    put_document(&b, &shop, &pw, "2", "later").await;
    unload(&b, &shop).await;
    minutes(&a, 24 * 60).await;
    hold.go.notify_one();
    let r = tokio::time::timeout(Duration::from_secs(20), run).await.unwrap().unwrap();
    assert!(matches!(&r, Err(search_control::ControlError::Conflict(_))), "{r:?}");
    assert!(listed().await && copies().await == 0);
    let (s, v) = call(&reqwest::Client::new(), reqwest::Method::GET, format!("{}/docs/_doc/2", b.rest), Some((&shop, &pw)), None).await;
    assert_eq!((s, &v["_source"]["text"]), (200, &json!("later")), "{v}");

    // An older server's: nobody can say since when, so it's given the time from now.
    assert!(catalog.hide(&id, "old", None, 0, true).await.unwrap());
    catalog.drop_claim(&id, "old").await.unwrap();
    assert_eq!(b.control.sweep_hidden().await.unwrap(), 0);
    assert!(!listed().await);
    minutes(&b, 16).await;
    assert_eq!(b.control.sweep_hidden().await.unwrap(), 1);
    still_there(&b, &shop, &pw, "kept", "an older server's").await;

    // Counted as deleted, not cleared yet.
    unload(&b, &shop).await;
    let (hold, run) = held_delete(&slow, &a, &id, &shop).await;
    let deleted = b.control.list_deleted(None).await.unwrap();
    assert_eq!(deleted.iter().map(|d| d.cluster.id.as_str()).collect::<Vec<_>>(), [id.as_str()]);
    assert!(!listed().await);
    hold.go.notify_one();
    run.await.unwrap().unwrap();
    // The next delete says nothing of the one that broke off.
    assert!(b.control.get_deleted(&id).await.unwrap().cluster.delete_stopped.is_none());
}

/// Without a window nothing is kept, and a delete still counts before anything is cleared: the purge
/// finishes one that broke off, and one that hung leaves what has the name by then alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delete_without_a_window_is_finished_by_the_purge() {
    let slow = Slow::default();
    let (leases, objects) = (MemoryStore::new(), slow.objects());
    let catalog = Arc::new(search_control::store::Store::memory().unwrap());
    let quick = |c: &mut SearchConfig| {
        c.purge_interval = None;
        c.claim_clock = search_control::Clock::by_hand();
        c.deleted_retention = Duration::ZERO;
    };
    let a = node_with("a", &leases, &objects, &catalog, quick).await;
    let b = node_with("b", &leases, &objects, &catalog, quick).await;
    let shop = placed_on(&b, "shop");
    let (id, _) = with_a_document(&b, &shop, "old", false).await;
    unload(&b, &shop).await;
    let (hold, run) = held_delete(&slow, &a, &id, &shop).await;
    assert!(b.control.get(&id).await.is_err());
    let later = search_control::control::now() + 1;
    assert_eq!(b.control.purge_deleted(later).await.unwrap(), 0, "the delete still runs");
    minutes(&b, 16).await;
    assert_eq!(b.control.purge_deleted(later).await.unwrap(), 1);
    let (_, pw) = with_a_document(&b, &shop, "new", false).await;
    unload(&b, &shop).await;
    minutes(&a, 16).await;
    hold.go.notify_one();
    tokio::time::timeout(Duration::from_secs(20), run).await.unwrap().unwrap().unwrap();
    still_there(&b, &shop, &pw, "new", "made since").await;
    let (id, name) = (b.control.get(&shop).await.unwrap().id, shop);
    b.control.delete(&id).await.unwrap();
    assert!(b.control.list_deleted(None).await.unwrap().is_empty() && slow.objects().list(&format!("search/c/{name}/")).await.unwrap().is_empty());
}
