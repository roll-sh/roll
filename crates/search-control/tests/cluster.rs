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
    fn splice(&self, _: &roll_cluster::Node, _: Box<dyn stream_broker::fleet::Io>, _: stream_broker::fleet::Hop) -> futures::future::BoxFuture<'static, std::io::Result<()>> {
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
