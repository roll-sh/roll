//! Several storage nodes in one process, on one object store: a roll-cluster on the memory
//! backend (one `MemoryStore` the nodes share), or on DynamoDB Local when
//! `ROLL_CLUSTER_TEST_DYNAMODB` names its endpoint.

use super::*;
use roll_cluster::{Backend as ClusterBackend, Cluster, ClusterConfig, DynamoDb, DynamoDbConfig, Memory, MemoryStore};
use s3_server::cluster::{KEY, NodeConfig, Services, StorageNode, Surface};
use std::time::{Duration, Instant};

pub const CLUSTER_SECRET: &[u8] = b"storage cluster test secret 0123";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Memory,
    DynamoDb,
}

enum Leases {
    Memory(MemoryStore),
    Dynamo { endpoint: String, table: String },
}

/// One node: its cluster membership, its storage (its control plane answers with what it's sent),
/// and the S3 listener clients use.
pub struct Node {
    pub id: String,
    pub cluster: Arc<Cluster>,
    pub storage: Arc<StorageNode>,
    pub endpoint: String,
    pub port: u16,
    /// Whether it answers other nodes as one from before `/internal/storage/*/known` does.
    pub before: Arc<Before>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    stops: tokio::sync::watch::Sender<bool>,
}

impl Node {
    pub fn client(&self) -> aws_sdk_s3::Client {
        client(&self.endpoint, ACCESS, SECRET)
    }

    pub fn owns(&self) -> bool {
        self.storage.status().owner
    }

    /// Stop as rolld does: hand everything over, leave the cluster, then take no connection any more and close those on which
    /// nothing is being answered (or the other nodes would still reach it through one they kept).
    pub async fn stop(&self) {
        self.cluster.drain(Duration::from_secs(60)).await;
        self.stops.send_replace(true);
    }

    /// Die as a killed process: no handoff, no clean-up. Its leases run out on their own.
    pub fn kill(&self) {
        self.cluster.fault_kill();
        self.storage.fault_kill();
        for t in &self.tasks {
            t.abort();
        }
    }
}

/// What rolld's gate and roll's MCP server put on a tool call, in its place: a request with
/// `x-test-mcp: mcp` (or `agent`, an agent's) reached at a node's S3 listener is a call through
/// roll's MCP server. One the owner serves for another node answers `x-test-hop` with the mark it
/// carries there (`roll_auth::mcp::hop_mark`; `none`).
async fn mcp_mark(mut req: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    let forwarded = req.extensions().get::<roll_cluster::Forwarded>().is_some();
    if !forwarded && let Some(kind) = req.headers().get("x-test-mcp").and_then(|v| v.to_str().ok()).map(str::to_string) {
        req.extensions_mut().insert(roll_auth::mcp::McpCall { tool: "storage_list_objects".into(), args: Arc::new(serde_json::json!({})), ip: None, elicits: false, client: None, connection: None, quiet: false, unattended: false, egress: false, sent: None });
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

/// A node from before a question between nodes, behind rolld's gate: a route it doesn't have is
/// refused there, not a 404.
#[derive(Default)]
pub struct Before {
    pub on: std::sync::atomic::AtomicBool,
    /// How often it was asked.
    pub asked: std::sync::atomic::AtomicUsize,
    /// It doesn't know the route that takes an upload's commit.
    pub no_commits: std::sync::atomic::AtomicBool,
    /// So many answers to such commits are lost once it has them.
    pub lost: std::sync::atomic::AtomicUsize,
    /// And were.
    pub were_lost: std::sync::atomic::AtomicUsize,
}

impl Before {
    fn router(self: &Arc<Self>, internal: axum::Router) -> axum::Router {
        use std::sync::atomic::Ordering::SeqCst;
        let token = roll_auth::AdminToken::new("a-token-of-the-operator-for-tests-only").unwrap();
        let gate = roll_auth::Gate::new(Some(token), vec![roll_auth::Rule { route: "/internal", access: roll_auth::Access::Product("signed hops") }]);
        let gated = internal.clone().fallback(|| async { axum::http::StatusCode::NOT_FOUND }).layer(axum::middleware::from_fn_with_state(gate, roll_auth::check));
        let before = self.clone();
        axum::Router::new().fallback(move |mut req: axum::extract::Request| {
            let (before, internal, gated) = (before.clone(), internal.clone(), gated.clone());
            async move {
                if req.uri().path().ends_with("/commit") {
                    if before.no_commits.load(SeqCst) {
                        return tower::ServiceExt::oneshot(gated, { *req.uri_mut() = axum::http::Uri::from_static("/internal/storage/later"); req }).await;
                    }
                    let resp = tower::ServiceExt::oneshot(internal, req).await;
                    if before.lost.try_update(SeqCst, SeqCst, |n| n.checked_sub(1)).is_ok() {
                        assert_eq!(resp.as_ref().unwrap().status(), 200);
                        before.were_lost.fetch_add(1, SeqCst);
                        return Ok(axum::response::IntoResponse::into_response(axum::http::StatusCode::BAD_GATEWAY));
                    }
                    return resp;
                }
                if !before.on.load(SeqCst) {
                    return tower::ServiceExt::oneshot(internal, req).await;
                }
                if !req.uri().path().ends_with("/known") {
                    return tower::ServiceExt::oneshot(gated, req).await;
                }
                before.asked.fetch_add(1, SeqCst);
                *req.uri_mut() = axum::http::Uri::from_static("/internal/storage/later");
                let resp = tower::ServiceExt::oneshot(gated, req).await;
                assert_eq!(resp.as_ref().unwrap().status(), 401);
                resp
            }
        })
    }
}

/// Called with each new owner's node id and server (to set an event sink, say).
pub type OnOwner = Arc<dyn Fn(&str, Arc<Server>) + Send + Sync>;

/// How long a request waits for its owner's store to open.
pub const OPEN_WAIT: Duration = Duration::from_secs(3);

pub struct Fleet {
    pub nodes: Vec<Node>,
    pub backend: Arc<dyn s3_store::Backend>,
    leases: Leases,
    tweak: Arc<dyn Fn(&mut Config) + Send + Sync>,
    deliver: Option<OnOwner>,
    waits: Option<(Duration, Duration)>,
    pub dir: tempfile::TempDir,
}

/// DynamoDB Local's endpoint, or `None` (with a message): the DynamoDB tests then skip.
pub fn dynamodb_endpoint() -> Option<String> {
    let e = std::env::var("ROLL_CLUSTER_TEST_DYNAMODB").ok().filter(|e| !e.is_empty());
    if e.is_none() {
        eprintln!("skipping: ROLL_CLUSTER_TEST_DYNAMODB isn't set (DynamoDB Local's endpoint)");
    }
    e
}

impl Fleet {
    /// `n` nodes on `kind`'s leases (`None` when DynamoDB Local isn't there).
    pub async fn start(kind: Kind, name: &str, n: usize) -> Option<Fleet> {
        Self::start_with(kind, name, n, |_| {}, None).await
    }

    /// On a backend made by `wrap` from the test's (to hold what it does), with handoffs that
    /// wait up to `waits.0` for requests in flight, and requests up to `waits.1` for their owner's
    /// store to open.
    pub async fn start_held(kind: Kind, name: &str, n: usize, waits: (Duration, Duration), wrap: impl FnOnce(Arc<dyn s3_store::Backend>) -> Arc<dyn s3_store::Backend>) -> Option<Fleet> {
        Self::launch(kind, name, n, Arc::new(|_| {}), None, Some(waits), wrap).await
    }

    /// `deliver`: called with each new owner's id and server (to set an event sink).
    pub async fn start_with(
        kind: Kind,
        name: &str,
        n: usize,
        tweak: impl Fn(&mut Config) + Send + Sync + 'static,
        deliver: Option<OnOwner>,
    ) -> Option<Fleet> {
        Self::launch(kind, name, n, Arc::new(tweak), deliver, None, |b| b).await
    }

    async fn launch(
        kind: Kind,
        name: &str,
        n: usize,
        tweak: Arc<dyn Fn(&mut Config) + Send + Sync>,
        deliver: Option<OnOwner>,
        waits: Option<(Duration, Duration)>,
        wrap: impl FnOnce(Arc<dyn s3_store::Backend>) -> Arc<dyn s3_store::Backend>,
    ) -> Option<Fleet> {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "s3_server=info,s3_store=info,roll_cluster=info".into()))
            .with_test_writer()
            .try_init();
        let leases = match kind {
            Kind::Memory => Leases::Memory(MemoryStore::new()),
            Kind::DynamoDb => {
                let mut r = [0u8; 8];
                getrandom::fill(&mut r).unwrap();
                Leases::Dynamo { endpoint: dynamodb_endpoint()?, table: format!("s3-{name}-{}", hex::encode(r)) }
            }
        };
        let backend = wrap(s3_store::test_backend(&format!("cluster-{name}")).await);
        let mut f = Fleet { nodes: Vec::new(), backend, leases, tweak, deliver, waits, dir: tempfile::tempdir().unwrap() };
        for _ in 0..n {
            f.add().await;
        }
        f.settle().await;
        Some(f)
    }

    /// Start one more node.
    pub async fn add(&mut self) -> &Node {
        let i = self.nodes.len();
        let id = format!("node-{i}");
        let api = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", api.local_addr().unwrap());
        let backend: Box<dyn ClusterBackend> = match &self.leases {
            Leases::Memory(m) => Box::new(Memory::new(m.clone())),
            Leases::Dynamo { endpoint, table } => {
                let mut c = DynamoDbConfig::new(table.clone());
                c.endpoint = Some(endpoint.clone());
                c.create_table = true;
                Box::new(tokio::task::block_in_place(|| DynamoDb::connect(c)).unwrap())
            }
        };
        let mut cfg = ClusterConfig::for_tests(id.clone(), url, CLUSTER_SECRET);
        let (handoff, open_wait) = self.waits.unwrap_or((cfg.handoff_timeout, OPEN_WAIT));
        cfg.handoff_timeout = handoff;
        let cluster = tokio::task::block_in_place(|| Cluster::join(backend, cfg)).unwrap();
        let mut store = s3_store::StoreConfig::new(self.dir.path().join(&id)).manual();
        store.node = id.clone();
        store.commit_ms = 2;
        store.fence_check = Duration::from_millis(200);
        let mut ncfg = NodeConfig::new(store);
        ncfg.follow_every = Duration::from_millis(50);
        ncfg.follow_most = Duration::from_millis(800);
        ncfg.check_every = Duration::from_millis(500);
        ncfg.open_wait = open_wait;
        // Two of the largest bodies that are kept.
        ncfg.keep = 8 << 20;
        let mut scfg = Config { spool_dir: self.dir.path().to_path_buf(), ..Config::default() };
        (self.tweak)(&mut scfg);
        let deliver = self.deliver.clone();
        let me = id.clone();
        let open: s3_server::cluster::Open = Arc::new(move |store: Arc<s3_store::Store>| {
            let (scfg, deliver, me) = (scfg.clone(), deliver.clone(), me.clone());
            Box::pin(async move {
                store.ensure_key(ACCESS, SECRET, "admin").await?;
                // `s3-control`'s `GET /v1/storage`, as far as a node asks it.
                let info = serde_json::json!({ "default_account_id": store.default_account_id() });
                let control = axum::Router::new().route("/v1/storage", axum::routing::get(move || async move { axum::Json(info) }));
                let server = Server::new(store, scfg);
                if let Some(d) = deliver {
                    d(&me, server.clone());
                }
                Ok(Services { s3: s3_server::router(server).layer(axum::middleware::from_fn(mcp_mark)), api: None, control: Some(control.fallback(|sent: axum::body::Bytes| async move { sent })) })
            })
        });
        let storage = StorageNode::start(cluster.clone(), self.backend.clone(), ncfg, open).await.unwrap();
        let before = Arc::new(Before::default());
        let internal = before.router(storage.internal_routes().merge(cluster.router()));
        let s3 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = s3.local_addr().unwrap().port();
        let front = storage.router(Surface::S3).layer(axum::middleware::from_fn(mcp_mark));
        let stops = tokio::sync::watch::Sender::new(false);
        let stopped = || {
            let mut stops = stops.subscribe();
            async move {
                if stops.wait_for(|s| *s).await.is_err() {
                    std::future::pending().await
                }
            }
        };
        let (api_stops, s3_stops) = (stopped(), stopped());
        let tasks = vec![
            tokio::spawn(async move { axum::serve(api, internal.into_make_service_with_connect_info::<std::net::SocketAddr>()).with_graceful_shutdown(api_stops).await.unwrap() }),
            tokio::spawn(async move { axum::serve(s3, front.into_make_service_with_connect_info::<std::net::SocketAddr>()).with_graceful_shutdown(s3_stops).await.unwrap() }),
        ];
        self.nodes.push(Node { id, cluster, storage, endpoint: format!("http://127.0.0.1:{port}"), port, before, tasks, stops });
        self.nodes.last().unwrap()
    }

    /// Wait until the node placement prefers serves the metadata (nodes that joined after the
    /// first took it are handed it by rebalancing).
    pub async fn settle(&self) {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let preferred = self.nodes[0].cluster.preferred(KEY).map(|n| n.id);
            if let Some(o) = self.owner()
                && preferred.as_deref() == Some(self.nodes[o].id.as_str())
                && self.nodes.iter().all(|n| n.cluster.nodes().len() == self.nodes.len())
            {
                return;
            }
            assert!(Instant::now() < until, "the metadata didn't settle on its preferred node");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Tenures each node started so far.
    pub fn tenures(&self) -> Vec<u64> {
        self.nodes.iter().map(|n| n.storage.status().tenures).collect()
    }

    /// The node that owns the metadata and serves it.
    pub fn owner(&self) -> Option<usize> {
        let owners: Vec<usize> = (0..self.nodes.len()).filter(|i| self.nodes[*i].owns()).collect();
        (owners.len() == 1).then(|| owners[0])
    }

    /// Wait (up to 20 s) for exactly one node to serve the metadata.
    pub async fn wait_owner(&self) -> usize {
        self.wait_owner_not(None).await
    }

    /// … one that isn't `old`.
    pub async fn wait_owner_not(&self, old: Option<usize>) -> usize {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(o) = self.owner().filter(|o| Some(*o) != old) {
                return o;
            }
            assert!(Instant::now() < until, "no node owns the metadata");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// A node that doesn't own the metadata, other than `except` (nodes killed or drained).
    pub fn non_owner(&self, except: &[usize]) -> usize {
        let o = self.owner();
        (0..self.nodes.len()).find(|i| Some(*i) != o && !except.contains(i)).expect("a node that isn't the owner")
    }

    /// Drain the owner (a planned stop) and wait for another node to serve the metadata.
    pub async fn drain_owner(&self) -> (usize, usize) {
        let old = self.wait_owner().await;
        self.nodes[old].cluster.drain(Duration::from_secs(10)).await;
        let new = self.wait_owner_not(Some(old)).await;
        (old, new)
    }

    /// The owner's store.
    pub fn store(&self) -> Arc<s3_store::Store> {
        self.nodes[self.owner().expect("an owner")].storage.store().expect("the owner's store")
    }

    /// A test server view of node `i`: its endpoint and client, with the owner's store.
    pub fn server(&self, i: usize) -> TestServer {
        let n = &self.nodes[i];
        TestServer { store: self.store(), endpoint: n.endpoint.clone(), port: n.port, client: n.client(), dir: tempfile::tempdir().unwrap() }
    }
}

/// Wait until `f` holds (up to `secs`).
pub async fn eventually(secs: u64, what: &str, mut f: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(secs);
    while !f() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

pub fn lease_key() -> &'static str {
    KEY
}
