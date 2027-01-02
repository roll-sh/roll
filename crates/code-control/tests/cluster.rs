//! roll code as a cluster (docs/code/cluster.md): three nodes in one process, each a `Code` with
//! its own HTTP server on a random port, sharing one database pair and one object directory.
//! With `ROLL_CODE_TEST_DATABASE` the databases are two fresh Postgres schemas and every node
//! has pools of its own, as separate processes would; without it, one SQLite pair shared by
//! every node. Leases and membership are in code's database, or with
//! `ROLL_CODE_TEST_CLUSTER_BACKEND=dynamodb` in a fresh table on DynamoDB Local at
//! `ROLL_CLUSTER_TEST_DYNAMODB` (`pnpm test:code --docker` runs the file both ways). Cluster
//! timings are `ClusterConfig::for_tests` (twice as long on Postgres or DynamoDB).
//!
//! Covered: every kind of repo request through every node runs on the repo's owner (API, git
//! push and clone, event streams, MCP, whose calls arrive there marked as MCP's); concurrent landings through every node land exactly
//! once; a killed owner's repos move after its leases expire with nothing acknowledged lost, its
//! merge-queue batch landing and its running review run again; a joining node takes repos over
//! with no request failing; draining moves everything off a node; a rename keeps the owner; an
//! event stream ends when its repo moves; the health check.

mod common;

use async_trait::async_trait;
use axum::body::Bytes;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use code_control::model::{Change, Check, CheckStatus, RepoRow};
use code_control::{ClusterBackend, Code, Config, DatabaseConfig, Databases, Ran, Runner, Tree};
use roll_cluster::{ClusterConfig, DynamoDbConfig};
use common::{git, git_raw, write};
use parking_lot::Mutex;
use pg_storage::{Objects, StorageConfig};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::task::AbortHandle;

const SECRET: &[u8] = b"cluster test secret, 32 bytes!!!";

// ── the cluster under test ──

enum Backend {
    Sqlite { store: code_sql::Db, control: code_sql::Db },
    Postgres { url: String, store: String, control: String },
}

struct Env {
    dir: tempfile::TempDir,
    db: Backend,
    /// Leases on DynamoDB (this table) instead of code's database.
    dynamodb: Option<DynamoDbConfig>,
}

impl Env {
    fn new(name: &str) -> Env {
        // Warnings (slow renewals, fenced leases, failed forwards) show up for failing tests.
        let _ = tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "roll_cluster=info,code_control=warn".into()))
            .with_test_writer()
            .try_init();
        let dir = tempfile::tempdir().unwrap();
        let db = match std::env::var(code_sql::TEST_DATABASE_ENV) {
            Ok(url) if !url.is_empty() => {
                let s = format!("{:x}", rand::random::<u64>());
                // A schema's name holds no hyphen.
                let name = name.replace('-', "_");
                Backend::Postgres { url, store: format!("t_{s}_{name}_st"), control: format!("t_{s}_{name}_ct") }
            }
            _ => {
                let open = |f: &str| code_sql::Db::open_sqlite(&dir.path().join(f), code_sql::SqliteOptions::default()).unwrap();
                Backend::Sqlite { store: open("code.db"), control: open("control.db") }
            }
        };
        let dynamodb = match std::env::var("ROLL_CODE_TEST_CLUSTER_BACKEND").as_deref() {
            Ok("dynamodb") => {
                let endpoint = std::env::var("ROLL_CLUSTER_TEST_DYNAMODB").expect("ROLL_CLUSTER_TEST_DYNAMODB: DynamoDB Local's endpoint");
                let mut c = DynamoDbConfig::new(format!("t-{name}-{:x}", rand::random::<u64>()));
                c.endpoint = Some(endpoint);
                c.create_table = true;
                Some(c)
            }
            Ok("") | Ok("database") | Err(_) => None,
            Ok(other) => panic!("ROLL_CODE_TEST_CLUSTER_BACKEND={other}: database or dynamodb"),
        };
        Env { dir, db, dynamodb }
    }

    /// Statements on a shared Postgres (or DynamoDB Local) can take a good part of a second:
    /// twice the timings there.
    fn scale(&self) -> u32 {
        if matches!(self.db, Backend::Postgres { .. }) || self.dynamodb.is_some() { 2 } else { 1 }
    }

    fn cluster_config(&self, id: &str, url: &str) -> ClusterConfig {
        let mut c = ClusterConfig::for_tests(id, url, SECRET);
        let k = self.scale();
        for d in [
            &mut c.heartbeat,
            &mut c.node_ttl,
            &mut c.lease_ttl,
            &mut c.renew_every,
            &mut c.lease_margin,
            &mut c.sweep_every,
            &mut c.rebalance_every,
            &mut c.handoff_timeout,
        ] {
            *d *= k;
        }
        c
    }

    /// How long a takeover can take: the dead node's lease expires, then a sweep takes it.
    fn takeover(&self) -> Duration {
        Duration::from_millis(1500 * u64::from(self.scale())) + Duration::from_secs(10)
    }
}


struct Node {
    id: String,
    code: Arc<Code>,
    url: String,
    _home: tempfile::TempDir,
    accept: AbortHandle,
    conns: Arc<Mutex<Vec<AbortHandle>>>,
    dead: AtomicBool,
    /// Every request another node forwarded here: its path, and whether it arrived as a call through
    /// an MCP server (`roll_auth::mcp::through_mcp_server`).
    hops: Arc<Mutex<Vec<(String, bool)>>>,
}

impl Node {
    fn cluster(&self) -> &Arc<roll_cluster::Cluster> {
        self.code.cluster().expect("a cluster node")
    }

    fn owns(&self, repo_id: &str) -> bool {
        !self.dead.load(Ordering::SeqCst) && self.cluster().owns(repo_id)
    }

    fn served(&self) -> u64 {
        self.code.repo_requests_served()
    }

    /// Die like a killed process: the port closes, open connections drop, and the cluster
    /// membership stops without a goodbye (no `Lost`, no release: its leases expire).
    fn kill(&self) {
        self.dead.store(true, Ordering::SeqCst);
        // Closed once this returns, as a dead process's are: a request sent after it finds no port,
        // never a connection that's about to be reset.
        let closed = |t: &AbortHandle| {
            t.abort();
            let until = Instant::now() + Duration::from_secs(5);
            while !t.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        closed(&self.accept);
        let conns: Vec<AbortHandle> = self.conns.lock().drain(..).collect();
        conns.iter().for_each(AbortHandle::abort);
        conns.iter().for_each(closed);
        self.cluster().fault_kill();
    }
}

async fn start_node(env: &Env, id: &str, f: &(dyn Fn(&mut Config) + Send + Sync)) -> Node {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}");
    let home = tempfile::tempdir().unwrap();
    let mut config = Config::local(home.path().to_path_buf());
    config.cluster = Some(env.cluster_config(id, &url));
    if let Some(d) = &env.dynamodb {
        config.cluster_backend = ClusterBackend::DynamoDb(d.clone());
    }
    config.cluster_single_host = true;
    config.review.index = false;
    f(&mut config);
    let objects = Objects::new(&StorageConfig::Local(env.dir.path().join("objects"))).unwrap();
    let code = match &env.db {
        Backend::Sqlite { store, control } => {
            Code::open_on(config, objects, Databases { store: store.clone(), control: control.clone(), cluster: None }).unwrap()
        }
        Backend::Postgres { url, store, control } => {
            let mut d = DatabaseConfig::new(url.clone());
            d.connections = 8;
            d.store_schema = store.clone();
            d.control_schema = control.clone();
            config.database = Some(d);
            Code::open(config, objects).unwrap()
        }
    };
    // As rolld mounts it: hops verified first (`accept_forwarded`, which puts a hop's signed MCP
    // mark back), then what decides; here, a note of what arrived.
    let hops: Arc<Mutex<Vec<(String, bool)>>> = Arc::default();
    let seen = hops.clone();
    let router = code_control::api::router(code.clone())
        .layer(axum::middleware::from_fn(move |req: axum::extract::Request, next: axum::middleware::Next| {
            if req.extensions().get::<roll_cluster::Forwarded>().is_some() {
                seen.lock().push((req.uri().path().to_string(), roll_auth::mcp::through_mcp_server(req.extensions())));
            }
            next.run(req)
        }))
        .layer(axum::middleware::from_fn_with_state(code.clone(), code_control::agents::public::route))
        // The client's address as rolld's gate leaves it.
        .layer(axum::middleware::from_fn(|mut req: axum::extract::Request, next: axum::middleware::Next| {
            if let Some(ip) = req.headers().get("x-test-client").map(|v| v.to_str().unwrap().to_string()) {
                req.extensions_mut().insert(roll_cluster::ClientAddr(ip));
            }
            next.run(req)
        }))
        .layer(axum::middleware::from_fn_with_state(code.cluster().expect("a cluster node").clone(), roll_cluster::accept_forwarded));
    // A server of our own (not axum::serve) so a kill can drop every open connection.
    let conns: Arc<Mutex<Vec<AbortHandle>>> = Arc::default();
    let c2 = conns.clone();
    let accept = tokio::spawn(async move {
        loop {
            let Ok((stream, peer)) = listener.accept().await else { continue };
            let svc = router.clone().layer(axum::Extension(axum::extract::ConnectInfo(peer)));
            let svc = hyper_util::service::TowerToHyperService::new(svc);
            let io = hyper_util::rt::TokioIo::new(stream);
            let t = tokio::spawn(async move {
                let _ = hyper::server::conn::http1::Builder::new().serve_connection(io, svc).with_upgrades().await;
            });
            let mut c = c2.lock();
            c.retain(|h| !h.is_finished());
            c.push(t.abort_handle());
        }
    })
    .abort_handle();
    Node { id: id.into(), code, url, _home: home, accept, conns, dead: AtomicBool::new(false), hops }
}

struct Net {
    env: Env,
    nodes: Vec<Node>,
    http: reqwest::Client,
    config: Arc<dyn Fn(&mut Config) + Send + Sync>,
}

const IDS: [&str; 4] = ["n-a", "n-b", "n-c", "n-d"];

async fn net(name: &str, n: usize) -> Net {
    net_with(name, n, Arc::new(|_: &mut Config| {})).await
}

async fn net_with(name: &str, n: usize, config: Arc<dyn Fn(&mut Config) + Send + Sync>) -> Net {
    let env = Env::new(name);
    let mut nodes = Vec::new();
    for id in &IDS[..n] {
        nodes.push(start_node(&env, id, &*config).await);
    }
    let http = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let net = Net { env, nodes, http, config };
    net.converge().await;
    net
}

impl Net {
    fn alive(&self) -> impl Iterator<Item = &Node> {
        self.nodes.iter().filter(|n| !n.dead.load(Ordering::SeqCst))
    }

    /// Wait until every live node sees every live node.
    async fn converge(&self) {
        let n = self.alive().count();
        until("the nodes see each other", Duration::from_secs(20), || self.alive().all(|x| x.cluster().nodes().len() == n)).await;
    }

    async fn add_node(&mut self) {
        let id = IDS[self.nodes.len()];
        let node = start_node(&self.env, id, &*self.config).await;
        self.nodes.push(node);
        self.converge().await;
    }

    /// Stop node `i` (it leaves the cluster) and start a new process in its place, with the
    /// same id and its own fresh state directory.
    async fn restart(&mut self, i: usize) {
        let old = &self.nodes[i];
        old.dead.store(true, Ordering::SeqCst);
        old.accept.abort();
        for c in old.conns.lock().drain(..) {
            c.abort();
        }
        let c = old.cluster().clone();
        tokio::task::spawn_blocking(move || c.leave()).await.unwrap();
        let id = old.id.clone();
        self.nodes[i] = start_node(&self.env, &id, &*self.config).await;
        self.converge().await;
    }

    /// The node that owns `repo_id` now.
    fn owner(&self, repo_id: &str) -> Option<usize> {
        let owners: Vec<usize> = (0..self.nodes.len()).filter(|i| self.nodes[*i].owns(repo_id)).collect();
        assert!(owners.len() <= 1, "{repo_id} is owned by {owners:?}");
        owners.first().copied()
    }

    async fn req(&self, node: usize, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        req(&self.http, &self.nodes[node].url, method, path, body).await
    }

    async fn ok(&self, node: usize, method: &str, path: &str, body: Option<Value>) -> Value {
        let (s, v) = self.req(node, method, path, body).await;
        assert!(s.is_success(), "{} {method} {path}: {s} {v}", self.nodes[node].id);
        v
    }

    /// `acme/{name}` with one landing (through `node`); its id.
    async fn repo(&self, node: usize, name: &str) -> String {
        let (s, v) = self.req(node, "POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" }))).await;
        assert!(s.is_success() || s == StatusCode::CONFLICT, "{s} {v}");
        let r = self.ok(node, "POST", "/v1/code/repos", Some(json!({ "owner": "acme", "name": name }))).await;
        let files = json!({ "README.md": { "content": format!("# {name}\n") } });
        self.ok(node, "POST", &format!("/v1/code/repos/acme/{name}/land"), Some(json!({ "message": "init", "files": files }))).await;
        r["id"].as_str().unwrap().to_string()
    }

    /// Subjects on `repo`'s main, oldest first.
    async fn log(&self, node: usize, repo: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let q = cursor.as_ref().map(|c| format!("&cursor={c}")).unwrap_or_default();
            let v = self.ok(node, "GET", &format!("/v1/code/repos/acme/{repo}/log?rev=main&limit=500{q}"), None).await;
            for item in v["items"].as_array().unwrap() {
                out.push(item["message"].as_str().unwrap().lines().next().unwrap().to_string());
            }
            match v["cursor"].as_str() {
                Some(c) => cursor = Some(c.to_string()),
                None => break,
            }
        }
        out.reverse();
        out
    }
}

async fn req(http: &reqwest::Client, base: &str, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut b = http.request(method.parse().unwrap(), format!("{base}{path}")).timeout(Duration::from_secs(60));
    if let Some(v) = body {
        b = b.header("content-type", "application/json").body(v.to_string());
    }
    match b.send().await {
        Ok(r) => {
            let s = StatusCode::from_u16(r.status().as_u16()).unwrap();
            let bytes = r.bytes().await.unwrap_or_default();
            let v = if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into())) };
            (s, v)
        }
        Err(e) => (StatusCode::BAD_GATEWAY, json!({ "error": format!("client: {e}") })),
    }
}

async fn until(what: &str, timeout: Duration, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn land_body(message: &str, path: &str) -> Value {
    json!({ "message": message, "files": { path: { "content": format!("{message}\n") } } })
}

/// Every acknowledged subject is on main exactly once (and nothing is on it twice).
fn assert_exactly_once(log: &[String], acked: &[String]) {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for m in log {
        *counts.entry(m.as_str()).or_default() += 1;
    }
    for (m, n) in &counts {
        assert!(*n == 1 || *m == "init", "{m} is on main {n} times");
    }
    for m in acked {
        assert_eq!(counts.get(m.as_str()).copied(), Some(1), "acknowledged landing {m:?} isn't on main once: {log:?}");
    }
}

// ── routing ──

/// Every kind of request for one repo, sent to every node, runs on the repo's owner: API reads
/// and landings, changes, threads and work items by id, git push and clone through other
/// nodes, an event stream through a node that doesn't own the repo (with an event emitted on yet
/// another node), MCP tool calls, and a rename (the old name redirects, the owner stays).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn every_request_for_a_repo_runs_on_its_owner() {
    let net = net("routing", 3).await;
    let repo_id = net.repo(0, "api").await;
    let o = net.owner(&repo_id).expect("someone owns it after a landing");
    let others: Vec<usize> = (0..3).filter(|i| *i != o).collect();
    let (p, q) = (others[0], others[1]);
    let before: Vec<u64> = net.nodes.iter().map(Node::served).collect();
    let base = "/v1/code/repos/acme/api";

    for i in 0..3 {
        net.ok(i, "POST", &format!("{base}/land"), Some(land_body(&format!("via {i}"), &format!("n{i}.txt")))).await;
        assert_eq!(net.ok(i, "GET", base, None).await["name"], "api");
        let tree = net.ok(i, "GET", &format!("{base}/tree/main/"), None).await;
        assert!(tree["entries"].as_array().unwrap().len() >= 2, "{tree}");
        let (s, text) = net.req(i, "GET", &format!("{base}/blob/main/n0.txt"), None).await;
        assert_eq!(s, StatusCode::OK);
        // Its size is known through every node, before any of it is read.
        let head = net.http.head(format!("{}{base}/blob/main/n0.txt", net.nodes[i].url)).send().await.unwrap();
        assert!(head.status().is_success() && head.headers()["content-length"].to_str().unwrap() != "0", "{head:?} {text}");
    }
    // Changes, threads and work items by id, each step through another node.
    let c = net.ok(p, "POST", &format!("{base}/changes"), Some(json!({ "title": "c", "message": "c", "files": { "c.txt": { "content": "c\n" } } }))).await;
    let cid = c["id"].as_str().unwrap();
    assert_eq!(net.ok(q, "GET", &format!("/v1/code/changes/{cid}"), None).await["id"], cid);
    let th = net.ok(q, "POST", &format!("/v1/code/changes/{cid}/threads"), Some(json!({ "path": "c.txt", "line": 1, "body": "looks fine" }))).await;
    let tid = th["id"].as_str().unwrap();
    assert_eq!(net.ok(p, "GET", &format!("/v1/code/threads/{tid}"), None).await["id"], tid);
    let w = net.ok(q, "POST", &format!("{base}/work"), Some(json!({ "title": "w" }))).await;
    let wid = w["id"].as_str().unwrap();
    assert_eq!(net.ok(p, "GET", &format!("/v1/code/work/{wid}"), None).await["id"], wid);
    let landed = net.ok(p, "POST", &format!("/v1/code/changes/{cid}/land"), None).await;
    assert!(landed.to_string().contains("landed"), "{landed}");

    // git: push through one node that doesn't own the repo, clone through the other.
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let out = git_raw(home, home, &["clone", &format!("{}/git/acme/api.git", net.nodes[p].url), "a"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let wa = home.join("a");
    write(&wa, "pushed.txt", "from git\n");
    git(home, &wa, &["add", "-A"]);
    git(home, &wa, &["commit", "-qm", "pushed through a node that doesn't own the repo"]);
    git(home, &wa, &["push", "-q", "origin", "HEAD:main"]);
    let head = git(home, &wa, &["rev-parse", "HEAD"]).trim().to_string();
    git(home, home, &["clone", "-q", &format!("{}/git/acme/api.git", net.nodes[q].url), "b"]);
    assert_eq!(std::fs::read_to_string(home.join("b/pushed.txt")).unwrap(), "from git\n");
    assert_eq!(git(home, &home.join("b"), &["rev-parse", "HEAD"]).trim(), head, "the same commit through every node");
    assert_eq!(net.ok(o, "GET", base, None).await["head_git"], head);

    // An event stream through a node that doesn't own the repo.
    let mut stream = net.http.get(format!("{}{base}/events", net.nodes[p].url)).send().await.unwrap();
    if stream.status().as_u16() != 200 {
        let s = stream.status();
        panic!("{s}: {}", stream.text().await.unwrap_or_default());
    }
    let seen = Arc::new(Mutex::new(String::new()));
    let s2 = seen.clone();
    let reader = tokio::spawn(async move {
        while let Ok(Some(chunk)) = stream.chunk().await {
            s2.lock().push_str(&String::from_utf8_lossy(&chunk));
        }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    net.ok(q, "POST", &format!("{base}/land"), Some(land_body("while streaming", "s.txt"))).await;
    // Emitted on a node that doesn't own the repo: it reaches the owner's feed.
    net.nodes[q].code.emit(&repo_id, "work", json!({ "id": "wi_from_elsewhere" }));
    until("the stream sees the landing and the forwarded event", Duration::from_secs(10), || {
        let s = seen.lock();
        s.contains("while streaming") && s.contains("wi_from_elsewhere")
    })
    .await;
    reader.abort();

    // MCP on a node that doesn't own the repo: its tool calls run on the owner, and arrive there as
    // calls through an MCP server (a forward's signed mark), where a plain request arrives unmarked.
    let to_repo = |n: &Node| n.hops.lock().drain(..).filter(|(path, _)| path.starts_with(base)).map(|(_, mcp)| mcp).collect::<Vec<bool>>();
    let plain = to_repo(&net.nodes[o]);
    assert!(!plain.is_empty() && plain.iter().all(|m| !m), "{plain:?}");
    let mcp = |sid: Option<String>, body: Value| {
        let mut b = net.http.post(format!("{}/v1/code/mcp", net.nodes[q].url)).header("content-type", "application/json").header("accept", "application/json");
        if let Some(s) = sid {
            b = b.header("mcp-session-id", s);
        }
        b.body(body.to_string()).send()
    };
    let init = mcp(None, json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } } }))
        .await
        .unwrap();
    let sid = init.headers()["mcp-session-id"].to_str().unwrap().to_string();
    mcp(Some(sid.clone()), json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await.unwrap();
    let call = |id: u64, name: &str, args: Value| json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": { "name": name, "arguments": args } });
    let r: Value = serde_json::from_slice(&mcp(Some(sid.clone()), call(1, "read_file", json!({ "repo": "acme/api", "path": "pushed.txt" }))).await.unwrap().bytes().await.unwrap()).unwrap();
    assert!(r["result"]["content"][0]["text"].as_str().unwrap().contains("from git"), "{r}");
    let r: Value = serde_json::from_slice(
        &mcp(Some(sid), call(2, "land", json!({ "repo": "acme/api", "message": "via mcp", "files": { "m.txt": { "content": "m\n" } } }))).await.unwrap().bytes().await.unwrap(),
    )
    .unwrap();
    assert!(r["result"]["isError"] != true, "{r}");
    let marked = to_repo(&net.nodes[o]);
    assert!(!marked.is_empty() && marked.iter().all(|m| *m), "{marked:?}");

    // A rename keeps the repo on the same owner (the lease is the repo id), and the old name keeps
    // working through any node: 301 on the API, followed by git.
    assert_eq!(net.ok(p, "PATCH", base, Some(json!({ "name": "web" }))).await["name"], "web");
    net.ok(q, "POST", "/v1/code/repos/acme/web/land", Some(land_body("after the rename", "r.txt"))).await;
    let (s, v) = net.req(q, "GET", &format!("{base}/refs"), None).await;
    assert_eq!((s, v["redirect"].as_str()), (StatusCode::MOVED_PERMANENTLY, Some("acme/web")));
    git(home, home, &["clone", "-q", &format!("{}/git/acme/api.git", net.nodes[p].url), "old"]);
    assert_eq!(std::fs::read_to_string(home.join("old/r.txt")).unwrap(), "after the rename\n");

    // Everything ran on the owner; the other nodes only forwarded.
    let after: Vec<u64> = net.nodes.iter().map(Node::served).collect();
    for i in &others {
        assert_eq!(after[*i], before[*i], "{} ran repo requests it doesn't own", net.nodes[*i].id);
    }
    assert!(after[o] >= before[o] + 24, "the owner ran them: {before:?} → {after:?}");
    assert_eq!(net.owner(&repo_id), Some(o), "the owner never changed");
    let log = net.log(p, "web").await;
    assert_exactly_once(&log, &["via 0".into(), "via 1".into(), "via 2".into(), "while streaming".into(), "via mcp".into(), "after the rename".into()]);
}

/// 64 landings at once, spread over every node: each acknowledged one is on main exactly once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_landings_through_every_node_land_exactly_once() {
    let net = net("landings", 3).await;
    net.repo(0, "api").await;
    let runs = (0..64).map(|i| {
        let (http, url) = (net.http.clone(), net.nodes[i % 3].url.clone());
        async move {
            let m = format!("land {i}");
            let (s, v) = req(&http, &url, "POST", "/v1/code/repos/acme/api/land", Some(land_body(&m, &format!("f{i}.txt")))).await;
            (m, s, v)
        }
    });
    let results = futures::future::join_all(runs).await;
    let mut acked = Vec::new();
    for (m, s, v) in results {
        assert_eq!(s, StatusCode::OK, "{m}: {v}");
        acked.push(m);
    }
    let log = net.log(1, "api").await;
    assert_eq!(log.len(), 65);
    assert_exactly_once(&log, &acked);
    let paths = net.ok(2, "GET", "/v1/code/repos/acme/api/paths/main", None).await;
    assert_eq!(paths["paths"].as_array().unwrap().len(), 65);
}

/// A fetch that another node passes on counts for the client it came from, not for that node.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forwarded_fetch_counts_for_its_client() {
    let net = net("fetches", 2).await;
    let id = net.repo(0, "api").await;
    let head = net.ok(0, "GET", "/v1/code/repos/acme/api", None).await["head_git"].as_str().unwrap().to_string();
    let owner = net.owner(&id).unwrap();
    let sends = &net.nodes[owner].code.git_budget.gate().sends;
    let who = |ip: &str| code_git::Who::Address(ip.into());
    // One address has as many as it may.
    let soon = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut has = Vec::new();
    for _ in 0..8 {
        has.push(sends.enter(&who("203.0.113.7"), 8, soon).await.unwrap());
    }
    let pkt = |s: &str| format!("{:04x}{s}", s.len() + 4);
    let body = pkt("command=fetch\n") + "0001" + &pkt(&format!("want {head}\n")) + &pkt("done\n") + "0000";
    let fetch = |ip: &'static str| {
        let sent = net.http.post(format!("{}/git/acme/api.git/git-upload-pack", net.nodes[1 - owner].url)).header("git-protocol", "version=2").header("x-test-client", ip).body(body.clone()).send();
        tokio::spawn(async move { sent.await.unwrap().status() })
    };
    let waits = fetch("203.0.113.7");
    until("it's in line", Duration::from_secs(5), || sends.count().1 == 1).await;
    assert_eq!(fetch("203.0.113.8").await.unwrap(), StatusCode::OK, "another address has places of its own");
    assert!(!waits.is_finished());
    has.pop();
    assert_eq!(waits.await.unwrap(), StatusCode::OK);
}

/// Once its pack is planned a clone needs its repo no more: when its node stops that moves to another at once, while a slow client still
/// reads. The node stays in the cluster until all of it is sent, also through another node.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_clone_under_way_lets_its_repo_move() {
    use futures::StreamExt;
    let net = net_with("clone-moves", 2, Arc::new(|c| c.cluster.as_mut().unwrap().handoff_timeout = Duration::from_secs(60))).await;
    let id = net.repo(0, "api").await;
    // More than fits on the way to a client that doesn't read.
    let mut x = 1u64;
    let mut noise = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        format!("{x:016x}")
    };
    for n in 0..8 {
        let content: String = (0..256 << 10).map(|_| noise()).collect();
        net.ok(0, "POST", "/v1/code/repos/acme/api/land", Some(json!({ "message": "more", "files": { format!("{n}.txt"): { "content": content } } }))).await;
    }
    let head = net.ok(0, "GET", "/v1/code/repos/acme/api", None).await["head_git"].as_str().unwrap().to_string();
    let o = net.owner(&id).unwrap();
    let node = &net.nodes[o];
    let pkt = |s: &str| format!("{:04x}{s}", s.len() + 4);
    let body = pkt("command=fetch\n") + "0001" + &pkt(&format!("want {head}\n")) + &pkt("done\n") + "0000";
    let sent = net.http.post(format!("{}/git/acme/api.git/git-upload-pack", net.nodes[1 - o].url)).header("git-protocol", "version=2").body(body).send().await.unwrap();
    assert_eq!(sent.status(), StatusCode::OK);
    let mut read = sent.bytes_stream();
    let mut got = Vec::new();
    // (Its first byte comes before it's planned, the pack's header after.)
    while !got.windows(4).any(|w| w == b"PACK") {
        got.extend_from_slice(&read.next().await.unwrap().unwrap());
    }

    let drain = tokio::spawn({
        let cluster = node.cluster().clone();
        async move { cluster.drain(Duration::from_secs(60)).await }
    });
    until("the repo is handed over", Duration::from_secs(10), || !node.owns(&id)).await;
    net.ok(1 - o, "POST", "/v1/code/repos/acme/api/land", Some(land_body("after the move", "m.txt"))).await;
    assert_eq!(node.code.git_budget.gate().sends.count().0, 1, "it's still being sent");
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!drain.is_finished(), "its node left before it was sent");
    while let Some(more) = read.next().await {
        got.extend_from_slice(&more.unwrap());
    }
    assert!(got.len() > 12 << 20 && got.ends_with(b"0000"), "{} bytes", got.len());
    tokio::time::timeout(Duration::from_secs(10), drain).await.expect("nothing is left to send").unwrap();
    assert_eq!(node.cluster().stats().handoff_failures, 0);
}

// ── failures ──

/// What a node keeps of the requests that wait for a repo is bounded, however many come: while it moves, large ones that find no
/// room are told at once to come back, and small ones wait. All that waited are answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn what_waits_for_a_repo_is_bounded() {
    let set = |c: &mut Config| {
        let c = c.cluster.as_mut().unwrap();
        (c.keep, c.handoff_timeout) = (1 << 20, Duration::from_secs(20));
    };
    let net = net_with("bounded", 2, Arc::new(set)).await;
    let repo_id = net.repo(0, "api").await;
    let o = net.owner(&repo_id).unwrap();
    let under_way = net.nodes[o].cluster().guard(&repo_id).expect("it's the owner's");
    let drain = tokio::spawn({
        let cluster = net.nodes[o].cluster().clone();
        async move { cluster.drain(Duration::from_secs(20)).await }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let url = net.nodes[1 - o].url.clone();
    let send = |method: &'static str, path: &str, body: Option<Value>| {
        let mut b = net.http.request(method.parse().unwrap(), format!("{url}{path}")).timeout(Duration::from_secs(60));
        if let Some(v) = body {
            b = b.header("content-type", "application/json").body(v.to_string());
        }
        tokio::spawn(async move {
            let r = b.send().await.unwrap();
            (r.status(), r.headers().contains_key("retry-after"))
        })
    };
    // 200 kB each, of which three have room in three quarters of 1 MiB.
    let large: Vec<_> = (0..24).map(|i| send("POST", "/v1/code/repos/acme/api/land", Some(json!({ "message": format!("large {i}"), "files": { format!("large{i}.txt"): { "content": "m".repeat(200_000) } } })))).collect();
    let small: Vec<_> = (0..24).map(|_| send("GET", "/v1/code/repos/acme/api", None)).collect();
    // (Well before the handoff gives up, which would answer all of them.)
    until("those without room are answered", Duration::from_secs(12), || large.iter().filter(|r| r.is_finished()).count() == 21).await;
    assert!(small.iter().all(|r| !r.is_finished()), "the repo is nobody's");
    drop(under_way);
    let (mut landed, mut later) = (0, 0);
    for r in large {
        match r.await.unwrap() {
            (StatusCode::OK, _) => landed += 1,
            (StatusCode::SERVICE_UNAVAILABLE, true) => later += 1,
            other => panic!("{other:?}"),
        }
    }
    assert_eq!((landed, later), (3, 21));
    for r in small {
        assert_eq!(r.await.unwrap().0, StatusCode::OK);
    }
    drain.await.unwrap();
}

/// A repo is handed off while a request that takes long is under way there, as a push is. The handoff waits for that one, and a small
/// request for the repo through another node waits for the handoff, longer than a lease, and is answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_small_request_waits_out_a_handoff_that_waits_for_a_long_one() {
    let net = net_with("long", 2, Arc::new(|c| c.cluster.as_mut().unwrap().handoff_timeout = Duration::from_secs(20))).await;
    let repo_id = net.repo(0, "api").await;
    let o = net.owner(&repo_id).unwrap();
    let long = net.nodes[o].cluster().guard(&repo_id).expect("it's the owner's");
    let drain = tokio::spawn({
        let cluster = net.nodes[o].cluster().clone();
        async move { cluster.drain(Duration::from_secs(20)).await }
    });
    let cfg = net.nodes[1 - o].cluster().config();
    let holds = cfg.lease_ttl + cfg.sweep_every * 2 + Duration::from_secs(3);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (http, url) = (net.http.clone(), net.nodes[1 - o].url.clone());
    let small = tokio::spawn(async move { req(&http, &url, "GET", "/v1/code/repos/acme/api", None).await });
    tokio::time::sleep(holds).await;
    assert!(!small.is_finished(), "the repo is nobody's until the long one is over");
    drop(long);
    let (status, body) = tokio::time::timeout(Duration::from_secs(10), small).await.expect("it goes on").unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    drain.await.unwrap();
}

/// A repo moves while long files of it are being sent, however slowly they're taken: they're all there by then. Whoever reads on gets
/// the whole file, and hears that it broke off where the node is gone before that.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_repo_moves_while_its_files_are_being_sent() {
    const LONG: usize = 30 << 20;
    let net = net_with("sends", 2, Arc::new(|c| c.cluster.as_mut().unwrap().handoff_timeout = Duration::from_secs(15))).await;
    let repo_id = net.repo(0, "api").await;
    let base = "/v1/code/repos/acme/api";
    net.ok(0, "POST", &format!("{base}/land"), Some(json!({ "message": "long", "files": { "long.txt": { "content": "x".repeat(LONG) } } }))).await;
    let o = net.owner(&repo_id).unwrap();
    // One asks the owner, two the other node.
    let mut reads = Vec::new();
    for node in [o, 1 - o, 1 - o] {
        let mut r = reqwest::Client::new().get(format!("{}{base}/blob/main/long.txt", net.nodes[node].url)).send().await.unwrap();
        assert_eq!((r.status().as_u16(), r.content_length()), (200, Some(LONG as u64)));
        let first = r.chunk().await.unwrap().unwrap().len();
        reads.push((r, first));
    }
    let drain = tokio::spawn({
        let cluster = net.nodes[o].cluster().clone();
        async move { cluster.drain(Duration::from_secs(20)).await }
    });
    until("the repo is the other node's", Duration::from_secs(10), || net.owner(&repo_id) == Some(1 - o)).await;
    assert!(!drain.is_finished(), "the node stays for what it's sending");
    let rest = async |(mut r, mut n): (reqwest::Response, usize)| -> Result<usize, reqwest::Error> {
        while let Some(c) = r.chunk().await? {
            n += c.len();
        }
        Ok(n)
    };
    let last = reads.pop().unwrap();
    for read in reads {
        assert_eq!(rest(read).await.unwrap(), LONG);
    }
    net.nodes[o].kill();
    assert!(rest(last).await.is_err(), "never a short file that looks whole");
    drain.await.unwrap();
    assert_eq!(net.nodes[o].cluster().stats().handoff_failures, 0);
}

/// Kill the owner while landings keep coming through the other nodes: after its lease expires
/// another node takes the repo and serves it, and every acknowledged landing is on main once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_dead_owners_repo_moves_and_keeps_every_acknowledged_landing() {
    let net = net("kill", 3).await;
    let repo_id = net.repo(0, "api").await;
    let o = net.owner(&repo_id).unwrap();
    let survivors: Vec<usize> = (0..3).filter(|i| *i != o).collect();
    let acked = Arc::new(Mutex::new(Vec::<String>::new()));
    let failed = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let mut workers = Vec::new();
    for w in 0..4 {
        let (http, url) = (net.http.clone(), net.nodes[survivors[w % 2]].url.clone());
        let (acked, failed, stop) = (acked.clone(), failed.clone(), stop.clone());
        workers.push(tokio::spawn(async move {
            let mut i = 0;
            while !stop.load(Ordering::SeqCst) {
                let m = format!("w{w} {i}");
                let (s, _) = req(&http, &url, "POST", "/v1/code/repos/acme/api/land", Some(land_body(&m, &format!("w{w}/{i}.txt")))).await;
                if s == StatusCode::OK {
                    acked.lock().push(m);
                } else if s == StatusCode::SERVICE_UNAVAILABLE {
                    // During takeover, 503 promises nothing ran and asks the caller to retry.
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                } else {
                    failed.fetch_add(1, Ordering::SeqCst);
                }
                i += 1;
            }
        }));
    }
    until("some landings", Duration::from_secs(20), || acked.lock().len() >= 20).await;
    let killed_at = Instant::now();
    net.nodes[o].kill();
    let at_kill = acked.lock().len();
    until("a survivor takes the repo", net.env.takeover(), || survivors.iter().any(|s| net.nodes[*s].owns(&repo_id))).await;
    let took = killed_at.elapsed();
    until("landings after the takeover", Duration::from_secs(30), || acked.lock().len() >= at_kill + 20).await;
    stop.store(true, Ordering::SeqCst);
    for w in workers {
        w.await.unwrap();
    }
    let n = net.owner(&repo_id).unwrap();
    assert!(survivors.contains(&n));
    // The lease had to expire first: no early takeover.
    assert!(took >= Duration::from_millis(500 * u64::from(net.env.scale())), "taken after {took:?}");
    let acked = acked.lock().clone();
    // Only requests in flight on the killed node may fail ambiguously; 503s were retried.
    assert!(failed.load(Ordering::SeqCst) <= 4, "{} landings failed", failed.load(Ordering::SeqCst));
    let log = net.log(survivors[0], "api").await;
    assert_exactly_once(&log, &acked);
}

/// Checks that pass, or (on the node that's told to) never finish.
#[derive(Default)]
struct GateRunner {
    hang: AtomicBool,
    started: AtomicUsize,
}

#[async_trait]
impl Runner for GateRunner {
    async fn plan(&self, _repo: &RepoRow, tree: &Tree<'_>) -> anyhow::Result<Vec<Check>> {
        let text = String::from_utf8_lossy(&tree.read("roll.toml").await?.unwrap_or_default()).into_owned();
        Ok(text
            .lines()
            .filter_map(|l| l.trim().strip_prefix("[checks.").and_then(|r| r.strip_suffix(']')))
            .map(|name| Check { name: name.into(), status: CheckStatus::Queued, source: "runner".into(), url: None, summary: None, started_at: None, finished_at: None, decision: None, diagnosis: None })
            .collect())
    }

    async fn run(&self, _repo: &RepoRow, _change: Option<&Change>, _tree: &Tree<'_>, check: &Check, _log: &code_control::ci::RunLog) -> anyhow::Result<Ran> {
        self.started.fetch_add(1, Ordering::SeqCst);
        if self.hang.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        Ok(Check { status: CheckStatus::Success, summary: Some("ok".into()), ..check.clone() }.into())
    }
}

/// The owner dies while its merge queue tests a batch: the node that takes the repo over picks
/// the batch up from the database, tests it again and lands every change once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_merge_queue_continues_a_dead_owners_batch() {
    a_batch_goes_on("queue", true).await;
}

/// The same when the owner hands the repo over while it tests: the handoff doesn't wait for the checks until it has failed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_batch_under_test_doesnt_hold_a_handoff() {
    a_batch_goes_on("queue-handoff", false).await;
}

async fn a_batch_goes_on(name: &str, dies: bool) {
    let net = net(name, 3).await;
    let repo_id = net.repo(0, "api").await;
    let base = "/v1/code/repos/acme/api";
    let toml = "[checks.ci]\nimage = \"busybox\"\nrun = \"true\"\n";
    net.ok(1, "POST", &format!("{base}/land"), Some(json!({ "message": "checks", "files": { "roll.toml": { "content": toml } } }))).await;
    net.ok(2, "PATCH", base, Some(json!({ "land_policy": "queue" }))).await;
    let o = net.owner(&repo_id).unwrap();
    let runners: Vec<Arc<GateRunner>> = (0..3).map(|_| Arc::new(GateRunner::default())).collect();
    runners[o].hang.store(true, Ordering::SeqCst);
    for (n, r) in net.nodes.iter().zip(&runners) {
        n.code.set_runner(r.clone());
        n.code.start_queues().unwrap();
    }
    let p = (o + 1) % 3;
    let mut ids = Vec::new();
    for i in 0..3 {
        let c = net.ok(p, "POST", &format!("{base}/changes"), Some(json!({ "title": format!("queued {i}"), "message": format!("queued {i}"), "files": { format!("q{i}.txt"): { "content": "q\n" } } }))).await;
        let id = c["id"].as_str().unwrap().to_string();
        let (s, v) = net.req(p, "POST", &format!("/v1/code/changes/{id}/enqueue"), Some(json!({ "lane": "normal" }))).await;
        assert_eq!(s, StatusCode::ACCEPTED, "{v}");
        ids.push(id);
    }
    until("the owner tests a batch", Duration::from_secs(20), || runners[o].started.load(Ordering::SeqCst) > 0).await;
    let q = net.ok(p, "GET", &format!("{base}/queue"), None).await;
    assert!(!q["batch"].is_null(), "a batch is in flight: {q}");
    if dies {
        net.nodes[o].kill();
    } else {
        net.nodes[o].cluster().drain(Duration::from_secs(20)).await;
        assert_eq!(net.nodes[o].cluster().stats().handoff_failures, 0, "the handoff didn't time out");
    }
    let deadline = Instant::now() + net.env.takeover() + Duration::from_secs(20);
    for id in &ids {
        loop {
            let (s, c) = net.req(p, "GET", &format!("/v1/code/changes/{id}"), None).await;
            if s == StatusCode::OK && c["state"] == "landed" {
                break;
            }
            assert!(Instant::now() < deadline, "{id} never landed: {c}");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    let n = net.owner(&repo_id).unwrap();
    assert_ne!(n, o);
    assert!(runners[n].started.load(Ordering::SeqCst) > 0, "the new owner tested the batch again");
    let log = net.log(p, "api").await;
    assert_exactly_once(&log, &["queued 0".into(), "queued 1".into(), "queued 2".into()]);
}

/// A mock Anthropic API whose first review doesn't answer until `release` is set (never, without
/// one); later ones answer at once, finding nothing wrong.
async fn mock_provider(release: Option<Arc<AtomicBool>>) -> (String, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let c2 = calls.clone();
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri, _h: HeaderMap, _b: Bytes| {
        let (calls, release) = (c2.clone(), release.clone());
        async move {
            if uri.path().ends_with("/count_tokens") {
                return axum::Json(json!({ "input_tokens": 500 })).into_response();
            }
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                match release {
                    Some(r) => {
                        while !r.load(Ordering::SeqCst) {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                    }
                    None => std::future::pending::<()>().await,
                }
            }
            let review = json!({ "walkthrough": "Adds a file.", "files": [], "diagram": null, "findings": [], "notes": [] });
            axum::Json(json!({
                "model": "claude-opus-5-5",
                "stop_reason": "end_turn",
                "content": [{ "type": "text", "text": review.to_string() }],
                "usage": { "input_tokens": 100, "output_tokens": 20 },
            }))
            .into_response()
        }
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (url, calls)
}

/// Nodes whose hosted reviewer is the mock at `url`.
fn reviewer_config(url: String) -> Arc<dyn Fn(&mut Config) + Send + Sync> {
    Arc::new(move |c: &mut Config| {
        c.review.hosted = Some(code_control::ai::Hosted { provider: "anthropic".into(), api_key: "sk-hosted".into(), base_url: Some(url.clone()), model: None, secondary_model: None });
        c.review.retry = code_review::provider::RetryPolicy { attempts: 1, base: Duration::from_millis(5), max_delay: Duration::from_millis(50), timeout: Duration::from_secs(3600) };
        c.review.retry_ms = 50;
    })
}

/// The owner dies in the middle of a review (the model never answers it): the node that takes
/// the repo over runs the job again, and the change gets its review.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_running_review_runs_again_after_its_owner_dies() {
    let (url, calls) = mock_provider(None).await;
    let net = net_with("review", 3, reviewer_config(url)).await;
    for n in &net.nodes {
        n.code.start_reviewer();
    }
    let repo_id = net.repo(0, "api").await;
    let base = "/v1/code/repos/acme/api";
    net.ok(1, "PATCH", &format!("{base}/reviewer"), Some(json!({ "enabled": true, "mode": "standard" }))).await;
    let o = net.owner(&repo_id).unwrap();
    let p = (o + 1) % 3;
    let c = net.ok(p, "POST", &format!("{base}/changes"), Some(json!({ "title": "t", "message": "t", "base": "main", "files": { "a.rs": { "content": "fn a() {}\n" } } }))).await;
    let id = c["id"].as_str().unwrap().to_string();
    until("the owner asks the model", Duration::from_secs(20), || calls.load(Ordering::SeqCst) >= 1).await;
    let jobs = net.ok(p, "GET", &format!("/v1/code/changes/{id}/ai-jobs"), None).await;
    assert_eq!(jobs[0]["state"], "running", "{jobs}");
    net.nodes[o].kill();
    let deadline = Instant::now() + net.env.takeover() + Duration::from_secs(20);
    loop {
        let (s, v) = net.req(p, "GET", &format!("/v1/code/changes/{id}/reviews"), None).await;
        if s == StatusCode::OK && v.as_array().is_some_and(|a| a.iter().any(|r| r["reviewer"]["kind"] == "roll" && !r["ai"].is_null())) {
            break;
        }
        assert!(Instant::now() < deadline, "no roll review: {v}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // The review is posted before its job is marked done: wait for that too.
    let mut jobs = Value::Null;
    while Instant::now() < deadline {
        jobs = net.ok(p, "GET", &format!("/v1/code/changes/{id}/ai-jobs"), None).await;
        if jobs[0]["state"] == "done" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!((jobs[0]["state"].as_str(), jobs[0]["attempts"].as_u64()), (Some("done"), Some(2)), "{jobs}");
    assert_ne!(net.owner(&repo_id), Some(o));
}

/// A node restarting (its reviewer starting again) leaves the reviews running on the other
/// nodes alone: each job runs once, on its repo's owner, and is billed once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn restarting_a_node_doesnt_run_another_nodes_review_again() {
    let release = Arc::new(AtomicBool::new(false));
    let (url, calls) = mock_provider(Some(release.clone())).await;
    let mut net = net_with("restart", 2, reviewer_config(url)).await;
    for n in &net.nodes {
        n.code.start_reviewer();
    }
    let repo_id = net.repo(0, "api").await;
    let base = "/v1/code/repos/acme/api";
    net.ok(1, "PATCH", &format!("{base}/reviewer"), Some(json!({ "enabled": true, "mode": "standard" }))).await;
    let o = net.owner(&repo_id).unwrap();
    let other = 1 - o;
    let c = net.ok(other, "POST", &format!("{base}/changes"), Some(json!({ "title": "t", "message": "t", "base": "main", "files": { "a.rs": { "content": "fn a() {}\n" } } }))).await;
    let id = c["id"].as_str().unwrap().to_string();
    until("the owner asks the model", Duration::from_secs(20), || calls.load(Ordering::SeqCst) >= 1).await;
    // The other node restarts (same id) and starts its reviewer while the review is running.
    net.restart(other).await;
    net.nodes[other].code.start_reviewer();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1, "the restarted node left the running review alone");
    let jobs = net.ok(other, "GET", &format!("/v1/code/changes/{id}/ai-jobs"), None).await;
    assert_eq!(jobs[0]["state"], "running", "{jobs}");
    release.store(true, Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let jobs = net.ok(other, "GET", &format!("/v1/code/changes/{id}/ai-jobs"), None).await;
        if jobs[0]["state"] == "done" {
            assert_eq!(jobs[0]["attempts"], 1, "{jobs}");
            break;
        }
        assert!(Instant::now() < deadline, "the review never finished: {jobs}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1, "one model call for one review");
    let usage = net.ok(other, "GET", "/v1/code/owners/acme/usage", None).await;
    assert_eq!(usage["totals"]["reviews"], 1, "metered once: {usage}");
}

// ── work that isn't per repo ──

/// A webhook receiver: each `landed` delivery's id and changeset.
async fn hook_receiver() -> (String, Arc<Mutex<Vec<(String, String)>>>) {
    let got: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let g = got.clone();
    let app = axum::Router::new().fallback(move |headers: HeaderMap, body: Bytes| {
        let got = g.clone();
        async move {
            let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let d = headers.get("x-roll-delivery").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            if v["event"] == "landed" {
                got.lock().push((d, v["data"]["changeset"].as_str().unwrap_or("").to_string()));
            }
            StatusCode::OK
        }
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/hook", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    (url, got)
}

/// Landings reach webhooks through one forwarder at a time: the cluster's `land-forwarder`
/// singleton. Kill the node running it while landings keep coming: it stops forwarding (it no
/// longer holds the singleton), another node takes the singleton over and carries on from the
/// cursor, and every landing is delivered exactly once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_land_forwarder_moves_with_its_singleton() {
    let (url, got) = hook_receiver().await;
    let net = net_with("forwarder", 3, Arc::new(|c: &mut Config| {
        c.review_app_retry_ms = 50;
        c.review.secret_key = Some(common::HARNESS_SECRET_KEY.into());
    }))
    .await;
    for n in &net.nodes {
        n.code.start_webhooks();
    }
    net.repo(0, "api").await;
    let (s, v) = net.req(1, "POST", "/v1/code/repos/acme/api/webhooks", Some(json!({ "url": url, "events": ["landed"] }))).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let mut landed = Vec::new();
    let land = |i: usize, node: usize| {
        let (http, base) = (net.http.clone(), net.nodes[node].url.clone());
        async move {
            let (s, v) = req(&http, &base, "POST", "/v1/code/repos/acme/api/land", Some(land_body(&format!("l{i}"), &format!("l{i}.txt")))).await;
            assert_eq!(s, StatusCode::OK, "{v}");
            v["changeset"].as_str().unwrap().to_string()
        }
    };
    for i in 0..10 {
        landed.push(land(i, i % 3).await);
    }
    let delivered = |want: &[String]| {
        let g = got.lock();
        want.iter().all(|cs| g.iter().any(|(_, c)| c == cs))
    };
    let wait = Duration::from_secs(20) + net.env.takeover();
    let deadline = Instant::now() + wait;
    while !delivered(&landed) {
        assert!(Instant::now() < deadline, "not every landing was delivered: {:?}", got.lock());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let holder = |n: &Node| n.owns(&format!("singleton:{}", code_control::webhooks::LAND_FORWARDER));
    let f = net.nodes.iter().position(holder).expect("a node runs the forwarder");
    net.nodes[f].kill();
    let survivors: Vec<usize> = (0..3).filter(|i| *i != f).collect();
    for i in 10..20 {
        landed.push(land(i, survivors[i % 2]).await);
    }
    // The dead node's forwarder doesn't hold the singleton any more: it forwards nothing.
    let dead = net.nodes[f].code.clone();
    let done = tokio::task::spawn_blocking(move || dead.forward_landings()).await.unwrap().unwrap();
    assert_eq!((done.landings, done.deliveries), (0, 0));
    let deadline = Instant::now() + wait;
    while !delivered(&landed) {
        assert!(Instant::now() < deadline, "landings after the forwarder died weren't all delivered: {:?}", got.lock());
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(survivors.iter().any(|s| holder(&net.nodes[*s])), "a survivor runs the forwarder now");
    // Nothing more arrives late: each landing went out in exactly one delivery.
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let g = got.lock().clone();
    for cs in &landed {
        let mut ids: Vec<&String> = g.iter().filter(|(_, c)| c == cs).map(|(d, _)| d).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 1, "landing {cs} went out in {} deliveries", ids.len());
    }
}

/// A landing on one node reaches a webhook within well under the forwarder's 5 s poll when the
/// forwarder runs on another node: the landing's transaction wakes every node's forwarder
/// (Postgres `NOTIFY`; in-process on SQLite).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn landings_on_one_node_wake_the_forwarder_on_another() {
    let got: Arc<Mutex<HashMap<String, Instant>>> = Arc::default();
    let g = got.clone();
    let app = axum::Router::new().fallback(move |body: Bytes| {
        let got = g.clone();
        async move {
            let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            if v["event"] == "landed" {
                got.lock().entry(v["data"]["changeset"].as_str().unwrap_or("").to_string()).or_insert_with(Instant::now);
            }
            StatusCode::OK
        }
    });
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/hook", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let net = net_with("wake", 3, Arc::new(|c: &mut Config| {
        c.review_app_retry_ms = 50;
        c.review.secret_key = Some(common::HARNESS_SECRET_KEY.into());
    }))
    .await;
    for n in &net.nodes {
        n.code.start_webhooks();
    }
    let holder = |n: &Node| n.owns(&format!("singleton:{}", code_control::webhooks::LAND_FORWARDER));
    until("a node runs the forwarder", Duration::from_secs(30), || net.nodes.iter().any(holder)).await;
    let f = net.nodes.iter().position(holder).unwrap();
    // A repo whose owner (where its landings run) isn't the forwarder's node.
    let mut name = String::new();
    for i in 0..20 {
        let n = format!("r{i}");
        let id = net.repo(i % 3, &n).await;
        if net.owner(&id).is_some_and(|o| o != f) {
            name = n;
            break;
        }
    }
    assert!(!name.is_empty(), "some repo lives off the forwarder's node");
    let (s, v) = net.req(f, "POST", &format!("/v1/code/repos/acme/{name}/webhooks"), Some(json!({ "url": url, "events": ["landed"] }))).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let mut took = Vec::new();
    for i in 0..5 {
        // Spaced out so the 5 s poll can't explain them all.
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let at = Instant::now();
        let v = net.ok((f + 1 + i % 2) % 3, "POST", &format!("/v1/code/repos/acme/{name}/land"), Some(land_body(&format!("w{i}"), &format!("w{i}.txt")))).await;
        let cs = v["changeset"].as_str().unwrap().to_string();
        until("the landing is delivered", Duration::from_secs(20), || got.lock().contains_key(&cs)).await;
        took.push(got.lock()[&cs].duration_since(at));
    }
    assert_eq!(net.nodes.iter().position(holder), Some(f), "the forwarder stayed put");
    // Without the wake-up each one waits for the next 5 s poll (about 4 s here); with it, the
    // typical one takes a fraction of a second (a loaded machine may slow one or two down).
    let mut sorted = took.clone();
    sorted.sort();
    assert!(sorted[2] < Duration::from_millis(1500), "median delivery {:?}: {took:?}", sorted[2]);
    assert!(sorted[1] < Duration::from_millis(1000), "deliveries took {took:?}");
}

// ── leases and indexes ──

/// The node a repo's lease record names, as `n` reads it from the backend.
fn lease_row(n: &Node, repo_id: &str) -> Option<String> {
    n.cluster().lease_record(repo_id).unwrap().map(|(node, _)| node)
}

fn index_file(n: &Node, repo_id: &str) -> std::path::PathBuf {
    n._home.path().join("code").join("index").join(format!("{repo_id}.db"))
}

/// Search a repo through `node` until its owner has built the index.
async fn search_ready(net: &Net, node: usize) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let (s, v) = net.req(node, "GET", "/v1/code/repos/acme/api/search?q=api", None).await;
        if s == StatusCode::OK {
            return;
        }
        assert!(Instant::now() < deadline, "search never worked: {s} {v}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A file search across repos (`GET /v1/code/search?kinds=files`, roll MCP's `search`) through
/// one node finds a match in every repo, each repo's part run on its owner from the owner's own
/// index: no node builds an index for a repo it doesn't own, and nothing is skipped. With an owner
/// killed, it still answers in time and every repo is found or said to be skipped.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_file_search_runs_each_repo_on_its_owner() {
    let net = net_with("files", 3, Arc::new(|c: &mut Config| c.review.index = true)).await;
    let names = ["api", "web", "cli"];
    let mut ids = Vec::new();
    for name in names {
        let id = net.repo(0, name).await;
        let files = json!({ format!("src/{name}.rs"): { "content": format!("fn needle_in_{name}() {{}}\n") } });
        net.ok(1, "POST", &format!("/v1/code/repos/acme/{name}/land"), Some(json!({ "message": "needle", "files": files }))).await;
        ids.push(id);
    }
    let ask = "/v1/code/search?kinds=files&q=needle_in_";
    let deadline = Instant::now() + Duration::from_secs(30);
    let found = loop {
        let v = net.ok(2, "GET", ask, None).await;
        if v["skipped"].as_array().is_some_and(Vec::is_empty) && v["results"].as_array().is_some_and(|r| r.len() >= 3) {
            break v;
        }
        assert!(Instant::now() < deadline, "the indexes never answered: {v}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let mut repos: Vec<&str> = found["results"].as_array().unwrap().iter().map(|r| r["repo"].as_str().unwrap()).collect();
    repos.sort_unstable();
    repos.dedup();
    assert_eq!(repos, ["acme/api", "acme/cli", "acme/web"], "{found}");
    for id in &ids {
        let o = net.owner(id).expect("owned");
        for (i, n) in net.nodes.iter().enumerate() {
            assert_eq!(index_file(n, id).exists(), i == o, "{id}'s index on node {i} (owner {o})");
        }
    }
    // A killed owner (no goodbye): the search still answers within its budget, and every repo is
    // in the results or in `skipped`, never left out.
    let victim = net.owner(&ids[0]).unwrap();
    let via = (0..3).find(|i| *i != victim).unwrap();
    net.nodes[victim].kill();
    let started = Instant::now();
    let v = net.ok(via, "GET", ask, None).await;
    assert!(started.elapsed() < Duration::from_secs(10), "answered in {:?}", started.elapsed());
    let listed = |key: &str, repo: &str| v[key].as_array().unwrap().iter().any(|r| r["repo"] == repo);
    for name in names {
        let repo = format!("acme/{name}");
        assert!(listed("results", &repo) || listed("skipped", &repo), "{repo} left out: {v}");
    }
    assert!(v["skipped"].as_array().unwrap().iter().all(|s| ["timeout", "unavailable", "indexing"].contains(&s["why"].as_str().unwrap())), "{v}");
}

/// A node that loses a repo removes its code index; deleting a repo (through a node that
/// doesn't own it) stops its work on the owner, removes the owner's index and deletes its lease
/// row, which no node takes back.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn moving_or_deleting_a_repo_leaves_no_index_or_lease_behind() {
    let net = net_with("delete", 3, Arc::new(|c: &mut Config| c.review.index = true)).await;
    let repo_id = net.repo(0, "api").await;
    until("someone owns it", Duration::from_secs(20), || net.owner(&repo_id).is_some()).await;
    let o = net.owner(&repo_id).unwrap();
    search_ready(&net, (o + 1) % 3).await;
    assert!(index_file(&net.nodes[o], &repo_id).exists(), "the owner built the index");
    // Moving away (the owner drains): the old owner drops its copy once the repo has stayed
    // away for a while, and the new owner builds its own.
    net.nodes[o].code.drain(Duration::from_secs(30)).await;
    net.nodes[o].dead.store(true, Ordering::SeqCst);
    until("the old owner's index is gone", Duration::from_secs(30), || !index_file(&net.nodes[o], &repo_id).exists()).await;
    let first = (0..3).find(|i| *i != o).unwrap();
    search_ready(&net, first).await;
    until("someone owns it", Duration::from_secs(20), || net.owner(&repo_id).is_some()).await;
    let n = net.owner(&repo_id).unwrap();
    assert!(n != o && index_file(&net.nodes[n], &repo_id).exists());
    // Deleted through another node: the owner runs the delete.
    let other = (0..3).find(|i| *i != n && *i != o).unwrap();
    let (s, v) = net.req(other, "DELETE", "/v1/code/repos/acme/api", None).await;
    assert!(s.is_success(), "{s} {v}");
    until("the lease row is deleted", Duration::from_secs(20), || lease_row(&net.nodes[0], &repo_id).is_none()).await;
    until("nobody owns it", Duration::from_secs(10), || net.owner(&repo_id).is_none()).await;
    assert!(!index_file(&net.nodes[n], &repo_id).exists(), "the owner's index is gone");
    // Several sweeps later the row hasn't come back, and the name is free.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(lease_row(&net.nodes[0], &repo_id).is_none() && net.owner(&repo_id).is_none());
    let (s, _) = net.req(other, "GET", "/v1/code/repos/acme/api", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert!(lease_row(&net.nodes[0], &repo_id).is_none(), "a 404 takes no lease");
}

/// An owner gives up a repo it hasn't used for `repo_idle_release` once nothing is left to do
/// (an open event stream or a promised webhook event keeps it); the lease row goes, and the
/// next request takes the repo again, on any node.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn idle_repos_are_released_and_taken_again_on_demand() {
    let idle = Duration::from_millis(600);
    let net = net_with("idle", 3, Arc::new(move |c: &mut Config| c.repo_idle_release = idle)).await;
    let repo_id = net.repo(0, "api").await;
    until("someone owns it", Duration::from_secs(20), || net.owner(&repo_id).is_some()).await;
    let o = net.owner(&repo_id).unwrap();
    let p = (o + 1) % 3;
    // An open event stream is use: the repo stays.
    let mut stream = net.http.get(format!("{}/v1/code/repos/acme/api/events", net.nodes[p].url)).send().await.unwrap();
    assert_eq!(stream.status().as_u16(), 200);
    let reader = tokio::spawn(async move { while let Ok(Some(_)) = stream.chunk().await {} });
    tokio::time::sleep(idle * 3).await;
    assert_eq!(lease_row(&net.nodes[0], &repo_id), Some(net.nodes[o].id.clone()), "kept while a stream is open");
    reader.abort();
    // Work left to do keeps it too (a promised webhook event nobody delivered yet).
    let sql = net.nodes[o].code.db.sql().clone();
    sql.execute("INSERT INTO webhook_outbox (id, repo_id, kind, subject, data, created_at) VALUES ('ob_test', ?, 'change', 'x', NULL, ?)", code_sql::params![repo_id.as_str(), i64::MAX / 2])
        .unwrap();
    tokio::time::sleep(idle * 3).await;
    assert_eq!(lease_row(&net.nodes[0], &repo_id), Some(net.nodes[o].id.clone()), "kept while work is waiting");
    sql.execute("DELETE FROM webhook_outbox WHERE id = 'ob_test'", ()).unwrap();
    until("the idle repo is given up", idle * 4 + Duration::from_secs(10), || lease_row(&net.nodes[0], &repo_id).is_none()).await;
    until("nobody holds it", Duration::from_secs(10), || net.owner(&repo_id).is_none()).await;
    // Nobody takes it back on their own.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(net.owner(&repo_id).is_none() && lease_row(&net.nodes[0], &repo_id).is_none());
    // The next request does, wherever it arrives.
    net.ok(p, "POST", "/v1/code/repos/acme/api/land", Some(land_body("after idle", "i.txt"))).await;
    assert!(lease_row(&net.nodes[0], &repo_id).is_some(), "taken again");
    assert_exactly_once(&net.log(p, "api").await, &["after idle".into()]);
}

/// Indexes left on disk by an earlier process: a single node removes those of repos that no
/// longer exist; a cluster node, which starts owning nothing, removes them all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn leftover_indexes_are_removed_at_startup() {
    let env = Env::new("indexes");
    let home = tempfile::tempdir().unwrap();
    let objects = || Objects::new(&StorageConfig::Local(env.dir.path().join("objects"))).unwrap();
    let config = || {
        let mut c = Config::local(home.path().to_path_buf());
        c.review.index = true;
        c
    };
    let code = Code::open(config(), objects()).unwrap();
    code.create_owner(&code_control::Caller::Admin, "acme", code_control::model::OwnerKind::Org, None).unwrap();
    let id = code.create_repo(&code_control::Caller::Admin, &json!({ "owner": "acme", "name": "api" })).await.unwrap().id;
    let dir = home.path().join("code").join("index");
    std::fs::create_dir_all(&dir).unwrap();
    for f in [format!("{id}.db"), "repo_gone.db".into(), "repo_gone.db-wal".into()] {
        std::fs::write(dir.join(f), b"").unwrap();
    }
    drop(code);
    let code = Code::open(config(), objects()).unwrap();
    assert!(dir.join(format!("{id}.db")).exists(), "a single node keeps the index of a repo that exists");
    assert!(!dir.join("repo_gone.db").exists() && !dir.join("repo_gone.db-wal").exists(), "and drops the one of a repo that's gone");
    drop(code);
    // The same home as a cluster node: it owns nothing yet.
    let node = start_node(&env, "n-a", &|c: &mut Config| {
        c.home = home.path().to_path_buf();
        c.review.index = true;
    })
    .await;
    assert!(!dir.join(format!("{id}.db")).exists(), "a cluster node starts with no index");
    node.cluster().leave();
}

// ── GitHub ──

const GH_SECRET: &str = "github webhook secret";

/// Every node runs the GitHub App (its API unreachable: the events used here need no calls), and
/// `acme/app` is connected to GitHub's acme/app.
async fn github_net(name: &str) -> (Net, String) {
    github_net_at(name, format!("http://{}:9/api", [127, 0, 0, 1].map(|b: u8| b.to_string()).join(".")), Duration::from_secs(2)).await
}

/// [`github_net`] with GitHub's API at `api`, asked for up to `patience`.
async fn github_net_at(name: &str, api: String, patience: Duration) -> (Net, String) {
    let net = net(name, 3).await;
    let repo_id = net.repo(0, "app").await;
    let link = json!({
        "installation_id": 7, "owner": "acme", "repo": "app", "url": "https://github.com/acme/app",
        "default_branch_protected": null, "mirror": { "state": "ok", "last_push_at": null, "behind": 0, "error": null },
        "remote_head": null, "connected": true,
    });
    net.nodes[0]
        .code
        .db
        .sql()
        .execute("UPDATE repos SET source = 'github', github = ?, import = ? WHERE id = ?", code_sql::params![link.to_string(), json!({ "state": "done" }).to_string(), repo_id.as_str()])
        .unwrap();
    for n in &net.nodes {
        use rsa::pkcs1::EncodeRsaPrivateKey;
        let key = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap().to_pkcs1_pem(rsa::pkcs8::LineEnding::LF).unwrap().to_string();
        let mut config = code_github::AppConfig::new(1, key, GH_SECRET, "roll-test");
        config.api_base = api.clone();
        config.web_base = "https://github.com".into();
        let client = code_github::ClientOptions { max_retries: 0, timeout: patience, ..Default::default() };
        let mirror = code_forge::MirrorConfig { debounce: Duration::from_secs(600), max_delay: Duration::from_secs(600), ..Default::default() };
        code_control::github::enable(&n.code, config, code_control::github::Options { mirror, client, ..Default::default() }).unwrap();
        n.code.set_github_delivery_claim(Duration::from_secs(2));
    }
    (net, repo_id)
}

async fn github_hook(http: &reqwest::Client, base: &str, event: &str, delivery: &str, body: &Value) -> StatusCode {
    let body = body.to_string();
    let r = http
        .post(format!("{base}/v1/code/github/webhook"))
        .header("x-github-event", event)
        .header("x-github-delivery", delivery)
        .header("x-hub-signature-256", code_github::webhook::sign(GH_SECRET.as_bytes(), body.as_bytes()))
        .header("content-type", "application/json")
        .body(body)
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .unwrap();
    StatusCode::from_u16(r.status().as_u16()).unwrap()
}

fn issue_opened(n: u64) -> Value {
    json!({
        "action": "opened",
        "issue": { "number": n, "title": format!("Issue {n}"), "body": "b", "state": "open", "labels": [], "html_url": format!("https://github.com/acme/app/issues/{n}"), "user": { "login": "octo", "id": 9 } },
        "repository": { "id": 1, "name": "app", "full_name": "acme/app", "private": false, "default_branch": "main", "owner": { "login": "acme", "id": 1, "type": "Organization" } },
        "installation": { "id": 7 },
    })
}

/// Work items made from GitHub issue `n` (through any live node).
async fn issue_items(net: &Net, node: usize, n: u64) -> usize {
    let (s, v) = net.req(node, "GET", "/v1/code/repos/acme/app/work", None).await;
    if s != StatusCode::OK {
        return 0;
    }
    v.as_array().map_or(0, |a| a.iter().filter(|w| w["source"] == format!("github#{n}")).count())
}

/// A GitHub delivery for a repo another node owns is recorded before GitHub is answered: the
/// owner dying while it handles it (GitHub gets 202, not an error it would have to redeliver)
/// loses nothing: the node that takes the repo over handles it, once. A delivery that arrives
/// while the owner can't be reached is recorded and handled the same way, and redeliveries are
/// answered without running twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn github_deliveries_survive_their_owner_dying() {
    let (net, repo_id) = github_net("github").await;
    let o = net.owner(&repo_id).unwrap();
    let p = (o + 1) % 3;
    let q = (o + 2) % 3;
    // Through a node that doesn't own the repo, handled on the owner. (202: it took over a second, and goes on.)
    let taken = github_hook(&net.http, &net.nodes[p].url, "issues", "d-1", &issue_opened(1)).await;
    assert!(matches!(taken, StatusCode::OK | StatusCode::ACCEPTED), "{taken}");
    let deadline = Instant::now() + Duration::from_secs(30);
    while issue_items(&net, q, 1).await != 1 {
        assert!(Instant::now() < deadline, "the owner never handled it");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(github_hook(&net.http, &net.nodes[q].url, "issues", "d-1", &issue_opened(1)).await, StatusCode::OK, "a redelivery");
    // The owner gets stuck handling the next one, then dies.
    net.nodes[o].code.github_hang_deliveries(true);
    let started = net.nodes[o].code.github_deliveries_started();
    let send = {
        let (http, url) = (net.http.clone(), net.nodes[p].url.clone());
        tokio::spawn(async move { github_hook(&http, &url, "issues", "d-2", &issue_opened(2)).await })
    };
    until("the owner starts on it", Duration::from_secs(20), || net.nodes[o].code.github_deliveries_started() > started).await;
    net.nodes[o].kill();
    assert_eq!(send.await.unwrap(), StatusCode::ACCEPTED, "recorded, so GitHub is told it's taken");
    // While nobody can serve the repo (the dead owner's lease hasn't expired), another one.
    assert_eq!(github_hook(&net.http, &net.nodes[q].url, "issues", "d-3", &issue_opened(3)).await, StatusCode::ACCEPTED);
    let deadline = Instant::now() + net.env.takeover() + Duration::from_secs(30);
    loop {
        if issue_items(&net, p, 2).await == 1 && issue_items(&net, p, 3).await == 1 {
            break;
        }
        if Instant::now() >= deadline {
            let sql = net.nodes[p].code.db.sql();
            let kept: Vec<String> = sql
                .query("SELECT state, attempts, next_at FROM github_inbox ORDER BY created_at", (), |r| Ok(format!("{} tried {} times, due at {}", r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))
                .unwrap();
            panic!("the recorded deliveries were never handled: {kept:?}, now {}; the repo is with node {:?}, it was with {o}", sql.now_ms().unwrap(), net.owner(&repo_id));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let n = net.owner(&repo_id).expect("a survivor owns it");
    assert_ne!(n, o);
    // A part's row goes right after its handler is done.
    let pending = || net.nodes[n].code.db.sql().query_row("SELECT COUNT(*) FROM github_inbox", (), |r| r.get::<_, i64>(0)).unwrap();
    until("every recorded part is handled and removed", Duration::from_secs(20), || pending() == 0).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    for i in 1..=3 {
        assert_eq!(issue_items(&net, p, i).await, 1, "issue {i} became one work item");
    }
}

/// A delivery stuck on its owner doesn't hold the repo's handoff until it times out (a deploy
/// counts that as a failure and rolls back): it's dropped, and the next owner handles it, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stuck_github_delivery_gives_way_to_a_handoff() {
    let (net, repo_id) = github_net("github-handoff").await;
    let o = net.owner(&repo_id).unwrap();
    let p = (o + 1) % 3;
    net.nodes[o].code.github_hang_deliveries(true);
    let started = net.nodes[o].code.github_deliveries_started();
    let send = {
        let (http, url) = (net.http.clone(), net.nodes[p].url.clone());
        tokio::spawn(async move { github_hook(&http, &url, "issues", "h-1", &issue_opened(1)).await })
    };
    until("the owner starts on it", Duration::from_secs(20), || net.nodes[o].code.github_deliveries_started() > started).await;
    net.nodes[o].cluster().drain(Duration::from_secs(20)).await;
    assert_eq!(net.nodes[o].cluster().stats().handoff_failures, 0, "the handoff didn't time out");
    assert_eq!(send.await.unwrap(), StatusCode::ACCEPTED);
    let deadline = Instant::now() + Duration::from_secs(30);
    while issue_items(&net, p, 1).await != 1 {
        assert!(Instant::now() < deadline, "the next owner never handled it");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A delivery that never got to its owner is due at once when that one dies, also when GitHub had its answer long before: it doesn't
/// wait for the receiving node's claim to lapse.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_github_delivery_answered_before_its_owner_died_is_due_at_once() {
    let (net, repo_id) = github_net("github-late").await;
    let o = net.owner(&repo_id).unwrap();
    let p = (o + 1) % 3;
    for n in &net.nodes {
        n.code.set_github_delivery_claim(Duration::from_secs(120));
    }
    // One stuck on the owner, and the next waits behind it.
    net.nodes[o].code.github_hang_deliveries(true);
    let started = net.nodes[o].code.github_deliveries_started();
    assert_eq!(github_hook(&net.http, &net.nodes[p].url, "issues", "l-1", &issue_opened(1)).await, StatusCode::ACCEPTED);
    assert_eq!(net.nodes[o].code.github_deliveries_started(), started + 1);
    assert_eq!(github_hook(&net.http, &net.nodes[p].url, "issues", "l-2", &issue_opened(2)).await, StatusCode::ACCEPTED);
    // Nothing of the dying node may begin anything more: its tasks go on in this process.
    net.nodes[o].cluster().fault_kill();
    net.nodes[o].kill();
    let deadline = Instant::now() + net.env.takeover() + Duration::from_secs(20);
    while issue_items(&net, p, 2).await != 1 {
        assert!(Instant::now() < deadline, "the next owner didn't handle it");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Catching up with a GitHub that doesn't answer ends when the repo moves to another node: the handoff waits for it not even as long
/// as for other work that takes its time.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn catching_up_with_github_doesnt_hold_a_handoff() {
    // Takes connections and never says a word.
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}/api", silent.local_addr().unwrap());
    let (net, repo_id) = github_net_at("github-silent", api, Duration::from_secs(60)).await;
    let o = net.owner(&repo_id).unwrap();
    let (_asked, _) = tokio::time::timeout(Duration::from_secs(20), silent.accept()).await.expect("nobody asks GitHub").unwrap();
    until("the owner catches up", Duration::from_secs(20), || net.nodes[o].code.github_catching_up(&repo_id)).await;
    let cluster = net.nodes[o].cluster().clone();
    let began = Instant::now();
    cluster.drain(Duration::from_secs(20)).await;
    let took = began.elapsed();
    println!("the handoff took {took:?}, other work has {:?}", cluster.patience());
    assert_eq!(cluster.stats().handoff_failures, 0);
    assert!(!cluster.owns(&repo_id));
    assert!(took < cluster.patience(), "{took:?}");
}

// ── membership ──

/// Landings on many repos through every node never stop while a fourth node joins and the
/// others hand it its share of the repos: no request fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_joining_node_takes_repos_over_without_failing_requests() {
    let mut net = net("join", 2).await;
    let mut repos = Vec::new();
    // Enough repos that the joining node is the preferred one for at least three.
    let joining = |id: &str| roll_cluster::placement::rendezvous(id, IDS[..3].iter().copied()) == Some(IDS[2]);
    while repos.len() < 12 || repos.iter().filter(|(_, id): &&(String, String)| joining(id)).count() < 3 {
        let i = repos.len();
        repos.push((format!("r{i}"), net.repo(i % 2, &format!("r{i}")).await));
    }
    let urls = Arc::new(Mutex::new(net.nodes.iter().map(|n| n.url.clone()).collect::<Vec<_>>()));
    let acked: Arc<Mutex<BTreeMap<String, Vec<String>>>> = Arc::default();
    let failures: Arc<Mutex<Vec<String>>> = Arc::default();
    let stop = Arc::new(AtomicBool::new(false));
    let mut workers = Vec::new();
    for w in 0..6usize {
        let (http, urls, acked, failures, stop) = (net.http.clone(), urls.clone(), acked.clone(), failures.clone(), stop.clone());
        let names: Vec<String> = repos.iter().map(|(n, _)| n.clone()).collect();
        workers.push(tokio::spawn(async move {
            let mut i = 0usize;
            while !stop.load(Ordering::SeqCst) {
                let repo = &names[(w + i) % names.len()];
                let url = {
                    let u = urls.lock();
                    u[(w + i) % u.len()].clone()
                };
                let m = format!("w{w} {i}");
                let (s, v) = req(&http, &url, "POST", &format!("/v1/code/repos/acme/{repo}/land"), Some(land_body(&m, &format!("w{w}-{i}.txt")))).await;
                if s == StatusCode::OK {
                    acked.lock().entry(repo.clone()).or_default().push(m);
                } else {
                    failures.lock().push(format!("{repo} via {url}: {s} {v}"));
                }
                let (s, v) = req(&http, &url, "GET", &format!("/v1/code/repos/acme/{repo}/tree/main/"), None).await;
                if s != StatusCode::OK {
                    failures.lock().push(format!("read {repo} via {url}: {s} {v}"));
                }
                i += 1;
            }
        }));
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    net.add_node().await;
    urls.lock().push(net.nodes[2].url.clone());
    until("the new node owns some repos", Duration::from_secs(30), || repos.iter().any(|(_, id)| net.nodes[2].owns(id))).await;
    // Rebalancing moves every repo to its preferred node while the load goes on.
    until("every repo is on its preferred node", Duration::from_secs(30), || {
        repos.iter().all(|(_, id)| {
            let want = roll_cluster::placement::rendezvous(id, IDS[..3].iter().copied()).unwrap();
            net.nodes.iter().any(|n| n.id == want && n.owns(id))
        })
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1000)).await;
    stop.store(true, Ordering::SeqCst);
    for w in workers {
        w.await.unwrap();
    }
    let failures = failures.lock().clone();
    assert!(failures.is_empty(), "{} requests failed: {failures:#?}", failures.len());
    let acked = acked.lock().clone();
    for (name, _) in &repos {
        let log = net.log(2, name).await;
        assert_exactly_once(&log, acked.get(name).map(|v| v.as_slice()).unwrap_or_default());
    }
}

/// Draining a node (what SIGTERM does) moves every repo it owns to the others before it leaves,
/// while requests through the other nodes keep succeeding; its health check fails meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn draining_moves_every_repo_off_a_node_before_it_leaves() {
    let net = net("drain", 3).await;
    let mut repos = Vec::new();
    for i in 0..9 {
        repos.push((format!("r{i}"), net.repo(i % 3, &format!("r{i}")).await));
    }
    let owned = |n: usize| repos.iter().filter(|(_, id)| net.nodes[n].owns(id)).count();
    let d = (0..3).max_by_key(|n| owned(*n)).unwrap();
    assert!(owned(d) > 0);
    let others: Vec<usize> = (0..3).filter(|i| *i != d).collect();
    let stop = Arc::new(AtomicBool::new(false));
    let failures: Arc<Mutex<Vec<String>>> = Arc::default();
    let acked: Arc<Mutex<BTreeMap<String, Vec<String>>>> = Arc::default();
    let mut workers = Vec::new();
    for w in 0..4usize {
        let (http, url) = (net.http.clone(), net.nodes[others[w % 2]].url.clone());
        let (stop, failures, acked) = (stop.clone(), failures.clone(), acked.clone());
        let names: Vec<String> = repos.iter().map(|(n, _)| n.clone()).collect();
        workers.push(tokio::spawn(async move {
            let mut i = 0usize;
            while !stop.load(Ordering::SeqCst) {
                let repo = &names[(w + i) % names.len()];
                let m = format!("w{w} {i}");
                let (s, v) = req(&http, &url, "POST", &format!("/v1/code/repos/acme/{repo}/land"), Some(land_body(&m, &format!("w{w}-{i}.txt")))).await;
                if s == StatusCode::OK {
                    acked.lock().entry(repo.clone()).or_default().push(m);
                } else {
                    failures.lock().push(format!("{repo}: {s} {v}"));
                }
                i += 1;
            }
        }));
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let drained = net.nodes[d].code.clone();
    let health = tokio::spawn({
        let (http, url) = (net.http.clone(), net.nodes[d].url.clone());
        async move {
            // While it drains the node says it's unavailable, so a load balancer moves on.
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let (s, v) = req(&http, &url, "GET", "/v1/code/health", None).await;
                if s == StatusCode::SERVICE_UNAVAILABLE {
                    return v;
                }
                assert!(Instant::now() < deadline, "health stayed {s}: {v}");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    });
    drained.drain(Duration::from_secs(30)).await;
    let h = health.await.unwrap();
    assert_eq!(h["cluster"]["draining"], true, "{h}");
    assert!(drained.cluster().unwrap().owned().is_empty(), "nothing is left on the drained node");
    until("the others see it gone", Duration::from_secs(10), || others.iter().all(|o| net.nodes[*o].cluster().nodes().len() == 2)).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    stop.store(true, Ordering::SeqCst);
    for w in workers {
        w.await.unwrap();
    }
    let failures = failures.lock().clone();
    assert!(failures.is_empty(), "{failures:#?}");
    for (name, id) in &repos {
        assert!(others.iter().any(|o| net.nodes[*o].owns(id)), "{name} has an owner among the others");
        assert!(!net.nodes[d].cluster().owns(id));
        let log = net.log(others[0], name).await;
        assert_exactly_once(&log, acked.lock().get(name).map(|v| v.as_slice()).unwrap_or_default());
    }
}

/// An event stream holds its repo's guard; when the repo starts moving the stream ends (its
/// client reconnects and reaches the new owner), and the move doesn't wait for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_event_stream_ends_when_its_repo_moves() {
    let net = net("stream", 3).await;
    let repo_id = net.repo(0, "api").await;
    let o = net.owner(&repo_id).unwrap();
    let p = (o + 1) % 3;
    let mut stream = net.http.get(format!("{}/v1/code/repos/acme/api/events", net.nodes[p].url)).send().await.unwrap();
    if stream.status().as_u16() != 200 {
        let s = stream.status();
        panic!("{s}: {}", stream.text().await.unwrap_or_default());
    }
    let ended = tokio::spawn(async move {
        loop {
            match stream.chunk().await {
                Ok(Some(_)) => continue,
                _ => return Instant::now(),
            }
        }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    let t = Instant::now();
    assert!(net.nodes[o].cluster().handoff(&repo_id));
    let at = tokio::time::timeout(Duration::from_secs(10), ended).await.expect("the stream ended").unwrap();
    assert!(at.duration_since(t) < Duration::from_secs(2), "ended {:?} after the handoff started", at.duration_since(t));
    // The repo is served again (by its preferred node), and a new stream works.
    net.ok(p, "POST", "/v1/code/repos/acme/api/land", Some(land_body("after the move", "m.txt"))).await;
    let s = net.http.get(format!("{}/v1/code/repos/acme/api/events", net.nodes[p].url)).send().await.unwrap();
    assert_eq!(s.status().as_u16(), 200);
}

/// `GET /v1/code/health` on every node: 200 with the node's id while it holds its leases; 503
/// once it can't reach the cluster backend long enough to trust them, and 200 again after.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn health_follows_each_node() {
    let net = net("health", 3).await;
    for (i, n) in net.nodes.iter().enumerate() {
        // Under load a heartbeat can come late enough for a peer to drop out of the view for a
        // moment: each node's view comes back to all three.
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let (s, v) = net.req(i, "GET", "/v1/code/health", None).await;
            assert_eq!(s, StatusCode::OK, "{v}");
            assert_eq!((v["status"].as_str(), v["database"].as_bool(), v["cluster"]["node"].as_str()), (Some("ok"), Some(true), Some(n.id.as_str())));
            if v["cluster"]["nodes"] == 3 {
                break;
            }
            assert!(Instant::now() < deadline, "{} never saw all three nodes: {v}", n.id);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    net.nodes[1].cluster().fault_db(true);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let (s, v) = net.req(1, "GET", "/v1/code/health", None).await;
        if s == StatusCode::SERVICE_UNAVAILABLE {
            assert_eq!(v["cluster"]["healthy"], false, "{v}");
            break;
        }
        assert!(Instant::now() < deadline, "still {s}: {v}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    net.nodes[1].cluster().fault_db(false);
    let deadline = Instant::now() + Duration::from_secs(10);
    while net.req(1, "GET", "/v1/code/health", None).await.0 != StatusCode::OK {
        assert!(Instant::now() < deadline, "never healthy again");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// A daemon's link through `base`: hello, then the welcome's `resume_from`. `None` while the
/// owner's agents are between nodes (the upgrade answers 503) or the link closes at once.
async fn agent_link(base: &str, bearer: &str) -> Option<(Ws, u64)> {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
    let mut req = format!("{}/v1/code/agents/connect", base.replace("http://", "ws://")).into_client_request().unwrap();
    req.headers_mut().insert("authorization", format!("Bearer {bearer}").parse().unwrap());
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.ok()?;
    let hello = agent_proto::DaemonFrame::Hello {
        protocol: agent_proto::PROTOCOL,
        info: agent_proto::MachineInfo { hostname: "box".into(), os: "linux".into(), arch: "x86_64".into(), version: "0".into(), home: "/".into(), file_attachments: false, providers: vec![], settings: None, seal_key: None, pool: None, features: agent_proto::feature::all() },
    };
    ws.send(Message::text(serde_json::to_string(&hello).unwrap())).await.ok()?;
    match ws.next().await? {
        Ok(Message::Text(t)) => match serde_json::from_str(t.as_str()).ok()? {
            agent_proto::RelayFrame::Welcome { resume_from, .. } => Some((ws, resume_from)),
            _ => None,
        },
        _ => None,
    }
}

/// The next frame of a link that isn't a ping: a relay frame, or the close code.
async fn agent_recv(ws: &mut Ws) -> Result<agent_proto::RelayFrame, Option<u16>> {
    use futures::StreamExt;
    use tokio_tungstenite::tungstenite::Message;
    loop {
        match tokio::time::timeout(Duration::from_secs(20), ws.next()).await.expect("a frame within 20 s") {
            Some(Ok(Message::Text(t))) => match serde_json::from_str(t.as_str()).unwrap() {
                agent_proto::RelayFrame::Ping => continue,
                f => return Ok(f),
            },
            Some(Ok(Message::Close(c))) => return Err(c.map(|c| u16::from(c.code))),
            Some(Ok(_)) => continue,
            _ => return Err(None),
        }
    }
}

/// An owner's agents run on the node holding `agents:<owner id>` (docs/code/cluster.md): a
/// machine's link through any node lands there, commands and event streams through every other
/// node reach it, and when the lease moves the link is told to reconnect (1012) and lands on the
/// new holder, resuming where the mirror is.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_owners_agents_follow_their_lease() {
    use futures::SinkExt;
    use tokio_tungstenite::tungstenite::Message;
    let net = net("agents", 3).await;
    net.ok(0, "POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" }))).await;
    let m = net.ok(1, "POST", "/v1/code/agents/acme/machines", Some(json!({ "name": "box" }))).await;
    let (mid, minted) = (m["machine"]["id"].as_str().unwrap().to_string(), m["token"].as_str().unwrap().to_string());
    let key = format!("agents:{}", net.nodes[0].code.owner_or_404("acme").unwrap().id);
    let o = net.owner(&key).expect("adding the machine took the lease");
    let (p, q) = ((o + 1) % 3, (o + 2) % 3);

    let (mut ws, from) = agent_link(&net.nodes[p].url, &minted).await.expect("connected through another node");
    assert_eq!(from, 0);
    until("the link is on the holder", Duration::from_secs(10), || net.nodes[o].code.agents.online(&mid)).await;
    assert!(!net.nodes[p].code.agents.online(&mid) && !net.nodes[q].code.agents.online(&mid));

    let mut events = net.http.get(format!("{}/v1/code/agents/acme/events", net.nodes[q].url)).send().await.unwrap();
    assert_eq!(events.status().as_u16(), 200);
    let project = json!({ "kind": "project", "id": "prj_1", "name": "x", "path": "/x", "created_at": 1, "updated_at": 1 });
    let batch = json!({ "type": "entities", "items": [{ "seq": 1, "entity": project }] });
    ws.send(Message::text(batch.to_string())).await.unwrap();
    assert_eq!(agent_recv(&mut ws).await, Ok(agent_proto::RelayFrame::Ack { seq: 1 }));
    let mut seen = String::new();
    while !seen.contains("prj_1") {
        let chunk = tokio::time::timeout(Duration::from_secs(10), events.chunk()).await.expect("an event").unwrap().expect("open");
        seen.push_str(&String::from_utf8_lossy(&chunk));
    }

    // A command through the third node reaches the daemon and its reply comes back.
    let cmd = json!({ "id": "c1", "command": { "type": "provider.refresh" } });
    let (http, url, path) = (net.http.clone(), net.nodes[q].url.clone(), format!("/v1/code/agents/acme/machines/{mid}/commands"));
    let sent = tokio::spawn(async move { req(&http, &url, "POST", &path, Some(cmd)).await });
    match agent_recv(&mut ws).await {
        Ok(agent_proto::RelayFrame::Command { id, .. }) => {
            let reply = agent_proto::DaemonFrame::Reply { id, result: agent_proto::Reply::Ok };
            ws.send(Message::text(serde_json::to_string(&reply).unwrap())).await.unwrap();
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(sent.await.unwrap(), (StatusCode::OK, json!({ "type": "ok" })));

    // The lease moves: the link is told to reconnect, and comes back on whoever holds it next.
    assert!(net.nodes[o].cluster().handoff(&key));
    assert_eq!(agent_recv(&mut ws).await, Err(Some(1012)));
    let deadline = Instant::now() + Duration::from_secs(30);
    let (_ws, from) = loop {
        if let Some(l) = agent_link(&net.nodes[p].url, &minted).await {
            break l;
        }
        assert!(Instant::now() < deadline, "never reconnected");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(from, 1, "resumes after what the mirror holds");
    let n = net.owner(&key).expect("someone holds it again");
    assert!(net.nodes[n].code.agents.online(&mid));
    let (_, list) = net.req(q, "GET", "/v1/code/agents/acme/machines", None).await;
    assert_eq!(list[0]["online"], true, "{list}");
}

/// A command its machine hasn't answered (a busy sandbox takes up to 30 s) doesn't hold a handoff:
/// the lease moves, the owner's other requests go on, and the new holder sends the command again
/// with the same id once the machine is back; whoever sent it gets that answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_command_waiting_for_its_machine_moves_with_the_lease() {
    use futures::SinkExt;
    use tokio_tungstenite::tungstenite::Message;
    // The answer is held back for longer than a handoff ever waits.
    let net = net("agents-wait", 3).await;
    net.ok(0, "POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" }))).await;
    let m = net.ok(1, "POST", "/v1/code/agents/acme/machines", Some(json!({ "name": "box" }))).await;
    let (mid, minted) = (m["machine"]["id"].as_str().unwrap().to_string(), m["token"].as_str().unwrap().to_string());
    let key = format!("agents:{}", net.nodes[0].code.owner_or_404("acme").unwrap().id);
    let o = net.owner(&key).expect("adding the machine took the lease");
    let q = (o + 1) % 3;
    let (mut ws, _) = agent_link(&net.nodes[q].url, &minted).await.expect("linked");
    until("the link is on the holder", Duration::from_secs(10), || net.nodes[o].code.agents.online(&mid)).await;

    let cmd = json!({ "id": "c1", "command": { "type": "provider.refresh" } });
    let (http, url, path) = (net.http.clone(), net.nodes[q].url.clone(), format!("/v1/code/agents/acme/machines/{mid}/commands"));
    let sent = tokio::spawn(async move { req(&http, &url, "POST", &path, Some(cmd)).await });
    assert!(matches!(agent_recv(&mut ws).await, Ok(agent_proto::RelayFrame::Command { ref id, .. }) if id == "c1"));

    // Longer than a request nobody can serve is tried for: that starts when the lease moves.
    tokio::time::sleep(Duration::from_secs(4)).await;
    let failed = net.nodes[o].cluster().stats().handoff_failures;
    assert!(net.nodes[o].cluster().handoff(&key));
    assert_eq!(agent_recv(&mut ws).await, Err(Some(1012)), "the lease moved");
    assert_eq!(net.nodes[o].cluster().stats().handoff_failures, failed, "it didn't wait for the machine");
    assert_eq!(net.req(q, "GET", "/v1/code/agents/acme/machines", None).await.0, StatusCode::OK);
    assert!(!sent.is_finished(), "the command still waits for its machine");

    let deadline = Instant::now() + Duration::from_secs(30);
    let (mut ws, _) = loop {
        if let Some(l) = agent_link(&net.nodes[q].url, &minted).await {
            break l;
        }
        assert!(Instant::now() < deadline, "never reconnected");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    match agent_recv(&mut ws).await {
        Ok(agent_proto::RelayFrame::Command { id, .. }) => {
            assert_eq!(id, "c1", "the same id: a daemon runs it once");
            let reply = agent_proto::DaemonFrame::Reply { id, result: agent_proto::Reply::Ok };
            ws.send(Message::text(serde_json::to_string(&reply).unwrap())).await.unwrap();
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(sent.await.unwrap(), (StatusCode::OK, json!({ "type": "ok" })));
}

/// A machine's command that the node it reached has no room to keep can't be sent again: the owner doesn't give it back in a handoff,
/// but waits for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_command_without_room_stays_where_it_is() {
    use futures::SinkExt;
    use tokio_tungstenite::tungstenite::Message;
    let set = |c: &mut Config| {
        let c = c.cluster.as_mut().unwrap();
        (c.keep, c.handoff_timeout) = (0, Duration::from_secs(20));
    };
    let net = net_with("agents-room", 2, Arc::new(set)).await;
    net.ok(0, "POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" }))).await;
    let m = net.ok(0, "POST", "/v1/code/agents/acme/machines", Some(json!({ "name": "box" }))).await;
    let (mid, minted) = (m["machine"]["id"].as_str().unwrap().to_string(), m["token"].as_str().unwrap().to_string());
    let key = format!("agents:{}", net.nodes[0].code.owner_or_404("acme").unwrap().id);
    let o = net.owner(&key).expect("adding the machine took the lease");
    let (mut ws, _) = agent_link(&net.nodes[o].url, &minted).await.expect("linked");
    let cmd = json!({ "id": "c1", "command": { "type": "provider.refresh" } });
    let (http, url, path) = (net.http.clone(), net.nodes[1 - o].url.clone(), format!("/v1/code/agents/acme/machines/{mid}/commands"));
    let sent = tokio::spawn(async move { req(&http, &url, "POST", &path, Some(cmd)).await });
    let Ok(agent_proto::RelayFrame::Command { id, .. }) = agent_recv(&mut ws).await else { panic!("no command") };

    assert!(net.nodes[o].cluster().handoff(&key));
    // Longer than the owner waits for one that can be sent again.
    tokio::time::sleep(net.nodes[o].cluster().config().handoff_timeout / 15 + Duration::from_secs(2)).await;
    assert!(!sent.is_finished(), "it was given back, and may have run");
    let reply = agent_proto::DaemonFrame::Reply { id, result: agent_proto::Reply::Ok };
    ws.send(Message::text(serde_json::to_string(&reply).unwrap())).await.unwrap();
    assert_eq!(sent.await.unwrap(), (StatusCode::OK, json!({ "type": "ok" })));
}

/// Ana runs acme, for every node.
struct RunsAcme(String, String);

impl code_control::OrgReach for RunsAcme {
    fn orgs(&self, _: &str) -> Result<code_control::Orgs, String> {
        Ok(code_control::Orgs::default())
    }
    fn orgs_of_owner(&self, owner: &str) -> Result<code_control::Orgs, String> {
        let access = code_control::OrgAccess { repos: Some(code_control::RepoPermission::Admin), manages: true };
        Ok(code_control::Orgs(Arc::new((owner == self.0).then(|| (self.1.clone(), access)).into_iter().collect())))
    }
}

/// A person's gateway used in an org they run, with the two linked to different nodes: the org's
/// node has the person's machine make the key through the node that machine is linked to, and turning
/// it on or off reaches the org's machines the same way.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_shared_gateways_key_is_made_across_nodes() {
    use agent_proto::{Command, DaemonFrame, GatewayClient, IssuedClient, RelayFrame, Reply, SealedSecret};
    use futures::SinkExt;
    use tokio_tungstenite::tungstenite::Message;
    let net = net_with("gateway-share", 2, Arc::new(|c: &mut Config| c.gateway_public_url = Some("http://gateway.localhost".into()))).await;
    let lease = |id: &str| format!("agents:{id}");
    let on = |id: &str| net.nodes[0].cluster().preferred(&lease(id)).expect("a node for it").id;
    net.ok(0, "POST", "/v1/code/owners", Some(json!({ "name": "ana", "kind": "user" }))).await;
    let ana = net.nodes[0].code.owner_or_404("ana").unwrap().id;
    // An id decides its node: an org whose machines link to the other one.
    let mut found = None;
    for i in 0..40 {
        let name = format!("acme-{i}");
        net.ok(0, "POST", "/v1/code/owners", Some(json!({ "name": name, "kind": "org" }))).await;
        let id = net.nodes[0].code.owner_or_404(&name).unwrap().id;
        if on(&id) != on(&ana) {
            found = Some((name, id));
            break;
        }
    }
    let (acme, acme_id) = found.expect("an org on the other node");
    for n in &net.nodes {
        n.code.set_org_reach(Arc::new(RunsAcme(ana.clone(), acme_id.clone())));
    }
    // Ana's machines on one node, acme's on the other.
    let mut made = BTreeMap::new();
    for (at, name) in [(0, "ana"), (1, acme.as_str())] {
        let m = net.ok(at, "POST", &format!("/v1/code/agents/{name}/machines"), Some(json!({ "name": format!("{name}-box") }))).await;
        made.insert(name, (m["machine"]["id"].as_str().unwrap().to_string(), m["token"].as_str().unwrap().to_string()));
    }
    until("each is on its own node", Duration::from_secs(20), || {
        let (a, b) = (net.owner(&lease(&ana)), net.owner(&lease(&acme_id)));
        a.is_some() && b.is_some() && a != b
    })
    .await;
    let sandbox = made[acme.as_str()].0.clone();
    let db = net.nodes[0].code.db.sql();
    db.execute("UPDATE agent_machines SET sandbox = ? WHERE id = ?", code_sql::params![json!({ "size": "small", "status": "running" }).to_string(), sandbox]).unwrap();
    let said = |seal: &str| {
        let claude = agent_proto::ProviderInfo { installed: true, ..agent_proto::ProviderInfo::new(agent_proto::ProviderId::claude(), "Claude Code".into(), Default::default()) };
        agent_proto::MachineInfo { hostname: "box".into(), os: "linux".into(), arch: "x86_64".into(), version: "0".into(), home: "/".into(), file_attachments: false, providers: vec![claude], settings: None, seal_key: Some(seal.repeat(43)), pool: None, features: agent_proto::feature::all() }
    };
    let hello = |seal: &str| Message::text(serde_json::to_string(&DaemonFrame::Hello { protocol: agent_proto::PROTOCOL, info: said(seal) }).unwrap());
    let (mut host, _) = agent_link(&net.nodes[0].url, &made["ana"].1).await.expect("linked");
    let (mut member, _) = agent_link(&net.nodes[0].url, &made[acme.as_str()].1).await.expect("linked");
    host.send(hello("H")).await.unwrap();
    member.send(hello("M")).await.unwrap();
    until("the sandbox said its seal key", Duration::from_secs(10), || {
        code_control::agents::store::machine(net.nodes[0].code.db.sql(), &sandbox).unwrap().unwrap().info.is_some_and(|i| i.seal_key.is_some())
    })
    .await;

    async fn next(ws: &mut Ws) -> (String, Command) {
        loop {
            match agent_recv(ws).await {
                Ok(RelayFrame::Command { id, command, .. }) => return (id, *command),
                Ok(_) => {}
                Err(e) => panic!("the link closed: {e:?}"),
            }
        }
    }
    let answer = |id: String, result: Reply| Message::text(serde_json::to_string(&DaemonFrame::Reply { id, result }).unwrap());
    net.ok(0, "PUT", "/v1/code/agents/ana/gateway", Some(json!({ "host": made["ana"].0, "acknowledged_at": 1 }))).await;
    net.ok(0, "PUT", &format!("/v1/code/agents/ana/gateway/shares/{acme}"), Some(json!({}))).await;
    let (id, c) = next(&mut host).await;
    assert!(matches!(&c, Command::GatewayClientIssue { seal_key, .. } if *seal_key == "M".repeat(43)), "{c:?}");
    let sealed = SealedSecret { v: 1, epk: "E".repeat(43), nonce: "N".repeat(16), ct: "C".repeat(48) };
    let client = GatewayClient { id: "gwc_1".into(), name: "acme-box".into(), ..Default::default() };
    host.send(answer(id, Reply::GatewayClient(IssuedClient { client, sealed, key_hash: Some("a".repeat(64)) }))).await.unwrap();
    let (id, c) = next(&mut member).await;
    assert!(matches!(&c, Command::EndpointSet { endpoint, .. } if endpoint.base_url.starts_with("http://ana-")), "{c:?}");
    member.send(answer(id, Reply::Ok)).await.unwrap();

    let pending = || net.nodes[0].code.db.sql().query_row("SELECT count(*) FROM agent_gateway_keys WHERE revoke_pending = 1", code_sql::params![], |r| r.get::<_, i64>(0)).unwrap();
    let gone = net.req(1, "DELETE", &format!("/v1/code/agents/ana/gateway/shares/{acme}"), None).await;
    assert_eq!(gone.0, StatusCode::NO_CONTENT, "{gone:?}");
    let (id, c) = next(&mut host).await;
    assert!(matches!(&c, Command::GatewayClientRevoke { client } if client == "gwc_1"), "{c:?}");
    host.send(answer(id, Reply::Ok)).await.unwrap();
    let (id, c) = next(&mut member).await;
    assert!(matches!(&c, Command::EndpointRemove { .. }), "{c:?}");
    member.send(answer(id, Reply::Ok)).await.unwrap();

    until("the host revoked its key", Duration::from_secs(10), || pending() == 0).await;

    // Handed to acme: its machine takes it in from the other node.
    let base = json!({ "worktree_dir": "/w", "branch_prefix": "roll", "pull_every": 60, "max_depth": 3, "max_children": 6 });
    let settings: agent_proto::MachineConfig = serde_json::from_value(json!({ "set": {}, "base": base, "providers": [], "config_path": "/c.toml", "gateway": { "settings": { "enabled": true }, "run": { "state": "stopped" } } })).unwrap();
    let info = agent_proto::MachineInfo { settings: Some(Box::new(settings)), ..said("H") };
    host.send(Message::text(serde_json::to_string(&DaemonFrame::Hello { protocol: agent_proto::PROTOCOL, info }).unwrap())).await.unwrap();
    until("the host said it runs the gateway", Duration::from_secs(10), || {
        code_control::agents::store::machine(net.nodes[0].code.db.sql(), &made["ana"].0).unwrap().unwrap().info.is_some_and(|i| i.settings.is_some())
    })
    .await;
    let moved = net.req(0, "POST", "/v1/code/agents/ana/gateway/move", Some(json!({ "to": sandbox, "org": acme })));
    let machines = async {
        let (id, c) = next(&mut host).await;
        assert!(matches!(&c, Command::GatewayExport { seal_key, .. } if *seal_key == "M".repeat(43)), "{c:?}");
        let sealed = SealedSecret { v: 1, epk: "E".repeat(43), nonce: "N".repeat(16), ct: "C".repeat(48) };
        host.send(answer(id, Reply::GatewayExported { sealed })).await.unwrap();
        let (id, c) = next(&mut member).await;
        assert!(matches!(&c, Command::GatewayImport { .. }), "{c:?}");
        member.send(answer(id, Reply::GatewayImported(agent_proto::GatewayImported { accounts: 1, keys: 0, left: vec![] }))).await.unwrap();
        let (id, c) = next(&mut host).await;
        assert!(matches!(&c, Command::GatewayRemove {}), "{c:?}");
        host.send(answer(id, Reply::Ok)).await.unwrap();
    };
    let ((s, v), ()) = tokio::join!(moved, machines);
    assert_eq!((s, v["plan"]["host"].as_str()), (StatusCode::OK, Some(sandbox.as_str())), "{v}");
}

/// A call to a model through the gateway's public address may wait minutes for its answer. It
/// doesn't hold a handoff: it's told to try again, and the owner's other requests go on. Two such
/// calls held one for 30 s each and undid a deploy (2026-12-27).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_call_waiting_for_its_model_doesnt_hold_a_handoff() {
    use agent_proto::TunnelFrame;
    use futures::{SinkExt, StreamExt};
    use roll_crypto::sha2::{Digest, Sha256};
    use tokio_tungstenite::tungstenite::Message;
    let net = net_with("gateway-wait", 2, Arc::new(|c: &mut Config| c.gateway_public_url = Some("http://gateway.localhost".into()))).await;
    net.ok(0, "POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" }))).await;
    let m = net.ok(0, "POST", "/v1/code/agents/acme/machines", Some(json!({ "name": "studio" }))).await;
    let (mid, minted) = (m["machine"]["id"].as_str().unwrap().to_string(), m["token"].as_str().unwrap().to_string());
    let owner = net.nodes[0].code.owner_or_404("acme").unwrap().id;
    let lease = format!("agents:{owner}");
    let o = net.owner(&lease).expect("adding the machine took the lease");
    let (mut ws, _) = agent_link(&net.nodes[o].url, &minted).await.expect("linked");

    let key = roll_auth::credentials::new_secret("rgk_");
    let plan = json!({ "host": mid, "urls": [], "public": { "on": true, "slug": "acme-abcd" } });
    let db = net.nodes[o].code.db.sql();
    db.execute("INSERT INTO agent_gateway_plans (owner_id, json, updated_at) VALUES (?, ?, 1)", code_sql::params![owner, plan.to_string()]).unwrap();
    db.execute("INSERT INTO agent_gateway_slugs (slug, owner_id, created_at) VALUES ('acme-abcd', ?, 1)", code_sql::params![owner]).unwrap();
    db.execute(
        "INSERT INTO agent_gateway_keys (key_hash, owner_id, client_id, name, public, created_at) VALUES (?, ?, 'gwc_1', 'laptop', 1, 1)",
        code_sql::params![hex::encode(Sha256::digest(key.as_bytes())), owner],
    )
    .unwrap();
    let ask = net.http.post(format!("{}/v1/messages", net.nodes[o].url)).header("host", "acme-abcd.gateway.localhost").bearer_auth(&key).body("{}");
    let asked = tokio::spawn(async move { ask.send().await.unwrap().status() });
    // The gateway takes the call, and its model thinks.
    loop {
        match tokio::time::timeout(Duration::from_secs(10), ws.next()).await.expect("the call reaches the gateway") {
            Some(Ok(Message::Binary(b))) => match TunnelFrame::decode(&b).unwrap() {
                TunnelFrame::Open { stream, .. } => ws.send(Message::binary(TunnelFrame::Opened { stream }.encode())).await.unwrap(),
                TunnelFrame::Data { .. } => break,
                _ => {}
            },
            Some(Ok(_)) => {}
            other => panic!("{other:?}"),
        }
    }

    let failed = net.nodes[o].cluster().stats().handoff_failures;
    assert!(net.nodes[o].cluster().handoff(&lease));
    // Cut either way: at once, or with the lease once the handoff gave up on it and counted that.
    assert_eq!(asked.await.unwrap(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(net.nodes[o].cluster().stats().handoff_failures, failed, "it didn't wait for the model");
    assert_eq!(net.req(1 - o, "GET", "/v1/code/agents/acme/machines", None).await.0, StatusCode::OK);
}

/// A sandbox whose backend is slow to make it, or to say how it is, holds no handoff. And it's made once: the next holder leaves it to
/// the call that is under way, which goes on without the lease, and finds it then.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_slow_sandbox_holds_no_handoff_and_is_made_once() {
    use axum::Json;
    use axum::extract::{Path, Query};
    use axum::routing::get;
    use code_control::agents::sandbox::machines::MachinesConfig;
    use code_control::agents::sandbox::{BackendConfig, SandboxConfig};
    // Longer than a handoff waits (1.5 s, 3 s on Postgres).
    const SLOW: Duration = Duration::from_secs(6);
    let machines: Arc<Mutex<BTreeMap<String, Value>>> = Arc::default();
    let (asked, looks, slow): (Arc<AtomicUsize>, Arc<AtomicUsize>, Arc<AtomicBool>) = Default::default();
    let (listed, made, one) = (machines.clone(), machines.clone(), machines.clone());
    let (asks, looked, slowly) = (asked.clone(), looks.clone(), slow.clone());
    let service = axum::Router::new()
        .route(
            "/v1/machines",
            get(move |Query(q): Query<HashMap<String, String>>| async move {
                let of = |m: &&Value| q.get("metadata.roll_sandbox").is_none_or(|s| m["metadata"]["roll_sandbox"] == s.as_str());
                Json(json!({ "machines": listed.lock().values().filter(of).cloned().collect::<Vec<_>>() }))
            })
            .post(move |Json(b): Json<Value>| async move {
                let id = format!("m_{}", asks.fetch_add(1, Ordering::SeqCst));
                tokio::time::sleep(SLOW).await;
                let m = json!({
                    "id": id, "state": "running", "desired": "running", "tier": b["tier"], "image": b["image"], "size": b["size"],
                    "metadata": b["metadata"], "account": b["account"], "disk_max_gb": 64, "error": null,
                });
                made.lock().insert(id, m.clone());
                (StatusCode::CREATED, Json(m))
            }),
        )
        .route(
            "/v1/machines/{id}",
            get(move |Path(id): Path<String>| async move {
                if slowly.load(Ordering::SeqCst) {
                    looked.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(SLOW).await;
                }
                Json(one.lock()[&id].clone())
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
    let image = format!("ghcr.io/roll-sh/agent@sha256:{}", "a".repeat(64));
    let config = move |c: &mut Config| {
        let mut m = MachinesConfig::new("mk_test".into(), image.clone()).unwrap();
        m.url = url.clone();
        c.review.secret_key = Some("0123456789abcdef0123456789abcdef".into());
        c.sandboxes = SandboxConfig { backend: Some(BackendConfig::Machines(m)), reconcile_every: Duration::from_millis(50), ..Default::default() };
    };
    let net = net_with("sandbox-slow", 2, Arc::new(config)).await;
    net.ok(0, "POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" }))).await;
    net.ok(0, "POST", "/v1/code/agents/acme/sandboxes", Some(json!({ "name": "box" }))).await;
    let key = format!("agents:{}", net.nodes[0].code.owner_or_404("acme").unwrap().id);
    let moves = async |why: &str| {
        let o = net.owner(&key).expect("someone holds it");
        let (holder, before) = (net.nodes[o].cluster(), net.nodes[o].cluster().stats());
        assert!(holder.handoff(&key));
        until("the lease was handed off", Duration::from_secs(10), || holder.stats().handoffs > before.handoffs).await;
        assert_eq!(holder.stats().handoff_failures, before.handoff_failures, "{why}");
    };
    until("it's being made", Duration::from_secs(10), || asked.load(Ordering::SeqCst) > 0).await;
    moves("it didn't wait until it was made").await;
    assert!(machines.lock().is_empty(), "it isn't made yet");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let v = net.ok(0, "GET", "/v1/code/agents/acme/sandboxes", None).await;
        if v["sandboxes"][0]["status"] == "running" {
            break;
        }
        assert!(Instant::now() < deadline, "never there: {v}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!((asked.load(Ordering::SeqCst), machines.lock().len()), (1, 1), "made once");

    slow.store(true, Ordering::SeqCst);
    until("a slow look began", Duration::from_secs(10), || looks.load(Ordering::SeqCst) > 0).await;
    moves("it didn't wait for the look").await;
}

/// A round of looks at an owner's sandboxes doesn't hold a handoff: it ends after the look it's
/// in, however long the rest would take (a machines service that's slow, or refuses), and the next
/// holder goes round them all.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_round_of_sandbox_looks_ends_when_the_lease_moves() {
    use axum::Json;
    use axum::extract::{Path, Query};
    use axum::routing::get;
    use code_control::agents::sandbox::machines::MachinesConfig;
    use code_control::agents::sandbox::{BackendConfig, SandboxConfig};
    const SANDBOXES: usize = 12;
    let machines: Arc<Mutex<BTreeMap<String, Value>>> = Arc::default();
    let (slow, looks): (Arc<AtomicBool>, Arc<Mutex<Vec<String>>>) = Default::default();
    let (listed, made, one) = (machines.clone(), machines.clone(), machines);
    let (slowly, looked) = (slow.clone(), looks.clone());
    let service = axum::Router::new()
        .route(
            "/v1/machines",
            get(move |Query(q): Query<HashMap<String, String>>| async move {
                let of = |m: &&Value| q.get("metadata.roll_sandbox").is_none_or(|s| m["metadata"]["roll_sandbox"] == s.as_str());
                Json(json!({ "machines": listed.lock().values().filter(of).cloned().collect::<Vec<_>>() }))
            })
            .post(move |Json(b): Json<Value>| async move {
                let mut all = made.lock();
                let id = format!("m_{}", all.len());
                let m = json!({
                    "id": id, "state": "running", "desired": "running", "tier": b["tier"], "image": b["image"], "size": b["size"],
                    "metadata": b["metadata"], "account": b["account"], "disk_max_gb": 64, "error": null,
                });
                all.insert(id, m.clone());
                (StatusCode::CREATED, Json(m))
            }),
        )
        .route(
            "/v1/machines/{id}",
            get(move |Path(id): Path<String>| async move {
                if slowly.load(Ordering::SeqCst) {
                    looked.lock().push(id.clone());
                    tokio::time::sleep(Duration::from_millis(400)).await;
                }
                Json(one.lock()[&id].clone())
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });

    let image = format!("ghcr.io/roll-sh/agent@sha256:{}", "a".repeat(64));
    let config = move |c: &mut Config| {
        let mut m = MachinesConfig::new("mk_test".into(), image.clone()).unwrap();
        m.url = url.clone();
        c.review.secret_key = Some("0123456789abcdef0123456789abcdef".into());
        c.sandboxes = SandboxConfig { backend: Some(BackendConfig::Machines(m)), max_per_owner: SANDBOXES as u32, reconcile_every: Duration::from_millis(50), ..Default::default() };
    };
    let net = net_with("sandbox-round", 2, Arc::new(config)).await;
    net.ok(0, "POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" }))).await;
    for i in 0..SANDBOXES {
        net.ok(0, "POST", "/v1/code/agents/acme/sandboxes", Some(json!({ "name": format!("box-{i}") }))).await;
    }
    let key = format!("agents:{}", net.nodes[0].code.owner_or_404("acme").unwrap().id);
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let v = net.ok(0, "GET", "/v1/code/agents/acme/sandboxes", None).await;
        if v["sandboxes"].as_array().unwrap().iter().filter(|s| s["status"] == "running").count() == SANDBOXES {
            break;
        }
        assert!(Instant::now() < deadline, "never made: {v}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // From here a round takes 4.8 s, more than a handoff waits (1.5 s, 3 s on Postgres).
    slow.store(true, Ordering::SeqCst);
    until("a slow round started", Duration::from_secs(10), || !looks.lock().is_empty()).await;
    let o = net.owner(&key).expect("someone holds it");
    let holder = net.nodes[o].cluster();
    let before = holder.stats();
    assert!(holder.handoff(&key));
    // Counted, as the same node may take it again at once.
    until("the lease was handed off", Duration::from_secs(10), || holder.stats().handoffs > before.handoffs).await;
    assert_eq!(holder.stats().handoff_failures, before.handoff_failures, "it didn't wait for the whole round");
    looks.lock().clear();
    until("whoever holds it next looks at them all", Duration::from_secs(20), || looks.lock().iter().collect::<std::collections::BTreeSet<_>>().len() == SANDBOXES).await;
}

/// A bot's turn that read outside text (docs/code/bots.md, "Its own sandbox"), on a node without
/// its machine's link: the answer waits while the node holding the link sends `bot.lower {turn}`
/// as roll, and goes out only once the daemon answered Ok.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_bots_lowering_reaches_its_daemon_from_any_node() {
    use futures::SinkExt;
    use tokio_tungstenite::tungstenite::Message;
    // Full access on (`Config::bots_full_access`; off on every deployment for now): roll lowers turns.
    let net = net_with("lowering", 3, Arc::new(|c: &mut Config| c.bots_full_access = true)).await;
    net.ok(0, "POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" }))).await;
    let m = net.ok(1, "POST", "/v1/code/agents/acme/machines", Some(json!({ "name": "box" }))).await;
    let (mid, minted) = (m["machine"]["id"].as_str().unwrap().to_string(), m["token"].as_str().unwrap().to_string());
    let owner = net.nodes[0].code.owner_or_404("acme").unwrap().id;
    let o = net.owner(&format!("agents:{owner}")).expect("adding the machine took the lease");
    let q = (o + 1) % 3;
    let (mut ws, _) = agent_link(&net.nodes[q].url, &minted).await.expect("linked");
    until("the link is on the holder", Duration::from_secs(10), || net.nodes[o].code.agents.online(&mid)).await;
    // A turn that may run threads in full_access on the machine, and its grant on roll's platform.
    let db = net.nodes[q].code.db.sql();
    db.execute(
        "INSERT INTO bot_turns (id, session_id, seq, key, origin, principal, attended, message, state, created_at, full_on) VALUES ('btn_1', 'bss_1', 1, 'k1', 'chat', 'own_x', 1, 'm', 'running', 1, ?)",
        [mid.as_str()],
    )
    .unwrap();
    db.execute("INSERT INTO bot_platform_grants (grant_id, turn_id, session_id, bot_id, products, created_at) VALUES ('grt_1', 'btn_1', 'bss_1', 'bot_1', '[]', 1)", ()).unwrap();

    let code = net.nodes[q].code.clone();
    let answer = tokio::spawn(async move { code.platform_before_outside("grt_1").await });
    match agent_recv(&mut ws).await {
        Ok(agent_proto::RelayFrame::Command { id, command, by, .. }) => {
            assert!(matches!(*command, agent_proto::Command::BotLower { ref turn } if turn == "btn_1"), "{command:?}");
            assert_eq!(by, "roll");
            assert!(!answer.is_finished(), "the answer waits for the daemon");
            let reply = agent_proto::DaemonFrame::Reply { id, result: agent_proto::Reply::Ok };
            ws.send(Message::text(serde_json::to_string(&reply).unwrap())).await.unwrap();
        }
        other => panic!("{other:?}"),
    }
    assert!(answer.await.unwrap(), "released once the daemon answered");
    let row: (i64, bool) = db.query_row("SELECT untrusted, lowered_at IS NOT NULL FROM bot_turns WHERE id = 'btn_1'", (), |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!(row, (1, true), "it holds outside text, and roll asks no more");
}

/// Full access off at boot (a restart, a rollback) with a turn that may still run threads in it
/// (`full_on`, not lowered): roll's barrier runs for it all the same, and the boot sends its daemon
/// `bot.lower` once; its Ok marks every other turn on that sandbox for good (they run as its one agent
/// user) but records it lowered only once its own `bot.lower` is answered (its `bot.start` may still
/// have been on its way); then nothing is left to guard and every path is as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn with_full_access_off_a_turn_that_may_run_in_it_is_lowered_at_boot() {
    use futures::SinkExt;
    use tokio_tungstenite::tungstenite::Message;
    let net = net("off-lowering", 1).await;
    net.ok(0, "POST", "/v1/code/owners", Some(json!({ "name": "acme", "kind": "org" }))).await;
    let m = net.ok(0, "POST", "/v1/code/agents/acme/machines", Some(json!({ "name": "box" }))).await;
    let (mid, minted) = (m["machine"]["id"].as_str().unwrap().to_string(), m["token"].as_str().unwrap().to_string());
    let (mut ws, _) = agent_link(&net.nodes[0].url, &minted).await.expect("linked");
    let code = net.nodes[0].code.clone();
    until("the link is up", Duration::from_secs(10), || code.agents.online(&mid)).await;
    assert!(!code.lowers_turns(), "off, nothing to guard");
    for (turn, key, seq) in [("btn_1", "k1", 1), ("btn_2", "k2", 2)] {
        code.db
            .sql()
            .execute(
                "INSERT INTO bot_turns (id, session_id, seq, key, origin, principal, attended, message, state, created_at, started_at, full_on) VALUES (?, 'bss_1', ?, ?, 'chat', 'own_x', 1, 'm', 'running', 1, 1, ?)",
                code_sql::params![turn, seq, key, mid.as_str()],
            )
            .unwrap();
    }
    assert!(code.lowers_turns(), "a turn that may run in full access is guarded, whatever the switch");
    code.start_bot_guards();
    let row = |turn: &str| code.db.sql().query_row("SELECT lowered_at IS NOT NULL, COALESCE(untrusted, 0) FROM bot_turns WHERE id = ?", [turn], |r| Ok((r.get::<_, bool>(0)?, r.get::<_, i64>(1)?))).unwrap();
    for want in ["btn_1", "btn_2"] {
        match agent_recv(&mut ws).await {
            Ok(agent_proto::RelayFrame::Command { id, command, .. }) => {
                assert!(matches!(*command, agent_proto::Command::BotLower { ref turn } if turn == want), "{command:?}");
                if want == "btn_2" {
                    assert_eq!(row("btn_2"), (false, 1), "marked by its sandbox's lowering, not recorded lowered before its own");
                }
                let reply = agent_proto::DaemonFrame::Reply { id, result: agent_proto::Reply::Ok };
                ws.send(Message::text(serde_json::to_string(&reply).unwrap())).await.unwrap();
            }
            other => panic!("{other:?}"),
        }
    }
    until("lowered", Duration::from_secs(10), || {
        code.db.sql().query_row("SELECT COUNT(*) = 2 FROM bot_turns WHERE lowered_at IS NOT NULL", (), |r| r.get::<_, bool>(0)).unwrap()
    })
    .await;
    assert!(!code.lowers_turns(), "lowered: nothing left to guard");
    let untrusted: i64 = code.db.sql().query_row("SELECT COUNT(*) FROM bot_turns WHERE untrusted = 1", (), |r| r.get(0)).unwrap();
    assert_eq!(untrusted, 2, "both hold outside text for good");
    // Nothing more reaches its daemon.
    assert!(tokio::time::timeout(Duration::from_millis(500), agent_recv(&mut ws)).await.is_err(), "a third bot.lower");
}

/// What the dashboard's server asks for somebody takes that visitor's place on the owner too, when another node passes it on. Whoever
/// asks from elsewhere takes their own, whatever they say.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_forwarded_look_takes_its_visitors_place() {
    let net = net_with("visitors", 2, Arc::new(|c: &mut Config| c.admin_token = Some("admin-secret".into()))).await;
    let admin = async |path: &str, body: Value| {
        let r = net.http.post(format!("{}{path}", net.nodes[0].url)).bearer_auth("admin-secret").json(&body).send().await.unwrap();
        assert!(r.status().is_success(), "{path}: {}", r.status());
        r.json::<Value>().await.unwrap()
    };
    admin("/v1/code/owners", json!({ "name": "acme", "kind": "org" })).await;
    let repo = admin("/v1/code/repos", json!({ "owner": "acme", "name": "web", "visibility": "public" })).await;
    admin("/v1/code/repos/acme/web/land", json!({ "message": "init", "files": { "a.txt": { "content": "a" } } })).await;
    let owner = net.owner(repo["id"].as_str().unwrap()).unwrap();
    let code = &net.nodes[owner].code;
    // One visitor has both of theirs.
    let seven = Some("203.0.113.7".parse().unwrap());
    let _has = (code.look_place(&code_control::Caller::Anonymous, seven).await.unwrap(), code.look_place(&code_control::Caller::Anonymous, seven).await.unwrap());
    // (`from`: the address a client comes from, else this machine's, as the dashboard's server does.)
    let look = |node: usize, from: Option<&str>, visitor: &str| {
        let mut b = net.http.get(format!("{}/v1/code/repos/acme/web/paths/main", net.nodes[node].url)).header("x-roll-visitor", visitor);
        if let Some(from) = from {
            b = b.header("x-test-client", from);
        }
        let sent = b.send();
        tokio::spawn(async move { sent.await.unwrap().status().as_u16() })
    };
    for node in [1 - owner, owner] {
        let waits = [look(node, None, "203.0.113.7"), look(node, Some("203.0.113.7"), "203.0.113.8")];
        assert_eq!(look(node, None, "203.0.113.8").await.unwrap(), 200, "another visitor has places of their own");
        assert_eq!(look(node, Some("203.0.113.9"), "203.0.113.7").await.unwrap(), 200, "and who comes from elsewhere is nobody's visitor");
        for w in waits {
            assert_eq!(w.await.unwrap(), 429);
        }
    }
}
