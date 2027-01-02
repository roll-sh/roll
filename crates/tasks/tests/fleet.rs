//! roll tasks on a roll-cluster fleet: several rolld-like nodes in one process
//! (`tasks::fleet`). Requests through any node reach the cell's leader; a standby takes over
//! from a killed leader with every acknowledged write; a drain hands the cell off without failing
//! a request or delivering anything twice; a node that took the log behind the leader's back
//! fences it and is fenced in turn; a node alone imports an old SQLite database. The multi-node
//! tests run on roll-cluster's memory backend and on DynamoDB Local
//! (`ROLL_CLUSTER_TEST_DYNAMODB`; skipped without it), with the log in memory or under
//! `ROLL_TASKS_E2E_LOG` (MinIO in `scripts/test-tasks.sh`).

mod common;

use common::*;
use futures::stream::BoxStream;
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore, PutMultipartOptions, PutOptions, PutPayload, PutResult};
use reqwest::{Method, StatusCode};
use roll_cluster::{Backend as ClusterBackend, Cluster, ClusterConfig, DynamoDb, DynamoDbConfig, Memory, MemoryStore};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tasks::fleet::{KEY, NodeConfig, TasksNode};
use tasks::servers::Servers;
use tasks::store::log::LogConfig;

const SECRET: &[u8] = b"tasks cluster test secret 012345";
/// rolld's operator token (`ROLL_ADMIN_TOKEN`): every call below uses it unless it names a key.
const OPERATOR: &str = "operator-token-for-the-tasks-fleet-tests";

macro_rules! on_backends {
    ($($name:ident),* $(,)?) => {
        mod memory {
            $(#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
            async fn $name() {
                super::$name(super::Kind::Memory).await
            })*
        }
        mod dynamodb {
            $(#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
            async fn $name() {
                super::$name(super::Kind::DynamoDb).await
            })*
        }
    };
}

on_backends!(
    requests_through_any_node_reach_the_leader,
    the_leader_killed_a_standby_takes_over_with_every_acknowledged_write,
    a_drain_hands_the_cell_off_without_failing_a_request,
    a_node_that_takes_the_log_behind_the_leaders_back_is_fenced,
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Memory,
    DynamoDb,
}

enum Leases {
    Memory(MemoryStore),
    Dynamo { endpoint: String, table: String },
}

/// An empty log location: in memory, or under a fresh prefix of `ROLL_TASKS_E2E_LOG`.
fn bucket() -> (Arc<dyn ObjectStore>, String) {
    match std::env::var("ROLL_TASKS_E2E_LOG") {
        Ok(url) => {
            let (objects, prefix) = tasks::store::log::objects_from_url(&url).unwrap();
            (objects, format!("{prefix}/fleet-{}", tasks::ids::ulid()))
        }
        Err(_) => (Arc::new(InMemory::new()), "tasks".into()),
    }
}

/// Counts who asks for a log entry: a standby does, and nobody else while a leader leads. While `held` they wait.
#[derive(Debug, Default)]
struct Asked {
    inner: InMemory,
    next: AtomicU64,
    held: tokio::sync::watch::Sender<bool>,
}

impl std::fmt::Display for Asked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("asked")
    }
}

#[async_trait::async_trait]
impl ObjectStore for Asked {
    async fn put_opts(&self, to: &Path, body: PutPayload, opts: PutOptions) -> object_store::Result<PutResult> {
        self.inner.put_opts(to, body, opts).await
    }
    async fn put_multipart_opts(&self, to: &Path, opts: PutMultipartOptions) -> object_store::Result<Box<dyn MultipartUpload>> {
        self.inner.put_multipart_opts(to, opts).await
    }
    async fn get_opts(&self, from: &Path, opts: GetOptions) -> object_store::Result<GetResult> {
        if from.as_ref().contains("/wal/") {
            self.next.fetch_add(1, Ordering::Relaxed);
            let _ = self.held.subscribe().wait_for(|held| !held).await;
        }
        self.inner.get_opts(from, opts).await
    }
    fn delete_stream(&self, paths: BoxStream<'static, object_store::Result<Path>>) -> BoxStream<'static, object_store::Result<Path>> {
        self.inner.delete_stream(paths)
    }
    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, object_store::Result<ObjectMeta>> {
        self.inner.list(prefix)
    }
    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> object_store::Result<ListResult> {
        self.inner.list_with_delimiter(prefix).await
    }
    async fn copy_opts(&self, from: &Path, to: &Path, opts: CopyOptions) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, opts).await
    }
}

struct Node {
    cluster: Arc<Cluster>,
    tasks: Arc<TasksNode>,
    /// The node's API, as rolld serves it: tasks' routes, the internal ones, the cluster's.
    base: String,
    serving: tokio::task::JoinHandle<()>,
}

impl Node {
    fn leads(&self) -> bool {
        self.tasks.status().leader
    }

    /// Die as a killed process: no handoff, nothing more committed. The lease runs out.
    fn kill(&self) {
        self.cluster.fault_kill();
        self.tasks.fault_kill();
        self.serving.abort();
    }
}

struct Fleet {
    nodes: Vec<Node>,
    leases: Leases,
    objects: Arc<dyn ObjectStore>,
    prefix: String,
    /// What a test wants otherwise.
    tune: fn(&mut NodeConfig),
    /// The list of servers, as the system database has it for every node.
    servers: Arc<Servers>,
    dir: tempfile::TempDir,
}

impl Fleet {
    /// One without nodes.
    async fn start_on(objects: Arc<dyn ObjectStore>, prefix: String, leases: Leases) -> Fleet {
        let dir = tempfile::tempdir().unwrap();
        let servers = Arc::new(Servers::sqlite(&dir.path().join("servers.db")).unwrap());
        Fleet { nodes: Vec::new(), leases, objects, prefix, tune: |_| {}, servers, dir }
    }

    async fn start(kind: Kind, name: &str, n: usize) -> Option<Fleet> {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "tasks=info,roll_cluster=info".into()))
            .with_test_writer()
            .try_init();
        let leases = match kind {
            Kind::Memory => Leases::Memory(MemoryStore::new()),
            Kind::DynamoDb => {
                let Some(endpoint) = std::env::var("ROLL_CLUSTER_TEST_DYNAMODB").ok().filter(|e| !e.is_empty()) else {
                    eprintln!("skipping: ROLL_CLUSTER_TEST_DYNAMODB isn't set (DynamoDB Local's endpoint)");
                    return None;
                };
                Leases::Dynamo { endpoint, table: format!("tasks-{name}-{}", tasks::ids::ulid().to_lowercase()) }
            }
        };
        let (objects, prefix) = bucket();
        let mut f = Fleet::start_on(objects, prefix, leases).await;
        for _ in 0..n {
            f.add().await;
        }
        f.settle().await;
        Some(f)
    }

    fn log_config(&self, dir: std::path::PathBuf) -> LogConfig {
        let mut log = LogConfig::new(self.objects.clone(), self.prefix.clone(), dir);
        log.shards = 4;
        log.commit_ms = 10;
        log.relaxed_ms = 100;
        log
    }

    async fn add(&mut self) {
        let id = format!("node-{}", self.nodes.len());
        let api = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", api.local_addr().unwrap());
        let backend: Box<dyn ClusterBackend> = match &self.leases {
            Leases::Memory(m) => Box::new(Memory::new(m.clone())),
            Leases::Dynamo { endpoint, table } => {
                let mut c = DynamoDbConfig::new(table.clone());
                c.endpoint = Some(endpoint.clone());
                c.create_table = true;
                Box::new(tokio::task::block_in_place(|| DynamoDb::connect(c)).unwrap())
            }
        };
        let cluster = tokio::task::block_in_place(|| Cluster::join(backend, ClusterConfig::for_tests(id.clone(), base.clone(), SECRET))).unwrap();
        let mut engine = fast_config();
        // Well under the test cluster's handoff timeout (1.5 s).
        engine.drain_ms = 300;
        // As rolld runs it with the operator's token required.
        engine.require_auth = true;
        let mut cfg = NodeConfig::new(self.log_config(self.dir.path().join(&id)), engine, self.servers.clone());
        cfg.operator = Some(roll_auth::AdminToken::new(OPERATOR).unwrap());
        cfg.follow_every = Duration::from_millis(50);
        cfg.follow_most = Duration::from_millis(800);
        cfg.check_every = Duration::from_millis(500);
        cfg.open_wait = Duration::from_secs(3);
        cfg.ride = Duration::from_secs(10);
        (self.tune)(&mut cfg);
        let tasks = TasksNode::start(cluster.clone(), cfg).await.unwrap();
        let router = tasks
            .api_routes()
            .merge(cluster.router())
            .layer(axum::middleware::from_fn_with_state(cluster.clone(), roll_cluster::accept_forwarded));
        let serving = tokio::spawn(async move { axum::serve(api, router).await.unwrap() });
        self.nodes.push(Node { cluster, tasks, base, serving });
    }

    /// Wait until the node placement prefers leads, and every node sees every other.
    async fn settle(&self) {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let preferred = self.nodes[0].cluster.preferred(KEY).map(|n| n.id);
            if let Some(l) = self.leader()
                && preferred.as_deref() == Some(self.nodes[l].cluster.node_id())
                && self.nodes.iter().all(|n| n.cluster.nodes().len() == self.nodes.len())
            {
                return;
            }
            assert!(Instant::now() < until, "the cell didn't settle on its preferred node");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn leader(&self) -> Option<usize> {
        let leaders: Vec<usize> = (0..self.nodes.len()).filter(|i| self.nodes[*i].leads()).collect();
        (leaders.len() == 1).then(|| leaders[0])
    }

    async fn wait_leader_not(&self, old: Option<usize>) -> usize {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(l) = self.leader().filter(|l| Some(*l) != old) {
                return l;
            }
            assert!(Instant::now() < until, "no node leads the cell");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// A node that doesn't lead, other than `except`.
    fn non_leader(&self, except: &[usize]) -> usize {
        let l = self.leader();
        (0..self.nodes.len()).find(|i| Some(*i) != l && !except.contains(i)).expect("a node that doesn't lead")
    }

    /// The folder of a node's copy of the cell. Each copy has one of its own, and there's one at a time.
    fn copy_of(&self, node: usize) -> Option<std::path::PathBuf> {
        let dirs = std::fs::read_dir(self.dir.path().join(format!("node-{node}"))).ok()?;
        dirs.flatten().map(|d| d.path()).filter(|d| d.file_name().is_some_and(|n| n.to_string_lossy().starts_with("copy-"))).max()
    }

    fn tenures(&self) -> Vec<u64> {
        self.nodes.iter().map(|n| n.tasks.status().tenures).collect()
    }

    /// Wait until a standby's copy holds everything the leader committed so far.
    async fn standby_caught_up(&self) {
        let seq = self.nodes[self.leader().unwrap()].tasks.log_stats().unwrap().seq;
        let until = Instant::now() + Duration::from_secs(10);
        while !self.nodes.iter().any(|n| n.tasks.status().following.is_some_and(|s| s >= seq)) {
            assert!(Instant::now() < until, "no standby followed the log to entry {seq}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

async fn call(base: &str, method: Method, path: &str, token: Option<&str>, body: Option<Value>) -> (StatusCode, Value) {
    let mut r = reqwest::Client::new().request(method, format!("{base}{path}"));
    r = r.bearer_auth(token.unwrap_or(OPERATOR));
    if let Some(b) = body {
        r = r.json(&b);
    }
    let resp = r.send().await.unwrap();
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

async fn publish(base: &str, body: Value) -> String {
    let (s, v) = call(base, Method::POST, "/v1/tasks/publish", None, Some(body)).await;
    assert!(s.is_success(), "publish: {s} {v}");
    v["message_id"].as_str().unwrap().to_string()
}

fn delivered(recv: &Receiver, path: &str) -> HashMap<String, usize> {
    let mut seen = HashMap::new();
    for h in recv.hits(path) {
        *seen.entry(h.header("roll-message-id").unwrap()).or_insert(0) += 1;
    }
    seen
}

async fn requests_through_any_node_reach_the_leader(kind: Kind) {
    let Some(f) = Fleet::start(kind, "route", 3).await else { return };
    let tenures = f.tenures();
    let recv = Receiver::start().await;
    let via = &f.nodes[f.non_leader(&[])].base;
    let mut ids = Vec::new();
    for i in 0..10 {
        ids.push(publish(via, json!({ "url": recv.url("/m"), "body": format!("{i}") })).await);
    }
    // Hosted tenants and their management go the same way.
    let (s, t) = call(via, Method::POST, "/_roll/tenants", None, Some(json!({ "id": "acme" }))).await;
    assert_eq!(s, StatusCode::CREATED, "{t}");
    let token = t["token"].as_str().unwrap().to_string();
    let other = &f.nodes[f.non_leader(&[f.non_leader(&[])])].base;
    let (s, v) = call(other, Method::POST, "/t/acme/v1/tasks/publish", Some(&token), Some(json!({ "url": recv.url("/acme") }))).await;
    assert!(s.is_success(), "{s} {v}");
    recv.wait("/m", 10, 10_000).await;
    recv.wait("/acme", 1, 10_000).await;
    // The operator's token works on the leader wherever it came in; nothing else does.
    let (s, _) = call(other, Method::GET, "/v1/tasks/queues", Some("not-the-token"), None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _) = call(other, Method::GET, "/v1/tasks/queues", Some(&token), None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "a tenant's key isn't the default tenant's");
    // Every node answers reads, and errors come back as they are.
    for n in &f.nodes {
        let (s, m) = call(&n.base, Method::GET, &format!("/v1/tasks/messages/{}", ids[0]), None, None).await;
        assert_eq!(s, StatusCode::OK, "{m}");
        let (s, _) = call(&n.base, Method::GET, "/v1/tasks/messages/msg_nope", None, None).await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }
    // The cell never moved meanwhile, and a standby's copy keeps up with the log.
    assert_eq!(f.tenures(), tenures);
    f.standby_caught_up().await;
}

async fn the_leader_killed_a_standby_takes_over_with_every_acknowledged_write(kind: Kind) {
    let Some(f) = Fleet::start(kind, "kill", 3).await else { return };
    let old = f.leader().unwrap();
    let recv = Receiver::start().await;
    let via = f.nodes[f.non_leader(&[])].base.clone();
    // Due after the crash: only the next leader can deliver these.
    let mut ids = Vec::new();
    for i in 0..20 {
        ids.push(publish(&via, json!({ "url": recv.url("/later"), "body": format!("{i}"), "delay": "3s" })).await);
    }
    let (s, q) = call(&via, Method::PUT, "/v1/tasks/queues/kept", None, Some(json!({ "parallelism": 2 }))).await;
    assert!(s.is_success(), "{q}");
    f.standby_caught_up().await;
    let tenures = f.tenures();

    let killed = Instant::now();
    f.nodes[old].kill();
    // A request sent meanwhile waits for the next leader instead of failing.
    let during = publish(&via, json!({ "url": recv.url("/during"), "dedup_id": "during-failover" })).await;
    let new = f.wait_leader_not(Some(old)).await;
    assert!(killed.elapsed() < Duration::from_secs(10), "took over in {:?}", killed.elapsed());
    assert_eq!(f.nodes[new].tasks.status().tenures, tenures[new] + 1);

    recv.wait("/later", 20, 15_000).await;
    recv.wait("/during", 1, 10_000).await;
    let seen = delivered(&recv, "/later");
    for id in &ids {
        assert!(seen.contains_key(id), "lost {id}");
    }
    let (s, q) = call(&via, Method::GET, "/v1/tasks/queues/kept", None, None).await;
    assert!(s.is_success(), "{q}");
    assert_eq!(q["parallelism"], 2);
    let (s, m) = call(&via, Method::GET, &format!("/v1/tasks/messages/{during}"), None, None).await;
    assert_eq!(s, StatusCode::OK, "{m}");
}

async fn a_drain_hands_the_cell_off_without_failing_a_request(kind: Kind) {
    let Some(f) = Fleet::start(kind, "drain", 3).await else { return };
    let old = f.leader().unwrap();
    let via = f.nodes[f.non_leader(&[])].base.clone();
    let recv = Receiver::start().await;
    let mut ids = Vec::new();
    for i in 0..20 {
        ids.push(publish(&via, json!({ "url": recv.url("/m"), "body": format!("{i}"), "delay": format!("{}ms", i * 40) })).await);
    }
    // A long poll waiting through the handoff.
    let (s, _) = call(&via, Method::PUT, "/v1/tasks/queues/jobs", None, Some(json!({}))).await;
    assert!(s.is_success());
    let poll = {
        let via = via.clone();
        tokio::spawn(async move { call(&via, Method::POST, "/v1/tasks/queues/jobs/pull", None, Some(json!({ "wait": "3s" }))).await })
    };
    // Publishers keep going through the handoff; every publish must succeed.
    let busy = Arc::new(AtomicBool::new(true));
    let publishers: Vec<_> = (0..4)
        .map(|p| {
            let (via, url, busy) = (via.clone(), recv.url("/m"), busy.clone());
            tokio::spawn(async move {
                let mut ids = Vec::new();
                let mut i = 0;
                while busy.load(Ordering::SeqCst) || i < 5 {
                    ids.push(publish(&via, json!({ "url": url, "body": format!("p{p}-{i}") })).await);
                    i += 1;
                }
                ids
            })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let started = Instant::now();
    f.nodes[old].cluster.drain(Duration::from_secs(10)).await;
    let new = f.wait_leader_not(Some(old)).await;
    assert!(started.elapsed() < Duration::from_secs(8), "handoff took {:?}", started.elapsed());
    tokio::time::sleep(Duration::from_millis(300)).await;
    busy.store(false, Ordering::SeqCst);
    for p in publishers {
        ids.extend(p.await.unwrap());
    }
    let (s, v) = poll.await.unwrap();
    assert_eq!(s, StatusCode::OK, "the long poll across the handoff: {v}");
    assert_ne!(new, old);

    recv.wait("/m", ids.len(), 15_000).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let seen = delivered(&recv, "/m");
    assert_eq!(seen.len(), ids.len());
    assert!(seen.values().all(|n| *n == 1), "a planned handoff shouldn't redeliver: {seen:?}");
}

async fn a_node_that_takes_the_log_behind_the_leaders_back_is_fenced(kind: Kind) {
    let Some(f) = Fleet::start(kind, "fence", 2).await else { return };
    let leader = f.leader().unwrap();
    let via = f.nodes[f.non_leader(&[])].base.clone();
    let first = publish(&via, json!({ "url": "http://example.test/x", "delay": "1h" })).await;
    let tenures = f.tenures();

    // Something opens the log without the lease (a partition, a confused operator): it has
    // everything acknowledged, and the leader can't commit any more.
    let dir = tempfile::tempdir().unwrap();
    let usurper = tasks::store::log::LogStore::open(f.log_config(dir.path().to_path_buf())).await.unwrap();
    assert!(tasks::store::Store::msg_get(&*usurper, &first).await.unwrap().is_some());

    // The leader still holds the lease: its next write fails, it takes the log back, and the
    // request that hit the fence runs again there. The client sees only success.
    let second = publish(&via, json!({ "url": "http://example.test/x", "delay": "1h" })).await;
    assert_eq!(f.nodes[leader].tasks.status().tenures, tenures[leader] + 1);
    let err = tasks::store::Store::kv_put(&*usurper, "k", &json!(1), tasks::store::Expect::Any, None).await.unwrap_err();
    assert!(err.to_string().contains("unavailable"), "the usurper can't commit: {err}");
    for id in [first, second] {
        let (s, m) = call(&via, Method::GET, &format!("/v1/tasks/messages/{id}"), None, None).await;
        assert_eq!(s, StatusCode::OK, "{m}");
    }
}

/// A node alone upgrading from SQLite: its old database becomes the cell's default tenant.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_alone_imports_its_old_database() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("tasks.db");
    let id = {
        let store = Arc::new(tasks::store::sqlite::SqliteStore::open(&old, 4).unwrap());
        let t = tasks::Tasks::new(fast_config(), store).await.unwrap();
        let p = t.publish(serde_json::from_value(json!({ "url": "http://example.test/x", "delay": "1h" })).unwrap()).await.unwrap();
        p[0].message_id.clone()
    };
    let (objects, prefix) = bucket();
    let mut log = LogConfig::new(objects, prefix, dir.path().join("node"));
    log.shards = 4;
    assert!(tasks::store::log::import_sqlite(&log, "default", &old).await.unwrap());
    let cluster = tokio::task::block_in_place(|| Cluster::join(Box::new(Memory::solo()), ClusterConfig::for_tests("solo", "http://127.0.0.1:9", SECRET))).unwrap();
    let mut cfg = NodeConfig::new(log.clone(), fast_config(), Arc::new(Servers::sqlite(&dir.path().join("servers.db")).unwrap()));
    cfg.single = true;
    let node = TasksNode::start(cluster, cfg).await.unwrap();
    let cell = node.cell().unwrap();
    let router = cell.router();
    let resp = tower::ServiceExt::oneshot(router, axum::http::Request::get(format!("/v1/tasks/messages/{id}")).body(axum::body::Body::empty()).unwrap()).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    node.shutdown().await;
    assert!(!tasks::store::log::import_sqlite(&log, "default", &old).await.unwrap(), "only into a new log");
}

/// A server exists while its data does, whatever the list says: one that a leader of the version
/// before made or deleted, a list that was lost or couldn't be written. The list follows, the data
/// is never touched for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_exists_while_its_data_does() {
    let dir = tempfile::tempdir().unwrap();
    let (objects, prefix) = bucket();
    let list_file = dir.path().join("servers.db");
    let servers = Arc::new(Servers::sqlite(&list_file).unwrap());
    let gone = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let told = gone.clone();
    servers.on_deleted(Box::new(move |id| told.lock().unwrap().push(id.to_string())));
    let open = async |n: u32| {
        let mut log = LogConfig::new(objects.clone(), prefix.clone(), dir.path().join(format!("node-{n}")));
        log.shards = 4;
        log.commit_ms = 5;
        let cluster = tokio::task::block_in_place(|| Cluster::join(Box::new(Memory::solo()), ClusterConfig::for_tests("solo", "http://127.0.0.1:9", SECRET))).unwrap();
        let mut engine = fast_config();
        engine.require_auth = true;
        let mut cfg = NodeConfig::new(log, engine, servers.clone());
        cfg.single = true;
        cfg.operator = Some(roll_auth::AdminToken::new(OPERATOR).unwrap());
        let node = TasksNode::start(cluster, cfg).await.unwrap();
        let api = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", api.local_addr().unwrap());
        let router = node.router();
        tokio::spawn(async move { axum::serve(api, router).await.unwrap() });
        (node, base)
    };
    let list = async |base: &str| {
        let v = call(base, Method::GET, "/v1/tasks/servers", None, None).await.1;
        v.as_array().unwrap_or_else(|| panic!("{v}")).iter().map(|s| (s["id"].as_str().unwrap().to_string(), s["name"].as_str().unwrap().to_string())).collect::<Vec<_>>()
    };
    let listed = async |base: &str, want: &[(&str, &str)]| {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let got = list(base).await;
            if got.iter().map(|(i, n)| (i.as_str(), n.as_str())).eq(want.iter().copied()) {
                return;
            }
            assert!(Instant::now() < until, "{got:?} isn't {want:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let queue = async |base: &str, id: &str, name: &str| {
        let (s, v) = call(base, Method::PUT, &format!("/t/{id}/v1/tasks/queues/{name}"), None, Some(json!({}))).await;
        assert!(s.is_success(), "{v}");
    };
    let holds = async |base: &str, id: &str, name: &str| {
        let (s, v) = call(base, Method::GET, &format!("/t/{id}/v1/tasks/queues"), None, None).await;
        assert!(s.is_success() && v.to_string().contains(name), "{id}: {s} {v}");
    };

    // Two from before the list: a leader of the version before makes and deletes in the cell alone.
    let (node, base) = open(0).await;
    for id in ["jobs", "mail"] {
        node.cell().unwrap().create(id).await.unwrap();
    }
    queue(&base, "jobs", "first").await;
    node.shutdown().await;

    let (node, base) = open(1).await;
    listed(&base, &[("default", "default"), ("jobs", "jobs"), ("mail", "mail")]).await;
    let (s, v) = call(&base, Method::GET, "/v1/tasks/servers/jobs", None, None).await;
    assert_eq!((s, v), (StatusCode::OK, json!({ "id": "jobs", "name": "jobs", "protected": true, "path": "/t/jobs/v1/tasks" })));
    let (s, v) = call(&base, Method::PATCH, "/v1/tasks/servers/mail", None, Some(json!({ "name": " Mail ", "protected": false }))).await;
    assert_eq!((s, &v["name"], &v["protected"]), (StatusCode::OK, &json!("Mail"), &json!(false)), "{v}");
    // A new one has an id nobody chose, no key, and its own data.
    let (s, new) = call(&base, Method::POST, "/v1/tasks/servers", None, Some(json!({ "name": "jobs" }))).await;
    let id = new["id"].as_str().unwrap_or_else(|| panic!("{new}")).to_string();
    assert!(s == StatusCode::CREATED && id.starts_with("tsk_") && new["path"] == format!("/t/{id}/v1/tasks") && new.get("token").is_none(), "{new}");
    queue(&base, &id, "orders").await;
    let (s, k) = call(&base, Method::POST, &format!("/t/{id}/v1/tasks/api-keys"), None, Some(json!({ "name": "app" }))).await;
    assert!(s.is_success(), "{k}");
    let key = k["token"].as_str().unwrap();
    assert_eq!(call(&base, Method::GET, &format!("/t/{id}/v1/tasks/queues"), Some(key), None).await.0, StatusCode::OK);
    // Its key opens its API and never the list; nobody chooses an id.
    for (m, p) in [(Method::GET, "/v1/tasks/servers".to_string()), (Method::DELETE, format!("/v1/tasks/servers/{id}"))] {
        assert_eq!(call(&base, m, &p, Some(key), None).await.0, StatusCode::UNAUTHORIZED, "{p}");
    }
    assert_eq!(call(&base, Method::POST, "/v1/tasks/servers", None, Some(json!({ "name": "x", "id": "x" }))).await.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(call(&base, Method::POST, "/_roll/tenants", None, Some(json!({ "id": id.replace("tsk_0", "tsk_1") }))).await.0, StatusCode::BAD_REQUEST);
    for name in ["", "  ", "a\nb", &"x".repeat(65)] {
        assert_eq!(call(&base, Method::POST, "/v1/tasks/servers", None, Some(json!({ "name": name }))).await.0, StatusCode::BAD_REQUEST, "{name:?}");
    }
    for (m, body) in [(Method::DELETE, None), (Method::PATCH, Some(json!({ "name": "x" })))] {
        assert_eq!(call(&base, m, "/v1/tasks/servers/default", None, body).await.0, StatusCode::BAD_REQUEST);
    }
    // What `/_roll/tenants` makes and deletes is in the list and off it by its answer.
    assert_eq!(call(&base, Method::POST, "/_roll/tenants", None, Some(json!({ "id": "pv-1" }))).await.0, StatusCode::CREATED);
    assert_eq!(list(&base).await.len(), 5);
    assert_eq!(call(&base, Method::DELETE, "/_roll/tenants/pv-1", None, None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(call(&base, Method::DELETE, "/v1/tasks/servers/jobs", None, None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(list(&base).await, [("default".into(), "default".into()), ("mail".into(), "Mail".into()), (id.clone(), "jobs".into())]);
    assert_eq!(call(&base, Method::DELETE, "/v1/tasks/servers/jobs", None, None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(std::mem::take(&mut *gone.lock().unwrap()), ["pv-1", "jobs"]);

    // The version before leads again: it deletes one, and makes one under a name that was deleted.
    node.cell().unwrap().delete("mail").await.unwrap();
    node.cell().unwrap().create("jobs").await.unwrap();
    queue(&base, "jobs", "second").await;
    node.shutdown().await;
    // And a crash left one in the list that was never made.
    let list_db = || code_sql::Db::open_or_test(&code_sql::Target::Sqlite(list_file.clone()), "tasks").unwrap();
    list_db().execute("INSERT INTO tasks_servers (id, name, protected) VALUES ('tsk_half', 'half', 0)", ()).unwrap();
    let (node, base) = open(2).await;
    listed(&base, &[("default", "default"), ("jobs", "jobs"), (&id, "jobs")]).await;
    holds(&base, "jobs", "second").await;
    holds(&base, &id, "orders").await;
    let mut left = std::mem::take(&mut *gone.lock().unwrap());
    left.sort();
    assert_eq!(left, ["mail", "tsk_half"], "the deleted one stays deleted");
    node.shutdown().await;

    // The list lost: every server is still there, and written down again by its id.
    list_db().execute("DELETE FROM tasks_servers", ()).unwrap();
    let (node, base) = open(3).await;
    listed(&base, &[("default", "default"), ("jobs", "jobs"), (&id, &id)]).await;
    holds(&base, &id, "orders").await;
    // Nor does one look deleted while the list is behind.
    list_db().execute("DELETE FROM tasks_servers", ()).unwrap();
    assert_eq!(call(&base, Method::GET, "/v1/tasks/servers/jobs", None, None).await.0, StatusCode::OK);
    list_db().execute("DELETE FROM tasks_servers", ()).unwrap();
    assert_eq!(list(&base).await, [("default".into(), "default".into()), ("jobs".into(), "jobs".into()), (id.clone(), id.clone())]);
    node.shutdown().await;

    // The list can't be read at all: the servers run without it.
    list_db().execute("DROP TABLE tasks_servers", ()).unwrap();
    let (node, base) = open(4).await;
    assert_eq!(call(&base, Method::GET, "/v1/tasks/servers", None, None).await.0, StatusCode::INTERNAL_SERVER_ERROR);
    holds(&base, "jobs", "second").await;
    holds(&base, &id, "orders").await;
    assert_eq!(*gone.lock().unwrap(), Vec::<String>::new());
    node.shutdown().await;
}

/// With nothing to follow a standby looks less and less often; with the first new entry it's as often as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_standby_looks_less_often_while_nothing_comes() {
    let objects = Arc::new(Asked::default());
    let mut f = Fleet::start_on(objects.clone(), "tasks".into(), Leases::Memory(MemoryStore::new())).await;
    f.add().await;
    f.add().await;
    f.settle().await;
    let recv = Receiver::start().await;
    let quiet = async || {
        // (Until the delivery's own entries are through, and the wait has grown.)
        f.standby_caught_up().await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        let before = objects.next.load(Ordering::Relaxed);
        tokio::time::sleep(Duration::from_secs(4)).await;
        objects.next.load(Ordering::Relaxed) - before
    };
    let asked = quiet().await;
    assert!((3..=7).contains(&asked), "{asked} times in four seconds");
    // What comes then is there after the longest wait at most, and what follows it soon.
    publish(&f.nodes[0].base, json!({"url": recv.url("/first"), "body": "x"})).await;
    f.standby_caught_up().await;
    let before = objects.next.load(Ordering::Relaxed);
    for n in 0..10 {
        publish(&f.nodes[0].base, json!({"url": recv.url("/more"), "body": format!("{n}")})).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let asked = objects.next.load(Ordering::Relaxed) - before;
    assert!(asked >= 10, "{asked} times in a second");
    assert!(quiet().await <= 7);
}

/// Before a standby looks again, so much comes that the log is pruned past its copy. It notices soon, not only at the next of its
/// occasional checks, and copies the cell again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_standby_that_the_log_was_pruned_past_copies_it_again() {
    let objects = Arc::new(Asked::default());
    let mut f = Fleet::start_on(objects.clone(), "tasks".into(), Leases::Memory(MemoryStore::new())).await;
    f.tune = |cfg| {
        cfg.check_every = Duration::from_secs(3600);
        cfg.log.snapshot_bytes = 200_000;
    };
    f.add().await;
    f.add().await;
    f.settle().await;
    f.standby_caught_up().await;
    let leader = f.leader().unwrap();
    let standby = 1 - leader;
    let recv = Receiver::start().await;
    let began = f.copy_of(standby).expect("it has a copy");
    objects.held.send_replace(true);
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        let (pruned, follows) = (f.nodes[leader].tasks.log_stats().unwrap().pruned, f.nodes[standby].tasks.status().following);
        if follows.is_some_and(|s| pruned > s) {
            break;
        }
        assert!(Instant::now() < until, "the log was never pruned past the standby: {pruned}, {follows:?}");
        for _ in 0..20 {
            publish(&f.nodes[leader].base, json!({"url": recv.url("/much"), "body": "x".repeat(20_000), "delay": "1h"})).await;
        }
    }
    objects.held.send_replace(false);
    let until = Instant::now() + Duration::from_secs(30);
    while f.copy_of(standby).is_none_or(|now| now == began) {
        assert!(Instant::now() < until, "it follows nothing any more: {:?}", f.nodes[standby].tasks.status());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    f.standby_caught_up().await;
}
