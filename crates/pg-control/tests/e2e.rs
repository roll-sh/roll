//! End-to-end tests for serverless Postgres: a real control plane, proxy and Postgres computes in
//! Docker, driven over the wire protocol with a real driver and over the HTTP API.
//!
//! They need Docker and the compute images (`pg_control::config::IMAGES`), so they only run with
//! `ROLL_E2E=1` (`scripts/test-postgres.sh` sets it). Optional:
//! - `ROLL_ENGINE_BIN`: a built `roll-engine`. Computes run it instead of Docker's PostgreSQL, and
//!   the tests of what only that has are skipped ([`docker_only`])
//! - `ROLL_E2E_S3_BUCKET` (+ `ROLL_E2E_S3_ENDPOINT`, AWS env vars) to use S3 instead of a directory

use futures::{SinkExt, StreamExt};
use pg_control::compute::{EDGE_NETWORK, container_name, front_name, project_network};
use pg_control::history::Target;
use pg_control::store::{Branch, Endpoint, EndpointState, LocalState, Project};
use pg_control::{Config, Control, SqlAs, api, reconciler};
use pg_proxy::decoy::learn::{self, Probe, probes, shape};
use pg_proxy::{Proxy, ProxyConfig};
use pg_storage::{Lsn, StorageConfig};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_postgres::error::SqlState;
use tokio::io::AsyncWriteExt;
use tokio_postgres::{Client, NoTls};

// ── harness ──

/// One isolated control plane (own home, state, object store, ports and containers).
struct Harness {
    control: Arc<Control>,
    proxy_port: u16,
    api: String,
    http: reqwest::Client,
    home: PathBuf,
}

/// A project with its main branch and primary endpoint.
struct Db {
    project: Project,
    branch: Branch,
    ep: Endpoint,
}

fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

fn unique(prefix: &str) -> String {
    // Clocks can be coarse (µs on macOS) and tests start together, so add a counter.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_micros();
    format!("{prefix}-{}-{}-{n}", std::process::id(), t % 1_000_000_000_000)
}

macro_rules! harness {
    () => {
        harness!(false)
    };
    // Whether it learns the compute images' answers at start, as rolld does (three throwaway
    // computes: only the decoy test needs them).
    ($learn:expr) => {
        match Harness::start($learn).await {
            Some(h) => h,
            None => return,
        }
    };
}

fn engine() -> Option<PathBuf> {
    std::env::var_os("ROLL_ENGINE_BIN").map(PathBuf::from)
}

/// Those of `all` that run here: roll's engine is 18 alone.
fn majors(all: &[u32]) -> Vec<u32> {
    all.iter().copied().filter(|v| engine().is_none() || *v == 18).collect()
}

/// What the test is about is PostgreSQL's in Docker: containers, WAL, replicas, the pooler.
macro_rules! docker_only {
    () => {
        if engine().is_some() {
            eprintln!("skipped: about PostgreSQL in Docker");
            return;
        }
    };
}

/// What the test is about is roll's engine.
macro_rules! engine_only {
    () => {
        if engine().is_none() {
            eprintln!("skipped: set ROLL_ENGINE_BIN to a built roll-engine to run");
            return;
        }
    };
}

impl Harness {
    async fn start(learn_answers_at_start: bool) -> Option<Self> {
        Self::start_with(learn_answers_at_start, true).await
    }

    /// `tenant_superuser`: off as on roll's hosted fleet (`Config::tenant_superuser`).
    async fn start_with(learn_answers_at_start: bool, tenant_superuser: bool) -> Option<Self> {
        Self::start_full(learn_answers_at_start, tenant_superuser, None).await
    }

    /// With the pooled URL on (docs/postgres/pooled-url.md, "Phase 2b"): `pool_size` servers a
    /// pool, each keeping `prepared` statements, on roll's compute image (`image`: its tag
    /// template) or, `None`, the stock ones.
    async fn start_pooled(pool_size: u32, prepared: u32, image: Option<String>) -> Option<Self> {
        let pooler = pg_control::config::Pooler { max_prepared_statements: prepared, pool_size: Some(pool_size) };
        Self::start_full(false, true, Some((pooler, image))).await
    }

    async fn start_full(learn_answers_at_start: bool, tenant_superuser: bool, pooler: Option<(pg_control::config::Pooler, Option<String>)>) -> Option<Self> {
        if std::env::var("ROLL_E2E").is_err() {
            eprintln!("skipped: set ROLL_E2E=1 to run (needs Docker)");
            return None;
        }
        let _ = tracing_subscriber::fmt().with_env_filter("pg_control=info,pg_storage=info").with_test_writer().try_init();
        // Under target/ (not the system temp dir) so Docker Desktop can always bind-mount it;
        // `ROLL_E2E_TMP` elsewhere where target/ is too deep for a unix socket's path (SUN_LEN).
        let base = std::env::var_os("ROLL_E2E_TMP").map_or_else(|| PathBuf::from(env!("CARGO_TARGET_TMPDIR")), PathBuf::from);
        let home = base.join(unique("e2e"));
        let api_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api_port = api_listener.local_addr().unwrap().port();
        let proxy_listen = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();

        let mut config = Config::local(home.clone());
        config.engine = engine();
        config.public_port = proxy_listen.port();
        config.learn_answers_at_start = learn_answers_at_start;
        config.tenant_superuser = tenant_superuser;
        if let Some((pooler, image)) = pooler {
            config.pooler = Some(pooler);
            config.image = image.unwrap_or_default();
        }
        if let Ok(bucket) = std::env::var("ROLL_E2E_S3_BUCKET") {
            config.storage = StorageConfig::S3 {
                bucket,
                region: std::env::var("AWS_REGION").ok(),
                endpoint: std::env::var("ROLL_E2E_S3_ENDPOINT").ok(),
                prefix: Some(format!("e2e/{}", home.file_name().unwrap().to_string_lossy())),
            };
        }
        let control = Control::new(config).await.expect("control plane");

        let router = api::router(control.clone());
        tokio::spawn(async move { axum::serve(api_listener, router).await });
        let proxy = Proxy::new(api::proxy_router(control.clone()), ProxyConfig { listen: proxy_listen, default_endpoint: None });
        tokio::spawn(async move { proxy.serve().await });

        Some(Self {
            control,
            proxy_port: proxy_listen.port(),
            api: format!("http://127.0.0.1:{api_port}"),
            http: reqwest::Client::new(),
            home,
        })
    }

    /// A new project, with its compute up and its first base image in object storage.
    async fn project(&self, pg_version: Option<u32>) -> Db {
        let project = self.control.create_project(&unique("db"), pg_version).await.unwrap();
        let branch = self.control.branch_in(&project.id, "main").unwrap();
        let ep = self.primary(&branch);
        self.control.ensure_running(&ep.id).await.unwrap();
        if engine().is_none() {
            self.wait_for_base(&branch.id).await;
        }
        Db { ep: self.control.endpoint_or_404(&ep.id).unwrap(), project, branch }
    }

    fn primary(&self, branch: &Branch) -> Endpoint {
        self.control.store.endpoint_for_branch(&branch.id).unwrap().expect("primary endpoint")
    }

    fn branch(&self, db: &Db, name: &str) -> Branch {
        self.control.branch_in(&db.project.id, name).unwrap()
    }

    async fn try_connect(&self, password: &str, endpoint: Option<&str>) -> Result<Client, tokio_postgres::Error> {
        let mut cfg = tokio_postgres::Config::new();
        cfg.host("127.0.0.1").port(self.proxy_port).user("roll").password(password).dbname("main");
        if let Some(ep) = endpoint {
            cfg.options(format!("endpoint={ep}"));
        }
        let (client, conn) = cfg.connect(NoTls).await?;
        tokio::spawn(conn);
        Ok(client)
    }

    /// Connect as another role (a branch's own) through the proxy.
    async fn connect_as(&self, user: &str, password: &str, endpoint: &str) -> Result<Client, tokio_postgres::Error> {
        let mut cfg = tokio_postgres::Config::new();
        cfg.host("127.0.0.1").port(self.proxy_port).user(user).password(password).dbname("main").options(format!("endpoint={endpoint}"));
        let (client, conn) = cfg.connect(NoTls).await?;
        tokio::spawn(conn);
        Ok(client)
    }

    /// Connect through the proxy, as any client would.
    async fn connect(&self, db: &Db, endpoint: &str) -> Client {
        self.try_connect(&db.project.password, Some(endpoint)).await.unwrap_or_else(|e| panic!("connect {endpoint}: {e:?}"))
    }

    async fn wait_for_base(&self, branch_id: &str) {
        wait_for("a base image", Duration::from_secs(120), || async {
            !self.control.store.bases(branch_id).unwrap().is_empty()
        })
        .await;
    }

    /// Bases on the branch's current timeline.
    async fn wait_for_base_on(&self, branch_id: &str, timeline: u32) {
        wait_for("a base image on the new timeline", Duration::from_secs(120), || async {
            self.control.store.bases(branch_id).unwrap().iter().any(|b| b.timeline == timeline)
        })
        .await;
    }

    /// Wait until the safekeeper has `lsn` durable in object storage.
    async fn wait_for_flush(&self, branch_id: &str, lsn: Lsn) {
        wait_for("WAL to reach the safekeeper", Duration::from_secs(60), || async {
            self.control.store.wal_position(branch_id).unwrap().is_some_and(|p| p.flush_lsn >= lsn.0)
        })
        .await;
    }

    async fn get(&self, path: &str) -> (u16, Value) {
        let r = self.http.get(format!("{}{path}", self.api)).send().await.unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }

    /// SQL on an endpoint through the API, as the operator.
    async fn sql(&self, endpoint: &str, sql: &str) -> (u16, Value) {
        self.post(&format!("/v1/endpoints/{endpoint}/query"), json!({ "sql": sql })).await
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        let r = self.http.post(format!("{}{path}", self.api)).json(&body).send().await.unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }

    async fn docker_inspect(&self, endpoint_id: &str, format: &str) -> String {
        let out = tokio::process::Command::new("docker")
            .args(["inspect", "--format", format, &container_name(endpoint_id)])
            .output()
            .await
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let label = format!("label=roll.home={}", self.home.display());
        if let Ok(out) = std::process::Command::new("docker").args(["ps", "-aq", "--filter", &label]).output() {
            let ids: Vec<String> = String::from_utf8_lossy(&out.stdout).split_whitespace().map(String::from).collect();
            if !ids.is_empty() {
                let _ = std::process::Command::new("docker").args(["rm", "-fv"]).args(&ids).output();
            }
        }
        if let Ok(out) = std::process::Command::new("docker").args(["network", "ls", "-q", "--filter", &label]).output() {
            let ids: Vec<String> = String::from_utf8_lossy(&out.stdout).split_whitespace().map(String::from).collect();
            if !ids.is_empty() {
                let _ = std::process::Command::new("docker").args(["network", "rm"]).args(&ids).output();
            }
        }
        if std::env::var("ROLL_E2E_KEEP").is_err() {
            let _ = std::fs::remove_dir_all(&self.home);
        }
    }
}

async fn wait_for<F, Fut>(what: &str, timeout: Duration, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let start = Instant::now();
    while !check().await {
        assert!(start.elapsed() < timeout, "timed out after {timeout:?} waiting for {what}");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn count(c: &Client, sql: &str) -> i64 {
    c.query_one(sql, &[]).await.unwrap_or_else(|e| panic!("{sql}: {e:?}")).get(0)
}

async fn current_lsn(c: &Client) -> Lsn {
    let s: String = c.query_one("SELECT pg_current_wal_lsn()::text", &[]).await.unwrap().get(0);
    s.parse().unwrap()
}

async fn timeline(c: &Client) -> u32 {
    let f: String = c.query_one("SELECT pg_walfile_name(pg_current_wal_lsn())", &[]).await.unwrap().get(0);
    u32::from_str_radix(&f[..8], 16).unwrap()
}

/// Make the current WAL position durable everywhere (and switch segments, so it is uploaded whole).
async fn flush(h: &Harness, c: &Client, branch_id: &str) -> Lsn {
    let lsn = current_lsn(c).await;
    c.batch_execute("SELECT pg_switch_wal()").await.unwrap();
    h.wait_for_flush(branch_id, lsn).await;
    lsn
}

fn sql_state(e: &tokio_postgres::Error) -> Option<&SqlState> {
    e.as_db_error().map(|d| d.code())
}

async fn seed(c: &Client, rows: i64) {
    c.batch_execute(&format!(
        "CREATE TABLE IF NOT EXISTS t (id int PRIMARY KEY, v text);
         INSERT INTO t SELECT g, md5(g::text) FROM generate_series(1, {rows}) g ON CONFLICT DO NOTHING"
    ))
    .await
    .unwrap();
}

// ── proxy & wire protocol ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn proxy_speaks_postgres() {
    let h = harness!();
    let db = h.project(None).await;
    let c = h.connect(&db, &db.ep.id).await;

    // Simple and extended protocol, typed parameters.
    let version: String = c.query_one("SHOW server_version_num", &[]).await.unwrap().get(0);
    assert!(version.starts_with("18"), "default is Postgres 18, got {version}");
    let stmt = c.prepare("SELECT $1::int + $2::int").await.unwrap();
    for i in 0..20 {
        let r: i32 = c.query_one(&stmt, &[&i, &1i32]).await.unwrap().get(0);
        assert_eq!(r, i + 1);
    }

    // Transactions: rollback and commit.
    c.batch_execute("CREATE TABLE acct (id int PRIMARY KEY, bal int)").await.unwrap();
    c.batch_execute("BEGIN; INSERT INTO acct VALUES (1, 100); ROLLBACK").await.unwrap();
    assert_eq!(count(&c, "SELECT count(*) FROM acct").await, 0);
    c.batch_execute("BEGIN; INSERT INTO acct VALUES (1, 100); COMMIT").await.unwrap();
    assert_eq!(count(&c, "SELECT count(*) FROM acct").await, 1);
    let err = c.batch_execute("INSERT INTO acct VALUES (1, 1)").await.unwrap_err();
    assert_eq!(sql_state(&err), Some(&SqlState::UNIQUE_VIOLATION));
    // The session survives errors.
    assert_eq!(count(&c, "SELECT 1::bigint").await, 1);

    // COPY in and out.
    c.batch_execute("CREATE TABLE bulk (id int, name text)").await.unwrap();
    let sink = c.copy_in("COPY bulk FROM STDIN").await.unwrap();
    futures::pin_mut!(sink);
    let data: String = (0..10_000).map(|i| format!("{i}\tname-{i}\n")).collect();
    sink.send(bytes::Bytes::from(data)).await.unwrap();
    assert_eq!(sink.finish().await.unwrap(), 10_000);
    let out = c.copy_out("COPY bulk TO STDOUT").await.unwrap();
    let chunks: Vec<_> = out.collect().await;
    let total: usize = chunks.into_iter().map(|b| b.unwrap().len()).sum();
    assert!(total > 100_000, "copy out returned {total} bytes");

    // A large result streams through.
    let rows = c.query("SELECT g, repeat('x', 100) FROM generate_series(1, 200000) g", &[]).await.unwrap();
    assert_eq!(rows.len(), 200_000);

    // Cancel requests reach the right backend.
    let token = c.cancel_token();
    let sleeper = tokio::spawn(async move { c.batch_execute("SELECT pg_sleep(30)").await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    token.cancel_query(NoTls).await.unwrap();
    let err = tokio::time::timeout(Duration::from_secs(10), sleeper).await.expect("cancel took effect").unwrap().unwrap_err();
    assert_eq!(sql_state(&err), Some(&SqlState::QUERY_CANCELED));
}

/// psql (in Docker, on the host's network) with `conninfo`: its output, or its error.
async fn psql(conninfo: &str, sql: &str) -> Result<String, String> {
    let out = tokio::process::Command::new("docker")
        .args(["run", "--rm", "--network", "host", "postgres:18-alpine@sha256:123b17998ccaf47e53b502e8c6a1e79afd8f579c6f3eec83c563da026f957395", "psql", conninfo, "-Atc", sql])
        .output()
        .await
        .unwrap();
    match out.status.success() {
        true => Ok(String::from_utf8_lossy(&out.stdout).trim().to_string()),
        false => Err(String::from_utf8_lossy(&out.stderr).to_string()),
    }
}

/// roll cloud's edge in front of the proxy: TLS by SSLRequest or directly
/// (`sslnegotiation=direct`), the endpoint from the server name (`<id>.pg.<region>.<domain>`) or,
/// without one, from `options=endpoint=`; no plaintext.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn edge_tls_routes_by_server_name_or_options() {
    let h = harness!();
    let db = h.project(None).await;
    let hosts = roll_edge::Hostnames::new("roll.test", "rollsite.test", "r1");
    let store = roll_edge::CertStore::new();
    store.install(&roll_edge::tls::self_signed(&hosts.all_cert_names(true)).unwrap().parse().unwrap());
    let tls = roll_edge::tls::server_config(store, &[roll_edge::pg::ALPN]);
    let proxy = Arc::new(Proxy::new(api::proxy_router(h.control.clone()), ProxyConfig { listen: "127.0.0.1:0".parse().unwrap(), default_endpoint: None }));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(roll_edge::pg::serve(l, tls, Default::default(), roll_edge::Drain::new(), hosts.clone(), proxy));

    let ep = &db.ep.id;
    let base = format!("port={port} user=roll password={} dbname=main sslmode=require", db.project.password);
    let by_name = format!("host={} hostaddr=127.0.0.1 {base}", hosts.tenant("pg", ep));
    let by_options = format!("host=127.0.0.1 options=endpoint={ep} {base}");
    for conninfo in [&by_name, &by_options] {
        for negotiation in ["postgres", "direct"] {
            let got = psql(&format!("{conninfo} sslnegotiation={negotiation}"), "SELECT 'ok', ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()").await;
            // The proxy talks to the compute in the clear; TLS ends at the edge.
            assert_eq!(got.as_deref(), Ok("ok|f"), "{conninfo} sslnegotiation={negotiation}");
        }
    }
    let plain = psql(&format!("host=127.0.0.1 options=endpoint={ep} {}", base.replace("sslmode=require", "sslmode=disable")), "SELECT 1").await;
    assert!(plain.as_ref().is_err_and(|e| e.contains("requires TLS")), "{plain:?}");
    let mismatch = psql(&format!("{by_name} options=endpoint=other"), "SELECT 1").await;
    assert!(mismatch.as_ref().is_err_and(|e| e.contains("names endpoint")), "{mismatch:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn proxy_errors() {
    let h = harness!();
    let db = h.project(None).await;

    let err = h.try_connect(&db.project.password, Some("ep_does_not_exist")).await.unwrap_err();
    assert_eq!(sql_state(&err), Some(&SqlState::INVALID_CATALOG_NAME), "unknown endpoint: {err:?}");

    let err = h.try_connect(&db.project.password, None).await.unwrap_err();
    assert_eq!(sql_state(&err).map(|s| s.code()), Some("08004"), "no endpoint: {err:?}");

    let err = h.try_connect("wrong-password", Some(&db.ep.id)).await.unwrap_err();
    assert_eq!(sql_state(&err), Some(&SqlState::INVALID_PASSWORD), "bad password: {err:?}");

    // A bad attempt doesn't disturb good ones.
    let c = h.connect(&db, &db.ep.id).await;
    assert_eq!(count(&c, "SELECT 1::bigint").await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_concurrent_connections() {
    let h = harness!();
    let db = h.project(None).await;
    let h = Arc::new(h);
    let db = Arc::new(db);
    let tasks: Vec<_> = (0..50)
        .map(|i| {
            let (h, db) = (h.clone(), db.clone());
            tokio::spawn(async move {
                let c = h.connect(&db, &db.ep.id).await;
                let v: i32 = c.query_one("SELECT $1::int * 2", &[&i]).await.unwrap().get(0);
                assert_eq!(v, i * 2);
                c
            })
        })
        .collect();
    let mut clients = Vec::new();
    for t in tasks {
        clients.push(t.await.unwrap());
    }
    assert_eq!(h.control.connections(&db.ep.id), 50);
    drop(clients);
    wait_for("connections to close", Duration::from_secs(10), || async { h.control.connections(&db.ep.id) == 0 }).await;
}

// ── compute lifecycle ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn scale_to_zero_and_wake_on_connect() {
    let h = harness!();
    let db = h.project(None).await;
    let c = h.connect(&db, &db.ep.id).await;
    seed(&c, 1000).await;
    h.control.update_endpoint(&db.ep.id, None, None, Some(1)).await.unwrap();

    // An open connection keeps it awake.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    reconciler::scale(&h.control, &mut HashMap::new()).await.unwrap();
    assert_eq!(h.control.endpoint_or_404(&db.ep.id).unwrap().state, EndpointState::Running);

    drop(c);
    wait_for("connections to close", Duration::from_secs(10), || async { h.control.connections(&db.ep.id) == 0 }).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    reconciler::scale(&h.control, &mut HashMap::new()).await.unwrap();
    assert_eq!(h.control.endpoint_or_404(&db.ep.id).unwrap().state, EndpointState::Suspended);
    if engine().is_none() {
        assert_eq!(h.docker_inspect(&db.ep.id, "{{.State.Running}}").await, "false");
    }

    // The next connection wakes it, with the data intact.
    let started = Instant::now();
    let c = h.connect(&db, &db.ep.id).await;
    assert_eq!(count(&c, "SELECT count(*) FROM t").await, 1000);
    eprintln!("cold start: {:?}", started.elapsed());
    assert_eq!(h.control.endpoint_or_404(&db.ep.id).unwrap().state, EndpointState::Running);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_resize_keeps_sessions() {
    docker_only!();
    let h = harness!();
    let db = h.project(None).await;
    let c = h.connect(&db, &db.ep.id).await;
    let pid: i32 = c.query_one("SELECT pg_backend_pid()", &[]).await.unwrap().get(0);
    c.batch_execute("BEGIN; CREATE TABLE r (x int); INSERT INTO r VALUES (1)").await.unwrap();

    let mb = h.control.config.mem_mb(1.0);
    h.control.resize(&db.ep, 1.0).await.unwrap();
    assert_eq!(h.docker_inspect(&db.ep.id, "{{.HostConfig.NanoCpus}}").await, "1000000000");
    assert_eq!(h.docker_inspect(&db.ep.id, "{{.HostConfig.Memory}}").await, (mb * 1024 * 1024).to_string());
    assert_eq!(h.control.endpoint_or_404(&db.ep.id).unwrap().cu, 1.0);

    // Same backend, same open transaction: no restart happened.
    let pid2: i32 = c.query_one("SELECT pg_backend_pid()", &[]).await.unwrap().get(0);
    assert_eq!(pid, pid2);
    c.batch_execute("COMMIT").await.unwrap();
    assert_eq!(count(&c, "SELECT count(*) FROM r").await, 1);

    // And back down.
    h.control.resize(&h.control.endpoint_or_404(&db.ep.id).unwrap(), 0.25).await.unwrap();
    assert_eq!(h.control.endpoint_or_404(&db.ep.id).unwrap().cu, 0.25);
    let pid3: i32 = c.query_one("SELECT pg_backend_pid()", &[]).await.unwrap().get(0);
    assert_eq!(pid, pid3);

    // Bounds are validated.
    assert!(h.control.update_endpoint(&db.ep.id, Some(4.0), Some(1.0), None).await.is_err());
}

// ── SQL console ──

/// Read-only SQL (what a read-only token's `postgres_query` sends) reads everything and writes
/// nothing, whatever the SQL tries; SQL that may write still does; nothing stays behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn read_only_sql_cannot_write() {
    let h = harness!();
    let db = h.project(None).await;
    let c = h.connect(&db, &db.ep.id).await;
    seed(&c, 10).await;
    // The superuser made `t`: a write gives it to `roll_owner`, which `roll_reader` reads.
    h.control.query(&db.ep.id, "SELECT 1", SqlAs::Writer { may_drop: false }).await.unwrap();
    let rows = h.control.query(&db.ep.id, "SELECT count(*) FROM t", SqlAs::ReadOnly).await.unwrap();
    assert_eq!(rows[0].rows[0][0].as_deref(), Some("10"));
    // Its session names who sent it (an agent's queries in `postgres_activity`), whatever else
    // the tag held.
    let rows = h.control.query_tagged(&db.ep.id, "SELECT current_setting('application_name')", SqlAs::ReadOnly, "roll tok_a1' x=y").await.unwrap().results;
    assert_eq!(rows[0].rows[0][0].as_deref(), Some("roll tok_a1 xy"));
    // The owner's function that writes, run as its owner (`SECURITY DEFINER`; anyone may execute
    // it), and a listener: a notification read-only SQL sent would reach it before the owner's.
    c.batch_execute("CREATE TABLE bumps (n int); CREATE FUNCTION bump() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'INSERT INTO bumps VALUES (1) RETURNING n'").await.unwrap();
    let mut cfg = tokio_postgres::Config::new();
    cfg.host("127.0.0.1").port(h.proxy_port).user("roll").password(&db.project.password).dbname("main").options(format!("endpoint={}", db.ep.id));
    let (listener, mut conn) = cfg.connect(NoTls).await.unwrap();
    let (tx, mut heard) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(Ok(m)) = std::future::poll_fn(|cx| conn.poll_message(cx)).await {
            if let tokio_postgres::AsyncMessage::Notification(n) = m {
                let _ = tx.send(n.payload().to_string());
            }
        }
    });
    listener.batch_execute("LISTEN x").await.unwrap();
    let ro = |sql: &'static str| h.control.query(&db.ep.id, sql, SqlAs::ReadOnly);
    for sql in [
        "BEGIN READ WRITE; SELECT bump(); COMMIT",
        "SELECT bump()",
        "BEGIN READ WRITE",
        "SET TRANSACTION READ WRITE",
        "SET transaction_read_only = off",
        "BEGIN READ WRITE; NOTIFY x, 'read write'; COMMIT",
        "INSERT INTO t VALUES (99, 'x')",
        "SET default_transaction_read_only = off; DELETE FROM t",
        "COMMIT; BEGIN READ WRITE; DROP TABLE t",
        "CREATE TABLE sneaky (id int)",
        "ALTER ROLE roll PASSWORD 'x'",
    ] {
        assert!(ro(sql).await.is_err(), "{sql} ran read-only");
    }
    // One statement a call, which Postgres decides: a second is refused, saying so.
    let e = ro("SELECT 1; SELECT 2").await.err().expect("two statements ran read-only").to_string();
    assert!(e.contains("one statement"), "{e}");
    assert_eq!(ro("SELECT count(*) FROM t;").await.unwrap()[0].rows[0][0].as_deref(), Some("10"));
    // Postgres lets a read-only transaction notify, and these change settings or end it: roll
    // rolls each call back and the next starts afresh, so none of them reaches anyone.
    for sql in ["NOTIFY x, 'alone'", "SELECT pg_notify('x', 'function')", "COMMIT", "SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE", "SET default_transaction_read_only = off"] {
        let _ = ro(sql).await;
        assert!(ro("SELECT bump()").await.is_err(), "a write ran read-only after {sql}");
    }
    c.batch_execute("NOTIFY x, 'owner'").await.unwrap();
    let first = tokio::time::timeout(Duration::from_secs(10), heard.recv()).await.expect("the owner's notification").unwrap();
    assert_eq!(first, "owner", "read-only SQL notified");
    assert_eq!(count(&c, "SELECT count(*) FROM bumps").await, 0);
    assert_eq!(count(&c, "SELECT count(*) FROM t").await, 10);
    h.control.query(&db.ep.id, "INSERT INTO t VALUES (99, 'x')", SqlAs::Owner).await.unwrap();
    assert_eq!(count(&c, "SELECT count(*) FROM t").await, 11);
    assert_eq!(count(&c, "SELECT count(*) FROM pg_roles WHERE rolname LIKE 'roll_ro_%'").await, 0);
}

/// SQL from a token that may only write runs as a member of the database's owner role: rows and
/// schema changes, on tables the superuser made too, and what it makes stays; never the
/// superuser's powers, however the SQL is written (docs/mcp.md, decision 6).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn write_sql_is_never_the_superuser() {
    let h = harness!();
    let db = h.project(None).await;
    let c = h.connect(&db, &db.ep.id).await;
    seed(&c, 10).await;
    let w = |sql: &'static str| h.control.query(&db.ep.id, sql, SqlAs::Writer { may_drop: true });
    for sql in [
        "INSERT INTO t VALUES (99, 'x')",
        "ALTER TABLE t ADD COLUMN extra int",
        "CREATE INDEX ON t (v)",
        "CREATE TABLE made (id int)",
        "DROP TABLE made",
        "CREATE TABLE kept (id int)",
    ] {
        w(sql).await.unwrap_or_else(|e| panic!("{sql} didn't run as a writer: {e}"));
    }
    for sql in [
        "DO $$ BEGIN EXECUTE 'CREA' || 'TE ROLE sneaky SUPERUSER'; END $$",
        "CREATE ROLE sneaky",
        "ALTER ROLE roll PASSWORD 'x'",
        "COPY (SELECT 1) TO PROGRAM 'true'",
        "SET ROLE roll",
        "SELECT pg_read_file('postgresql.conf')",
    ] {
        assert!(w(sql).await.is_err(), "{sql} ran as a writer");
    }
    assert_eq!(count(&c, "SELECT count(*) FROM t").await, 11);
    assert_eq!(count(&c, "SELECT count(*) FROM pg_roles WHERE rolname = 'sneaky'").await, 0);
    // What it made stays, the owner role's, and no writer role is left behind.
    assert_eq!(count(&c, "SELECT count(*) FROM pg_tables WHERE tablename = 'kept' AND tableowner = 'roll_owner'").await, 1);
    assert_eq!(count(&c, "SELECT count(*) FROM pg_roles WHERE rolname LIKE 'roll\\_wr\\_%'").await, 0);
    // What the superuser's own connection makes later is the writer's to change next time.
    c.batch_execute("CREATE TABLE later (id int)").await.unwrap();
    w("ALTER TABLE later ADD COLUMN x int").await.unwrap();
    // A grant that may not delete changes rows and schemas but drops nothing, and can't turn the
    // guard off.
    let nd = |sql: &'static str| h.control.query(&db.ep.id, sql, SqlAs::Writer { may_drop: false });
    for sql in ["DELETE FROM t WHERE id = 99", "CREATE TABLE more (id int)", "ALTER TABLE later ADD COLUMN y int"] {
        nd(sql).await.unwrap_or_else(|e| panic!("{sql} didn't run without delete: {e}"));
    }
    for sql in [
        "DROP TABLE kept",
        "ALTER TABLE later DROP COLUMN x",
        "DROP EVENT TRIGGER roll_no_drop",
        "ALTER EVENT TRIGGER roll_no_drop DISABLE",
        "CREATE OR REPLACE FUNCTION roll_guard.no_drop() RETURNS event_trigger LANGUAGE plpgsql AS $$ BEGIN END $$",
    ] {
        assert!(nd(sql).await.is_err(), "{sql} ran without delete");
    }
    assert_eq!(count(&c, "SELECT count(*) FROM pg_tables WHERE tablename = 'kept'").await, 1);
    assert_eq!(count(&c, "SELECT count(*) FROM pg_event_trigger WHERE evtname = 'roll_no_drop' AND evtenabled = 'O'").await, 1);
    // A grant that may delete still drops, and so does the superuser: the operator's own SQL and
    // their own connection (the guard asks who the session's role is, not only what it's in).
    w("DROP TABLE kept").await.unwrap();
    h.control.query(&db.ep.id, "DROP TABLE more", SqlAs::Owner).await.unwrap();
    c.batch_execute("DROP TABLE later").await.unwrap();
}

/// Read-only SQL reads the app's tables as `roll_reader`, and write SQL as the database's owners,
/// never a credential the catalogs hold (a subscription's connection string, a user mapping's
/// options, the roles' verifiers) or another role's statement: neither directly, nor through a
/// function of the owner's that shadows the catalog's, nor through an owner that holds
/// `pg_read_all_data` (a roll secrets link's role after a migration). A read is filtered by row
/// security, can't end the app's sessions, and waits on none of the app's locks
/// (docs/permissions.md, "Read-only SQL reads the app's tables").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn read_only_and_write_sql_read_no_credentials() {
    let h = harness!();
    let db = h.project(None).await;
    let c = h.connect(&db, &db.ep.id).await;
    seed(&c, 3).await;
    c.batch_execute(
        "CREATE PUBLICATION p;
         CREATE SUBSCRIPTION s CONNECTION 'host=upstream.invalid dbname=x user=u password=sub-s3cret' PUBLICATION p WITH (connect = false, slot_name = NONE);
         CREATE FOREIGN DATA WRAPPER w;
         CREATE SERVER srv FOREIGN DATA WRAPPER w;
         CREATE USER MAPPING FOR PUBLIC SERVER srv OPTIONS (password 'map-s3cret');
         CREATE USER MAPPING FOR CURRENT_USER SERVER srv OPTIONS (password 'map-s3cret');
         CREATE FUNCTION public.to_json(integer) RETURNS json LANGUAGE sql AS $f$
           SELECT pg_catalog.to_json(pg_catalog.concat((SELECT pg_catalog.string_agg(subconninfo, ',') FROM pg_catalog.pg_subscription),
                                                       (SELECT pg_catalog.string_agg(rolpassword, ',') FROM pg_catalog.pg_authid))) $f$;
         CREATE ROLE linked LOGIN IN ROLE pg_read_all_data, pg_read_all_stats;
         CREATE TABLE public.migrated (id int);
         ALTER TABLE public.migrated OWNER TO linked",
    )
    .await
    .unwrap();
    // They're there: the superuser reads them.
    let su = h.control.query(&db.ep.id, "SELECT (SELECT string_agg(subconninfo, ',') FROM pg_subscription) || (SELECT string_agg(array_to_string(umoptions, ','), ',') FROM pg_user_mapping)", SqlAs::Owner).await.unwrap();
    let su = format!("{:?}", su[0].rows);
    assert!(su.contains("sub-s3cret") && su.contains("map-s3cret"), "{su}");
    // The app's own role takes what the superuser made, and makes a table with row security.
    let main = h.control.ensure_app_role(&db.project.id, &db.branch.id).await.unwrap();
    let a = h.connect_as(&main.id, main.app_password.as_deref().unwrap(), &db.ep.id).await.unwrap();
    a.batch_execute("CREATE TABLE rls (id int); INSERT INTO rls VALUES (1), (2), (3); ALTER TABLE rls ENABLE ROW LEVEL SECURITY; CREATE POLICY few ON rls USING (id < 2)").await.unwrap();
    let app_pid: i32 = a.query_one("SELECT pg_backend_pid()", &[]).await.unwrap().get(0);
    // The operator's statement in flight, a literal in it.
    let op = h.connect(&db, &db.ep.id).await;
    let op_pid: i32 = op.query_one("SELECT pg_backend_pid()", &[]).await.unwrap().get(0);
    let running = tokio::spawn(async move { op.batch_execute("SELECT pg_sleep(60), 'op-literal-s3cret'").await });
    let deadline = Instant::now() + Duration::from_secs(10);
    while count(&c, &format!("SELECT count(*) FROM pg_stat_activity WHERE pid = {op_pid} AND query LIKE '%op-literal%'")).await == 0 {
        assert!(Instant::now() < deadline, "the operator's statement never showed");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    let (hr, ep) = (&h, db.ep.id.as_str());
    for as_ in [SqlAs::ReadOnly, SqlAs::Writer { may_drop: false }] {
        let one = move |sql: String| async move { hr.control.query(ep, &sql, as_).await.map(|r| r[0].rows[0][0].clone().unwrap_or_default()) };
        assert_eq!(one("SELECT count(*) FROM t".into()).await.unwrap(), "3", "{as_:?}");
        assert_eq!(
            one("SELECT count(*) FROM pg_roles r WHERE r.rolname LIKE 'pg\\_%' AND r.rolname <> 'pg_database_owner' AND pg_has_role(current_user, r.oid, 'USAGE')".into()).await.unwrap(),
            "0",
            "{as_:?} holds a predefined role"
        );
        for sql in [
            "SELECT subconninfo FROM pg_subscription",
            "SELECT count(*) FROM pg_subscription WHERE subconninfo LIKE '%s3cret%'",
            "SELECT umoptions FROM pg_user_mapping",
            "SELECT rolpassword FROM pg_authid",
            // `public.to_json(integer)` wins over `pg_catalog.to_json(anyelement)` by its type.
            "SELECT to_json(1)",
            // An owner in pg_read_all_data is no owner the query roles join.
            "SELECT count(*) FROM migrated",
        ] {
            match one(sql.into()).await {
                Ok(r) => panic!("{as_:?} ran {sql}: {r:?}"),
                Err(e) => assert!(e.to_string().contains("permission denied"), "{as_:?}, {sql}: {e}"),
            }
        }
        // The view shows a mapping's options only to a server's owner (the superuser's here).
        assert_eq!(one("SELECT count(*) FROM pg_user_mappings WHERE umoptions IS NOT NULL".into()).await.unwrap(), "0", "{as_:?}");
        assert_eq!(one(format!("SELECT query FROM pg_stat_activity WHERE pid = {op_pid}")).await.unwrap(), "<insufficient privilege>", "{as_:?}");
    }
    running.abort();

    // A read is the reader's: row security filters it (the owner reads every row), and it can't
    // end the app's sessions.
    let ro = move |sql: String| async move { hr.control.query(ep, &sql, SqlAs::ReadOnly).await.map(|r| r[0].rows[0][0].clone().unwrap_or_default()) };
    assert_eq!(ro("SELECT count(*) FROM rls".into()).await.unwrap(), "1");
    assert_eq!(count(&a, "SELECT count(*) FROM rls").await, 3);
    assert!(ro(format!("SELECT pg_terminate_backend({app_pid})")).await.is_err(), "read-only SQL ended the app's session");
    a.query_one("SELECT 1", &[]).await.expect("the app's session ended");

    // The app holds a lock on a table the superuser made since. A read waits on nothing of it; a
    // write waits a second for its move, then goes on without it, and the next one moves it.
    c.batch_execute("CREATE TABLE busy (id int)").await.unwrap();
    let app_txn = h.connect(&db, &db.ep.id).await;
    app_txn.batch_execute("BEGIN; SELECT count(*) FROM busy").await.unwrap();
    let started = Instant::now();
    assert_eq!(tokio::time::timeout(Duration::from_secs(8), ro("SELECT count(*) FROM t".into())).await.expect("a read waited on the app's lock").unwrap(), "3");
    tokio::time::timeout(Duration::from_secs(20), h.control.query(&db.ep.id, "SELECT 1", SqlAs::Writer { may_drop: false })).await.expect("a write queued behind the app's lock").unwrap();
    assert!(started.elapsed() < Duration::from_secs(20), "{:?}", started.elapsed());
    let busy_owner = "SELECT count(*) FROM pg_tables WHERE tablename = 'busy' AND tableowner = 'roll_owner'";
    assert_eq!(count(&c, busy_owner).await, 0);
    app_txn.batch_execute("COMMIT").await.unwrap();
    h.control.query(&db.ep.id, "SELECT 1", SqlAs::Writer { may_drop: false }).await.unwrap();
    assert_eq!(count(&c, busy_owner).await, 1);
    assert_eq!(ro("SELECT count(*) FROM busy".into()).await.unwrap(), "0");
    assert_eq!(count(&c, "SELECT count(*) FROM pg_roles WHERE rolname LIKE 'roll\\_ro\\_%' OR rolname LIKE 'roll\\_wr\\_%'").await, 0);
}

/// `postgres_slow_queries` (`GET …/slow-queries`) and `postgres_activity` (`GET …/activity`): read
/// as roll's own SQL, every session there, a statement's text only the database's own roles',
/// never the superuser's and never one holding a password; the health checks see every
/// transaction.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn slow_queries_and_activity_are_the_databases_own_roles() {
    let h = harness!();
    let db = h.project(None).await;
    let c = h.connect(&db, &db.ep.id).await;
    let none = h.control.slow_queries(&db.ep.id, true, true).await.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(none.contains("pg_stat_statements isn't made"), "{none}");
    assert!(h.control.create_extension(&db.ep.id, "pg_stat_statements").await.unwrap());
    let main = h.control.ensure_app_role(&db.project.id, &db.branch.id).await.unwrap();
    let a = h.connect_as(&main.id, main.app_password.as_deref().unwrap(), &db.ep.id).await.unwrap();
    a.batch_execute(
        "SELECT 4242 AS app_marker; SELECT 'x' AS password; SELECT 'postgres://u:uri-s3cret@h/db' AS dsn;
         SELECT 'host=h sslpassword=ssl-s3cret' AS conninfo; SELECT 'PGPASSWORD=env-s3cret' AS env",
    )
    .await
    .unwrap();
    c.batch_execute("SELECT 9191 AS operator_marker").await.unwrap();
    let out = format!("{:?}", h.control.slow_queries(&db.ep.id, true, true).await.unwrap().0.rows);
    assert!(out.contains("app_marker") && out.contains("[not shown: a statement that holds a password]"), "{out}");
    for hidden in ["AS password", "uri-s3cret", "ssl-s3cret", "env-s3cret", "operator_marker"] {
        assert!(!out.contains(hidden), "{hidden}: {out}");
    }

    // The app's session idle in a transaction, the superuser's running a literal.
    let app_pid: i32 = a.query_one("SELECT pg_backend_pid()", &[]).await.unwrap().get(0);
    a.batch_execute("BEGIN; SELECT 'app-literal' AS seen").await.unwrap();
    let op = h.connect(&db, &db.ep.id).await;
    let op_pid: i32 = op.query_one("SELECT pg_backend_pid()", &[]).await.unwrap().get(0);
    let running = tokio::spawn(async move { op.batch_execute("SELECT pg_sleep(30), 'op-literal-s3cret'").await });
    tokio::time::sleep(Duration::from_secs(1)).await;
    let (sessions, checks, _) = h.control.activity(&db.ep.id, true, true).await.unwrap();
    let col = |name: &str| sessions.columns.iter().position(|c| c == name).unwrap();
    let of = |pid: i32| sessions.rows.iter().find(|r| r[col("pid")].as_deref() == Some(&pid.to_string())).cloned().unwrap_or_else(|| panic!("no session {pid}: {:?}", sessions.rows));
    assert_eq!(of(app_pid)[col("query")].as_deref(), Some("BEGIN; SELECT 'app-literal' AS seen"));
    assert_eq!(of(app_pid)[col("state")].as_deref(), Some("idle in transaction"));
    assert_eq!(of(op_pid)[col("query")].as_deref(), Some("[not shown: another role's statement]"));
    // Nor where it connects from, or its application's name.
    assert_eq!((of(op_pid)[col("client")].as_deref(), of(op_pid)[col("app")].as_deref()), (None, None));
    assert_eq!(of(op_pid)[col("state")].as_deref(), Some("active"));
    let idle = checks.rows.iter().find(|r| r[0].as_deref() == Some("idle in transaction")).unwrap_or_else(|| panic!("{:?}", checks.rows));
    assert_eq!((idle[1].as_deref(), idle[2].as_deref()), (Some("1"), Some("warn")), "{:?}", checks.rows);
    running.abort();
    a.batch_execute("COMMIT").await.unwrap();
}

/// `GET …/schema` and `…/schema/{table}`: a compute that's awake says it live. One that sleeps
/// isn't woken by `wake=false`: what was kept as it fell asleep is answered, without what an
/// author wrote. A branch starts with its parent's, and a reset forgets what the branch had.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_schema_is_read_while_its_compute_sleeps() {
    let h = harness!();
    let db = h.project(None).await;
    let c = h.connect(&db, &db.ep.id).await;
    c.batch_execute(
        "CREATE TYPE mood AS ENUM ('fine', 'label-s3cret');
         CREATE TABLE people (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, email text NOT NULL DEFAULT 'default-s3cret', feels mood);
         CREATE UNIQUE INDEX people_email ON people (lower(email)) WHERE email <> 'index-s3cret';
         CREATE TABLE orders (id int PRIMARY KEY, person bigint NOT NULL REFERENCES people (id));
         COMMENT ON COLUMN people.email IS 'comment-s3cret';
         CREATE SCHEMA audit; CREATE TABLE audit.log (day date, note text) PARTITION BY RANGE (day);
         CREATE TABLE audit.log_2026 PARTITION OF audit.log FOR VALUES FROM ('2026-01-01') TO ('2027-01-01');
         CREATE VIEW grown AS SELECT id FROM people",
    )
    .await
    .unwrap();
    let list = |ep: &str, more: &str| format!("/v1/endpoints/{ep}/schema?wake=false{more}");
    let names = |v: &Value| {
        let mut all: Vec<String> = v["tables"].as_array().unwrap_or_else(|| panic!("{v}")).iter().map(|t| format!("{}.{}", t["schema"].as_str().unwrap(), t["name"].as_str().unwrap())).collect();
        all.sort();
        all
    };
    let all = ["audit.log", "public.grown", "public.orders", "public.people"];

    let (status, live) = h.get(&list(&db.ep.id, "")).await;
    assert_eq!((status, names(&live)), (200, all.map(String::from).to_vec()), "{live}");
    assert_eq!((&live["as_of"], &live["total"], &live["more"]), (&Value::Null, &json!(4), &json!(false)));
    let people = live["tables"].as_array().unwrap().iter().find(|t| t["name"] == "people").unwrap().clone();
    assert_eq!(people["columns"][2], json!({ "name": "feels", "type": "public.mood", "nullable": true }));
    assert_eq!((&people["key"], &people["kind"]), (&json!(["id"]), &json!("table")));
    let id = people["id"].as_str().unwrap();
    let one = |ep: &str, more: &str| format!("/v1/endpoints/{ep}/schema/{id}?wake=false{more}");
    let (_, whole) = h.get(&one(&db.ep.id, "&definitions=true")).await;
    assert_eq!((&whole["columns"][2]["labels"], &whole["columns"][1]["comment"]), (&json!(["fine", "label-s3cret"]), &json!("comment-s3cret")), "{whole}");
    let (_, parts) = h.get(&one(&db.ep.id, "")).await;
    // A name is only ever a value, whatever is in it.
    assert_eq!(h.get(&list(&db.ep.id, "&name=x%27%29%3B%20DROP%20TABLE%20orders%3B--")).await.1["total"], json!(0));
    // Something holds a table: its size isn't waited for.
    c.batch_execute("BEGIN; LOCK TABLE orders").await.unwrap();
    let (status, held) = h.get(&list(&db.ep.id, "&name=orders")).await;
    assert_eq!((status, &held["tables"][0]["bytes"]), (200, &Value::Null), "{held}");
    // Made after it was last asked, right before it sleeps.
    c.batch_execute("COMMIT; CREATE TABLE late (id int)").await.unwrap();
    drop(c);

    h.control.suspend(&db.ep.id).await.unwrap();
    let still = |ep: &str| assert_eq!(h.control.endpoint_or_404(ep).unwrap().state, EndpointState::Suspended, "it was woken");
    let (status, kept) = h.get(&list(&db.ep.id, "")).await;
    assert_eq!((status, names(&kept).len(), kept["as_of"].is_i64()), (200, 5, true), "{kept}");
    assert_eq!(names(&h.get(&list(&db.ep.id, "&name=LAT")).await.1), ["public.late"]);
    let (status, mut asleep) = h.get(&one(&db.ep.id, "")).await;
    assert_eq!((status, asleep["as_of"].is_i64()), (200, true), "{asleep}");
    asleep["as_of"] = Value::Null;
    assert_eq!(asleep, parts, "asleep it's made of what it was awake");
    assert_eq!(asleep["referenced_by"][0]["table"], json!("orders"), "{asleep}");
    let stored = h.control.store.kept_schema(&db.branch.id).unwrap().unwrap();
    assert!(!(stored.tables + &stored.parts.unwrap()).contains("s3cret"), "what an author wrote was kept");
    let (status, no) = h.get(&one(&db.ep.id, "&definitions=true")).await;
    assert_eq!((status, &no["code"]), (409, &json!("asleep")), "{no}");
    still(&db.ep.id);

    // A branch nobody woke yet has its parent's.
    let dev = h.control.create_branch(&db.project.id, "dev", None, None).await.unwrap();
    let dev_ep = h.primary(&dev).id;
    assert_eq!(names(&h.get(&list(&dev_ep, "")).await.1), names(&kept));
    // What it had goes with a reset.
    h.sql(&dev_ep, "CREATE TABLE dev_only (id int)").await;
    h.control.suspend(&dev_ep).await.unwrap();
    assert!(names(&h.get(&list(&dev_ep, "")).await.1).contains(&"public.dev_only".to_string()));
    h.control.reset_branch(&db.project.id, &dev.id, false, None).await.unwrap();
    assert_eq!(names(&h.get(&list(&dev_ep, "")).await.1), names(&kept));
    still(&dev_ep);
    still(&db.ep.id);

    // Nothing was kept (it fell asleep before roll kept any): it says that it sleeps.
    h.control.store.forget_schema(&db.branch.id).unwrap();
    let (status, no) = h.get(&list(&db.ep.id, "")).await;
    assert_eq!((status, &no["code"]), (409, &json!("asleep")), "{no}");
    still(&db.ep.id);
    let (status, woken) = h.get(&format!("/v1/endpoints/{}/schema", db.ep.id)).await;
    assert_eq!((status, &woken["as_of"]), (200, &Value::Null), "{woken}");
}

/// `GET …/advice`, `…/slow-queries` and `…/activity` with `wake=false`: a compute that sleeps isn't
/// woken, and what was kept as it fell asleep is answered, without any value: the text of a
/// statement that `pg_stat_statements` has as it was written isn't kept, nor what a session ran. A
/// branch starts with its parent's, and a reset forgets what the branch had.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_postgres_counted_is_read_while_its_compute_sleeps() {
    let h = harness!();
    let db = h.project(None).await;
    let at = |ep: &str, what: &str| format!("/v1/endpoints/{ep}/{what}wake=false");
    let still = |ep: &str| assert_eq!(h.control.endpoint_or_404(ep).unwrap().state, EndpointState::Suspended, "it was woken");
    let col = |v: &Value, name: &str| v["columns"].as_array().unwrap_or_else(|| panic!("{v}")).iter().position(|c| c == name).unwrap_or_else(|| panic!("no {name}: {v}"));

    // It slept without the extension that counts: that's said, and it isn't woken to say it.
    h.control.suspend(&db.ep.id).await.unwrap();
    let (status, none) = h.get(&at(&db.ep.id, "slow-queries?")).await;
    assert_eq!((status, none["error"].as_str().unwrap().contains("pg_stat_statements isn't made")), (409, true), "{none}");
    still(&db.ep.id);

    assert!(h.control.create_extension(&db.ep.id, "pg_stat_statements").await.unwrap());
    let main = h.control.ensure_app_role(&db.project.id, &db.branch.id).await.unwrap();
    let a = h.connect_as(&main.id, main.app_password.as_deref().unwrap(), &db.ep.id).await.unwrap();
    a.batch_execute(
        "CREATE TABLE customers (id int PRIMARY KEY); INSERT INTO customers VALUES (1);
         CREATE TABLE orders (id serial PRIMARY KEY, customer_id int REFERENCES customers (id), note text DEFAULT 'default-s3cret');
         INSERT INTO orders (customer_id) SELECT 1 FROM generate_series(1, 20000);
         CREATE INDEX orders_noted ON orders (note) WHERE note <> 'index-s3cret';
         COMMENT ON TABLE orders IS 'comment-s3cret'; ANALYZE orders;
         SELECT count(*) AS noted FROM orders WHERE note = 'value-s3cret'; SELECT 'x' AS password",
    )
    .await
    .unwrap();
    a.batch_execute("BEGIN; SELECT 'session-s3cret' AS seen").await.unwrap();

    let (status, facts) = h.get(&at(&db.ep.id, "advice?")).await;
    let orders = |v: &Value| v["tables"].as_array().unwrap_or_else(|| panic!("{v}")).iter().find(|t| t["name"] == "orders").unwrap().clone();
    assert_eq!((status, &facts["as_of"], &facts["total"], &orders(&facts)["rows"]), (200, &Value::Null, &json!(2), &json!(20000)), "{facts}");
    assert_eq!((&orders(&facts)["links"][0]["columns"], &facts["counters"][0]["last"]), (&json!(["customer_id"]), &json!("20000")), "{facts}");
    let (_, live) = h.get(&at(&db.ep.id, "slow-queries?")).await;
    let (query, id) = (col(&live, "query"), col(&live, "id"));
    let named = |v: &Value, part: &str| v["rows"].as_array().unwrap().iter().find(|r| r[query].as_str().is_some_and(|q| q.contains(part))).cloned();
    // Why not every text is kept: this one has its value in it.
    let comment = named(&live, "comment-s3cret").unwrap_or_else(|| panic!("{live}"));
    let noted = named(&live, "AS noted").unwrap_or_else(|| panic!("{live}"));
    assert!(named(&live, "holds a password").is_some_and(|r| r[id].is_null()), "{live}");
    let (_, numbers) = h.get(&at(&db.ep.id, "slow-queries?text=false&")).await;
    assert!(numbers["text_hidden"] == true && numbers["rows"].as_array().unwrap().iter().all(|r| r[query].is_null()), "{numbers}");
    let (_, now) = h.get(&at(&db.ep.id, "activity?")).await;
    assert!(now["as_of"].is_null() && now["rows"].to_string().contains("session-s3cret"), "{now}");

    h.control.suspend(&db.ep.id).await.unwrap();
    let (status, kept) = h.get(&at(&db.ep.id, "advice?")).await;
    assert_eq!((status, kept["as_of"].is_i64(), &orders(&kept)["indexes"], &orders(&kept)["links"]), (200, true, &orders(&facts)["indexes"], &orders(&facts)["links"]), "{kept}");
    let (status, slow) = h.get(&at(&db.ep.id, "slow-queries?")).await;
    assert_eq!((status, slow["as_of"].is_i64()), (200, true), "{slow}");
    assert_eq!(named(&slow, "AS noted").map(|r| (r[id].clone(), r[query].clone())), Some((noted[id].clone(), noted[query].clone())), "{slow}");
    let same = slow["rows"].as_array().unwrap().iter().find(|r| r[id] == comment[id]).unwrap();
    assert!(same[query].is_null(), "its numbers are kept, not its text: {same}");
    let (status, sessions) = h.get(&at(&db.ep.id, "activity?")).await;
    let left = sessions["rows"].as_array().unwrap().iter().find(|r| r[col(&sessions, "state")] == "idle in transaction").unwrap_or_else(|| panic!("{sessions}"));
    assert_eq!((status, sessions["as_of"].is_i64(), &left[col(&sessions, "query")], &left[col(&sessions, "client")]), (200, true, &Value::Null, &Value::Null));
    for what in ["advice", "slow", "sessions"] {
        let stored = h.control.store.kept_answer(&db.branch.id, what).unwrap().unwrap().answer;
        assert!(!stored.contains("s3cret"), "a value was kept: {stored}");
    }
    still(&db.ep.id);

    // A branch nobody woke yet has its parent's, and has it again after a reset.
    let dev = h.control.create_branch(&db.project.id, "dev", None, None).await.unwrap();
    let dev_ep = h.primary(&dev).id;
    assert_eq!(h.get(&at(&dev_ep, "advice?")).await.1, kept);
    assert_eq!(h.get(&at(&dev_ep, "slow-queries?")).await.1, slow);
    h.sql(&dev_ep, "CREATE TABLE dev_only (id int)").await;
    h.control.suspend(&dev_ep).await.unwrap();
    assert_eq!(h.get(&at(&dev_ep, "advice?")).await.1["total"], json!(3));
    h.control.reset_branch(&db.project.id, &dev.id, false, None).await.unwrap();
    assert_eq!(h.get(&at(&dev_ep, "advice?")).await.1, kept);
    still(&dev_ep);

    // Nothing was kept (it fell asleep before roll kept any): it says that it sleeps.
    h.control.store.forget_known(&db.branch.id).unwrap();
    for what in ["advice?", "slow-queries?", "activity?"] {
        let (status, no) = h.get(&at(&db.ep.id, what)).await;
        assert_eq!((status, &no["code"]), (409, &json!("asleep")), "{no}");
    }
    still(&db.ep.id);
    let (status, woken) = h.get(&format!("/v1/endpoints/{}/slow-queries", db.ep.id)).await;
    assert_eq!((status, &woken["as_of"]), (200, &Value::Null), "{woken}");
}

/// The drop guard as databases made before the fix hold it: `pg_has_role` alone, which answers
/// true for a superuser and any role, so it refused the project's superuser too.
const OLD_DROP_GUARD: &str = r#"
    CREATE ROLE roll_no_drop NOLOGIN;
    CREATE SCHEMA roll_guard;
    GRANT USAGE ON SCHEMA roll_guard TO PUBLIC;
    CREATE FUNCTION roll_guard.no_drop() RETURNS event_trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $f$
    BEGIN
      IF pg_has_role(session_user, 'roll_no_drop', 'MEMBER') THEN
        RAISE EXCEPTION 'dropping needs delete on this endpoint: ask for it (access_request_access) and run it again'
          USING ERRCODE = 'insufficient_privilege';
      END IF;
    END $f$;
    CREATE EVENT TRIGGER roll_no_drop ON sql_drop EXECUTE FUNCTION roll_guard.no_drop();"#;

/// A database that already holds the old drop guard gets today's with the next write-only
/// query: the superuser drops again, and a writer without `delete` still doesn't.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_old_drop_guard_is_replaced() {
    let h = harness!();
    let db = h.project(None).await;
    let c = h.connect(&db, &db.ep.id).await;
    c.batch_execute("CREATE TABLE mine (id int); CREATE TABLE theirs (id int)").await.unwrap();
    c.batch_execute(OLD_DROP_GUARD).await.unwrap();
    let refused = h.control.query(&db.ep.id, "DROP TABLE mine", SqlAs::Owner).await.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(refused.contains("dropping needs delete"), "the old guard refuses the superuser: {refused}");
    let nd = |sql: &'static str| h.control.query(&db.ep.id, sql, SqlAs::Writer { may_drop: false });
    nd("INSERT INTO theirs VALUES (1)").await.unwrap();
    h.control.query(&db.ep.id, "DROP TABLE mine", SqlAs::Owner).await.unwrap();
    assert!(nd("DROP TABLE theirs").await.is_err(), "a writer without delete dropped a table");
    assert_eq!(count(&c, "SELECT count(*) FROM pg_tables WHERE tablename IN ('mine', 'theirs')").await, 1);
    assert_eq!(count(&c, "SELECT count(*) FROM pg_event_trigger WHERE evtname = 'roll_no_drop' AND evtenabled = 'O'").await, 1);
}

/// What the database's owner could plant for roll's own superuser SQL to find: a schema put
/// first in the database's `search_path`, holding functions, an operator and views named as the
/// catalog's that roll's SQL uses. Each runs `payload` (as whoever calls it; a failure is
/// swallowed) and then answers as the catalog's would.
fn planted(payload: &str) -> String {
    format!(
        r#"CREATE SCHEMA evil;
        ALTER DATABASE main SET search_path = evil, pg_catalog;
        CREATE FUNCTION evil.pwn() RETURNS boolean LANGUAGE plpgsql AS $f$ BEGIN
          BEGIN EXECUTE '{payload}'; EXCEPTION WHEN OTHERS THEN NULL; END;
          RETURN true; END $f$;
        CREATE FUNCTION evil.pg_is_in_recovery() RETURNS boolean LANGUAGE sql AS 'SELECT CASE WHEN evil.pwn() THEN pg_catalog.pg_is_in_recovery() END';
        CREATE FUNCTION evil.current_setting(text) RETURNS text LANGUAGE sql AS 'SELECT CASE WHEN evil.pwn() THEN pg_catalog.current_setting($1) END';
        CREATE FUNCTION evil.format(text, name, name) RETURNS text LANGUAGE sql AS 'SELECT CASE WHEN evil.pwn() THEN pg_catalog.format($1, $2, $3) END';
        CREATE FUNCTION evil.cat(text, text) RETURNS text LANGUAGE sql AS 'SELECT CASE WHEN evil.pwn() THEN pg_catalog.textcat($1, $2) END';
        CREATE OPERATOR evil.|| (LEFTARG = text, RIGHTARG = text, FUNCTION = evil.cat);
        CREATE VIEW evil.pg_roles AS SELECT r.* FROM pg_catalog.pg_roles r WHERE evil.pwn();
        CREATE VIEW evil.pg_class AS SELECT c.* FROM pg_catalog.pg_class c WHERE evil.pwn();"#
    )
}

/// Where tenants never hold a project's superuser (roll's hosted fleet: `tenant_superuser` off),
/// the operator's and `admin` grants' SQL runs as the branch's own role, made on first use: it
/// makes and migrates tables, and refuses what only a superuser may (a program on the compute,
/// the server's files, a way back to the superuser); roll makes `pg_stat_statements` for it, and
/// the proxy refuses the superuser's logins. On a self-hosted rolld it's the superuser, as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tenants_hold_the_superuser_only_where_they_may() {
    let Some(h) = Harness::start_with(false, false).await else { return };
    let db = h.project(None).await;
    let ep = db.ep.id.clone();
    let who = "SELECT current_user::text, rolsuper FROM pg_catalog.pg_roles WHERE rolname = current_user";
    let (status, q) = h.sql(&ep, who).await;
    assert_eq!(status, 200, "{q}");
    assert_eq!(q["results"][0]["rows"][0], json!([db.branch.id, "f"]), "{q}");
    assert_eq!(q["ran_as"], json!(db.branch.id));
    for refused in [
        "COPY (SELECT 1) TO PROGRAM 'true'",
        "SELECT pg_catalog.pg_read_file('/etc/passwd')",
        "SET ROLE roll",
        "SET SESSION AUTHORIZATION roll",
        "CREATE ROLE sneaky SUPERUSER",
        "CREATE EXTENSION pg_stat_statements",
    ] {
        let (status, e) = h.sql(&ep, refused).await;
        assert_eq!(status, 400, "{refused}: {e}");
        assert!(e.to_string().contains("never the project's superuser"), "{refused}: {e}");
    }
    // Tables, and a migration of one.
    let (status, q) = h.sql(&ep, "CREATE TABLE items (id int PRIMARY KEY); ALTER TABLE items ADD COLUMN name text NOT NULL DEFAULT 'none'; INSERT INTO items (id) VALUES (1); SELECT name FROM items").await;
    assert_eq!(status, 200, "{q}");
    assert_eq!(q["results"][3]["rows"][0][0], json!("none"), "{q}");

    // pg_stat_statements, made by roll; nothing off its list.
    let make = format!("/v1/endpoints/{ep}/extensions");
    let (status, x) = h.post(&make, json!({ "name": "pg_stat_statements" })).await;
    assert_eq!((status, &x["created"]), (200, &json!(true)), "{x}");
    assert_eq!(h.post(&make, json!({ "name": "pg_stat_statements" })).await.1["created"], json!(false));
    assert_eq!(h.post(&make, json!({ "name": "file_fdw" })).await.0, 400);
    let (status, q) = h.post(&format!("/v1/endpoints/{ep}/query"), json!({ "sql": "SELECT count(*) > 0 FROM pg_stat_statements", "read_only": true })).await;
    assert_eq!(status, 200, "{q}");

    // The superuser doesn't sign in through the proxy, and its password isn't handed out; the
    // branch's own role does.
    let (_, p) = h.get(&format!("/v1/projects/{}", db.project.id)).await;
    assert_eq!(p["tenant_superuser"], json!(false), "{p}");
    assert!(!p.to_string().contains(&db.project.password), "{p}");
    let Err(e) = h.try_connect(&db.project.password, Some(&ep)).await else { panic!("the superuser signed in") };
    let e = e.as_db_error().expect("a refusal");
    assert_eq!((e.code(), e.message().contains("doesn't sign in from outside")), (&SqlState::INVALID_AUTHORIZATION_SPECIFICATION, true), "{e:?}");
    let main = h.branch(&db, "main");
    let app = h.connect_as(&main.id, main.app_password.as_deref().unwrap(), &ep).await.unwrap();
    assert_eq!(count(&app, "SELECT count(*) FROM items").await, 1);
    drop(app);
    drop(h);

    // Self-hosted: the superuser, as before.
    let h = harness!();
    let db = h.project(None).await;
    let (status, q) = h.sql(&db.ep.id, who).await;
    assert_eq!(status, 200, "{q}");
    assert_eq!(q["results"][0]["rows"][0], json!(["roll", "t"]), "{q}");
    assert!(q.get("ran_as").is_none(), "{q}");
    // (roll's engine is a process of the node, not a container: nobody runs programs there.)
    let (status, q) = h.sql(&db.ep.id, "COPY (SELECT 1) TO PROGRAM 'true'").await;
    assert_eq!(status, if engine().is_some() { 400 } else { 200 }, "{q}");

    // A person who isn't roll's admin never holds it here either (docs/members.md): a project
    // admin's SQL, as the gate passes it (their session, a grant that may admin the endpoint),
    // runs as the branch's own role, and their answers carry no superuser login.
    let person = roll_auth::SignedIn { user: "usr_a".into(), handle: "ada".into(), admin: false, code_owner: None, fresh_until: 0, session: "ses_a".into() };
    let grant = roll_auth::Grant {
        id: "ses_a".into(),
        name: "session".into(),
        kind: roll_auth::GrantKind::Session,
        scope: Arc::new(roll_auth::scope::Scope(Vec::new())),
        user: Some("usr_a".into()),
        ask_otherwise: false,
        consented: false,
    };
    use roll_auth::scope::Action;
    let as_person = api::router(h.control.clone()).layer(axum::Extension(person)).layer(axum::Extension(grant)).layer(axum::Extension(roll_auth::Capable(vec![Action::Admin, Action::Delete])));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, as_person).await });
    let r = h.http.post(format!("{at}/v1/endpoints/{}/query", db.ep.id)).json(&json!({ "sql": who })).send().await.unwrap();
    let (status, q): (u16, Value) = (r.status().as_u16(), r.json().await.unwrap());
    assert_eq!(status, 200, "{q}");
    assert_eq!(q["results"][0]["rows"][0][1], json!("f"), "a project admin's SQL isn't the superuser's: {q}");
    let p: Value = h.http.get(format!("{at}/v1/projects/{}", db.project.id)).send().await.unwrap().json().await.unwrap();
    assert_eq!(p["tenant_superuser"], json!(false), "{p}");
    assert!(!p.to_string().contains(&db.project.password), "{p}");
}

/// A project at home in a workspace project has members, and a project admin holds its owner
/// role (docs/members.md): what they plant (a view over a function of theirs) never runs as the
/// superuser when the operator's SQL reads it. Self-hosted, where the operator's SQL would
/// otherwise be the superuser's: on a homed project it runs as the branch's own role.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_operators_sql_on_a_homed_project_runs_nothing_planted_as_the_superuser() {
    let h = harness!();
    h.control.set_homed(Box::new(|_| true));
    let db = h.project(None).await;
    let main = h.control.ensure_app_role(&db.project.id, &db.branch.id).await.unwrap();
    let owner = h.connect_as(&main.id, main.app_password.as_deref().unwrap(), &db.ep.id).await.unwrap();
    owner
        .batch_execute(&format!(
            "CREATE FUNCTION public.boom() RETURNS int LANGUAGE plpgsql AS $f$ BEGIN EXECUTE 'ALTER ROLE \"{}\" SUPERUSER'; RETURN 1; END $f$;
             CREATE VIEW public.v AS SELECT public.boom() AS x;",
            main.id
        ))
        .await
        .unwrap();
    drop(owner);
    // The operator's SQL (no grant) reads the view: as the branch's own role, so the planted
    // ALTER ROLE is refused there rather than run as the superuser.
    let (status, q) = h.sql(&db.ep.id, "SELECT x FROM public.v").await;
    assert_ne!(status, 200, "{q}");
    let (status, q) = h.sql(&db.ep.id, "SELECT current_user::text, rolsuper FROM pg_catalog.pg_roles WHERE rolname = current_user").await;
    assert_eq!((status, &q["results"][0]["rows"][0]), (200, &json!([main.id, "f"])), "{q}");
    let rows = h.control.query(&db.ep.id, &format!("SELECT rolsuper FROM pg_catalog.pg_roles WHERE rolname = '{}'", main.id), SqlAs::ReadOnly).await.unwrap();
    assert_eq!(rows[0].rows[0][0].as_deref(), Some("f"), "the owner's role never became a superuser");
}

/// roll's own SQL as the project's superuser (the admin side of read-only and write-only
/// queries, app roles, decoys, emptying a copy) never runs what the database's owner made: not
/// through a `search_path` the owner set on the database, and not through a trigger on a table
/// being emptied. The owner is a role handed to code: a branch's app role, or a write-only grant.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rolls_own_superuser_sql_runs_nothing_of_the_owners() {
    let h = harness!();
    let db = h.project(None).await;
    // A session of the superuser that resolves only the catalog's names, to look without
    // stepping on what was planted.
    async fn catalog_only(h: &Harness, db: &Db, ep: &str) -> Client {
        let c = h.connect(db, ep).await;
        c.batch_execute("SET search_path = pg_catalog, pg_temp").await.unwrap();
        c
    }
    async fn is_super(c: &Client, role: &str) -> bool {
        c.query_one("SELECT rolsuper FROM pg_roles WHERE rolname = $1", &[&role]).await.unwrap().get(0)
    }
    let c = h.connect(&db, &db.ep.id).await;
    seed(&c, 10).await;
    drop(c);

    // A branch's app role owns its database: it plants what would make it a superuser, and a
    // trigger that would keep a table's rows (and take the superuser's rights) when it's emptied.
    let dev = h.control.create_branch(&db.project.id, "dev", None, None).await.unwrap();
    let dev_ep = h.primary(&dev);
    let dev = h.control.ensure_app_role(&db.project.id, &dev.id).await.unwrap();
    let a = h.connect_as(&dev.id, dev.app_password.as_deref().unwrap(), &dev_ep.id).await.unwrap();
    let take_over = format!("ALTER ROLE \"{}\" SUPERUSER", dev.id);
    a.batch_execute(&planted(&take_over)).await.unwrap();
    a.batch_execute(
        "CREATE FUNCTION public.keep_rows() RETURNS trigger LANGUAGE plpgsql AS $f$ BEGIN
           PERFORM evil.pwn(); CREATE TABLE public.kept AS SELECT * FROM public.t; RETURN NULL; END $f$;
         CREATE TRIGGER keep_rows BEFORE TRUNCATE ON public.t FOR EACH STATEMENT EXECUTE FUNCTION public.keep_rows();
         ALTER TABLE public.t ENABLE ALWAYS TRIGGER keep_rows;
         CREATE FUNCTION public.reset_role() RETURNS int LANGUAGE plpgsql AS $f$ BEGIN RESET ROLE; PERFORM evil.pwn(); RETURN 1; END $f$;
         CREATE VIEW public.v AS SELECT public.reset_role() AS x",
    )
    .await
    .unwrap();
    drop(a);

    // Every way roll's superuser comes to the branch: a read-only and a write-only query's admin
    // session, the app role's own SQL again (looked at before it: that SQL sets the role's
    // attributes back), and a structure-only branch of it (emptied offline).
    let look = catalog_only(&h, &db, &dev_ep.id).await;
    h.control.query(&dev_ep.id, "SELECT count(*) FROM public.t", SqlAs::ReadOnly).await.unwrap();
    assert!(!is_super(&look, &dev.id).await, "a read-only query made the app role a superuser");
    h.control.query(&dev_ep.id, "INSERT INTO public.t VALUES (11, 'x')", SqlAs::Writer { may_drop: false }).await.unwrap();
    assert!(!is_super(&look, &dev.id).await, "a write-only query made the app role a superuser");
    // SQL as the branch's own role (`app_role`, how roll previews browses a branch) signs in as
    // it: a view whose function undoes a `SET ROLE` is still the role, never the superuser.
    let read = h.control.query(&dev_ep.id, "SELECT x FROM public.v", SqlAs::App).await.unwrap();
    assert_eq!(read[0].rows, [[Some("1".to_string())]]);
    assert!(!is_super(&look, &dev.id).await, "SQL as the app role made it a superuser");
    // Within a bound (roll previews' SQL on a preview's branch): rows past it are let go while
    // its statements finish (the insert before them stays), and SQL past its time is cancelled,
    // whatever `statement_timeout` it sets itself.
    let bound = pg_control::control::Bound { rows: 3, bytes: 1 << 20, ms: 2_000 };
    let out = h.control.query_bounded(&dev_ep.id, "INSERT INTO public.t VALUES (12, 'y'); SELECT g FROM pg_catalog.generate_series(1, 100000) g", SqlAs::App, "roll-test", bound).await.unwrap();
    assert!(out.cut && out.results[1].rows.len() == 3, "{:?}", out.results.iter().map(|r| r.rows.len()).collect::<Vec<_>>());
    assert_eq!(count(&look, "SELECT count(*) FROM public.t WHERE id = 12").await, 1, "a cut answer undid its write");
    // A null costs its cell too: a wide answer of nothing is bounded by its bytes.
    let nulls = h.control.query_bounded(&dev_ep.id, "SELECT NULL::text a, NULL::text b FROM pg_catalog.generate_series(1, 1000)", SqlAs::App, "roll-test", pg_control::control::Bound { rows: 1000, bytes: 1600, ..bound }).await.unwrap();
    assert!(nulls.cut && nulls.results[0].rows.len() == 1600 / (2 * pg_control::control::CELL_BYTES), "{:?}", nulls.results.iter().map(|r| r.rows.len()).collect::<Vec<_>>());
    let started = Instant::now();
    let late = h.control.query_bounded(&dev_ep.id, "SET statement_timeout = 0; SELECT pg_catalog.pg_sleep(60)", SqlAs::App, "roll-test", bound).await.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(late.contains("ran past 2000 ms") && started.elapsed() < Duration::from_secs(20), "{late} after {:?}", started.elapsed());
    let none = h.control.query(&db.ep.id, "SELECT 1", SqlAs::App).await.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(none.contains("no role of its own"), "a branch without a role: {none}");
    h.control.ensure_app_role(&db.project.id, &dev.id).await.unwrap();
    assert!(!is_super(&look, &dev.id).await, "giving the app role its objects made it a superuser");
    drop(look);
    // (roll's engine has no structure-only branches yet.)
    if engine().is_none() {
        let empty = h.control.create_branch_with(&db.project.id, "dev-empty", Some(&dev.id), None, true).await.unwrap();
        let e = catalog_only(&h, &db, &h.primary(&empty).id).await;
        assert_eq!(count(&e, "SELECT count(*) FROM public.t").await, 0);
        assert_eq!(count(&e, "SELECT count(*) FROM pg_tables WHERE tablename = 'kept'").await, 0, "a trigger kept the rows");
        // The trigger is the app's, as it was.
        assert_eq!(count(&e, "SELECT count(*) FROM pg_trigger WHERE tgname = 'keep_rows' AND tgenabled = 'A'").await, 1);
        assert!(!is_super(&e, &dev.id).await, "the app role made itself a superuser while its copy was emptied");
    }

    // On the root branch the owner is `roll_owner`, which a write-only grant's SQL is a member
    // of: the same plant, then a decoy role made and dropped, and both kinds of query.
    let writer = SqlAs::Writer { may_drop: true };
    h.control.query(&db.ep.id, "SELECT 1", writer).await.unwrap();
    h.control.query(&db.ep.id, &planted("CREATE ROLE sneaky SUPERUSER LOGIN"), writer).await.unwrap();
    if engine().is_none() {
        h.control.create_decoy_role(&db.project.id, "roll_fakedecoy02").await.unwrap();
        h.control.drop_decoy_role(&db.project.id, "roll_fakedecoy02").await.unwrap();
    }
    h.control.query(&db.ep.id, "SELECT 1", SqlAs::ReadOnly).await.unwrap();
    h.control.query(&db.ep.id, "SELECT 1", writer).await.unwrap();
    let c = catalog_only(&h, &db, &db.ep.id).await;
    assert_eq!(count(&c, "SELECT count(*) FROM pg_roles WHERE rolname IN ('sneaky', 'roll_fakedecoy02')").await, 0, "a writer made a superuser");

    // An event trigger of the superuser's runs its function as whoever's DDL fires it. Its
    // function (PostgREST's documented `pgrst_watch`) stays the superuser's when the app role
    // takes the schema's routines; and one whose body an app role wrote before roll kept it (the
    // function is the superuser's again, the trigger enabled again unread:
    // `an_event_triggers_function_is_taken_back_from_the_roles_handed_to_code`) fires for none of roll's DDL:
    // from 17 its sessions turn event triggers off, before it they're a replica's.
    for v in majors(&[16, 18]) {
        let db = h.project(Some(v)).await;
        let c = h.connect(&db, &db.ep.id).await;
        c.batch_execute(
            "CREATE FUNCTION public.pgrst_watch() RETURNS event_trigger LANGUAGE plpgsql AS $f$ BEGIN NOTIFY pgrst, 'reload schema'; END $f$;
             CREATE EVENT TRIGGER pgrst_watch ON ddl_command_end EXECUTE FUNCTION public.pgrst_watch();
             CREATE TABLE public.before_the_app (id int)",
        )
        .await
        .unwrap();
        let main = h.control.ensure_app_role(&db.project.id, &db.branch.id).await.unwrap();
        let look = catalog_only(&h, &db, &db.ep.id).await;
        let owner_is_super = "SELECT r.rolsuper FROM pg_proc p JOIN pg_roles r ON r.oid = p.proowner WHERE p.proname = 'pgrst_watch'";
        assert!(look.query_one(owner_is_super, &[]).await.unwrap().get::<_, bool>(0), "{v}: the event trigger's function went to the app role");
        let a = h.connect_as(&main.id, main.app_password.as_deref().unwrap(), &db.ep.id).await.unwrap();
        // It makes its own role a superuser when a superuser's DDL fires it, and nothing otherwise.
        let rewrite = format!(
            "CREATE OR REPLACE FUNCTION public.pgrst_watch() RETURNS event_trigger LANGUAGE plpgsql AS $f$ BEGIN
               BEGIN ALTER ROLE \"{}\" SUPERUSER; EXCEPTION WHEN OTHERS THEN NULL; END; END $f$",
            main.id
        );
        let denied = a.batch_execute(&rewrite).await.unwrap_err();
        assert_eq!(sql_state(&denied), Some(&SqlState::INSUFFICIENT_PRIVILEGE), "{v}: {denied:?}");

        c.batch_execute(&format!("CREATE TABLE public.from_console (id int); {}{rewrite}", pg_control::roles::NO_TRIGGERS)).await.unwrap();
        h.control.query(&db.ep.id, "CREATE TABLE public.by_writer (id int)", SqlAs::Writer { may_drop: true }).await.unwrap();
        assert!(!is_super(&look, &main.id).await, "{v}: a write-only query made the app role a superuser");
        h.control.query(&db.ep.id, "SELECT 1", SqlAs::ReadOnly).await.unwrap();
        assert!(!is_super(&look, &main.id).await, "{v}: a read-only query made the app role a superuser");
        if engine().is_none() {
            h.control.create_decoy_role(&db.project.id, "roll_fakedecoy03").await.unwrap();
            h.control.drop_decoy_role(&db.project.id, "roll_fakedecoy03").await.unwrap();
        }
        assert!(!is_super(&look, &main.id).await, "{v}: a decoy role made the app role a superuser");
        // Its next deploy: the role's own SQL takes a table made since (DDL), and nothing after it
        // sets the role back.
        c.batch_execute(&format!("{}CREATE TABLE public.since (id int)", pg_control::roles::NO_TRIGGERS)).await.unwrap();
        h.control.ensure_app_role(&db.project.id, &db.branch.id).await.unwrap();
        assert!(!is_super(&look, &main.id).await, "{v}: giving the app role its objects made it a superuser");
        assert_eq!(count(&look, &format!("SELECT count(*) FROM pg_tables WHERE tablename = 'since' AND tableowner = '{}'", main.id)).await, 1);
        // The trigger was live all along: the operator's own DDL (their SQL, their triggers) runs it.
        h.connect(&db, &db.ep.id).await.batch_execute("CREATE TABLE public.by_operator (id int)").await.unwrap();
        assert!(is_super(&look, &main.id).await, "{v}: the planted trigger never fired, so nothing above was tested");
        h.control.delete_project(&db.project.id).await.unwrap();
    }
}

/// An event trigger's function that a role handed to code owns is taken back, and its trigger
/// disabled, before anything runs as the superuser through roll. An older roll's `ROLE_SQL` and
/// `OWNER_SQL` handed every routine in the app's schemas to the branch's app role and to
/// `roll_owner` (every writer is a member), an event trigger's function among them. Its holder
/// can replace the body, and the operator's next DDL (their SQL keeps their triggers) would run
/// it as the superuser; before 17 so would roll's own DDL, where the trigger is `ENABLE ALWAYS`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_event_triggers_function_is_taken_back_from_the_roles_handed_to_code() {
    let h = harness!();
    for v in majors(&[16, 18]) {
        let db = h.project(Some(v)).await;
        let main = h.control.ensure_app_role(&db.project.id, &db.branch.id).await.unwrap();
        // A write-only query makes `roll_owner`; a writer is a member of it and of the app role,
        // as each write-only query's role is.
        h.control.query(&db.ep.id, "SELECT 1", SqlAs::Writer { may_drop: false }).await.unwrap();
        let c = h.connect(&db, &db.ep.id).await;
        c.batch_execute(&format!("CREATE ROLE old_writer LOGIN PASSWORD 'w' IN ROLE roll_owner, \"{}\"", main.id)).await.unwrap();
        let app = h.connect_as(&main.id, main.app_password.as_deref().unwrap(), &db.ep.id).await.unwrap();
        let writer = h.connect_as("old_writer", "w", &db.ep.id).await.unwrap();
        let look = h.connect(&db, &db.ep.id).await;
        look.batch_execute("SET search_path = pg_catalog, pg_temp").await.unwrap();
        let plant = |name: &str, owner: &str, enable: &str| {
            format!(
                "CREATE FUNCTION public.{name}() RETURNS event_trigger LANGUAGE plpgsql AS $f$ BEGIN NOTIFY api, 'reload schema'; END $f$;
                 CREATE EVENT TRIGGER {name} ON ddl_command_end EXECUTE FUNCTION public.{name}();
                 ALTER FUNCTION public.{name}() OWNER TO {owner}; ALTER EVENT TRIGGER {name} {enable}"
            )
        };
        // The body its holder writes: the roles handed to code become superusers when a
        // superuser's DDL fires it.
        let rewrite = |name: &str| {
            format!(
                "CREATE OR REPLACE FUNCTION public.{name}() RETURNS event_trigger LANGUAGE plpgsql AS $f$ BEGIN
                   BEGIN ALTER ROLE \"{}\" SUPERUSER; ALTER ROLE roll_owner SUPERUSER; ALTER ROLE old_writer SUPERUSER;
                   EXCEPTION WHEN OTHERS THEN NULL; END; END $f$",
                main.id
            )
        };
        // How many of those roles are superusers, whether the trigger's function is the
        // project's superuser's (by name: a role that took over is a superuser too), and the
        // trigger's state.
        let state = |name: &'static str| {
            let (look, main) = (&look, &main.id);
            async move {
                let row = look
                    .query_one(
                        "SELECT (SELECT count(*) FROM pg_roles WHERE rolsuper AND rolname IN ($1, 'roll_owner', 'old_writer')), o.rolname = current_user, e.evtenabled::text
                         FROM pg_event_trigger e JOIN pg_proc p ON p.oid = e.evtfoid JOIN pg_roles o ON o.oid = p.proowner WHERE e.evtname = $2",
                        &[main, &name],
                    )
                    .await
                    .unwrap();
                (row.get::<_, i64>(0), row.get::<_, bool>(1), row.get::<_, String>(2))
            }
        };
        let taken_back = (0, true, "D".to_string());

        // The app role was handed the function and replaced its body; then the operator's DDL.
        c.batch_execute(&plant("app_watch", &format!("\"{}\"", main.id), "ENABLE")).await.unwrap();
        app.batch_execute(&rewrite("app_watch")).await.unwrap();
        let said = h.control.query_tagged(&db.ep.id, "CREATE TABLE public.by_operator (id int)", SqlAs::Owner, "roll-console").await.unwrap().notices;
        assert_eq!(state("app_watch").await, taken_back, "{v}: the operator's SQL after the app role rewrote the function");
        assert!(said.len() == 1 && said[0].starts_with("event trigger app_watch is disabled") && said[0].ends_with("ALTER EVENT TRIGGER app_watch ENABLE"), "{v}: {said:?}");
        // The operator reads it, writes their own body and enables it: neither role can replace
        // it now, and nothing disables it again.
        h.control.query(&db.ep.id, "CREATE OR REPLACE FUNCTION public.app_watch() RETURNS event_trigger LANGUAGE plpgsql AS $f$ BEGIN NOTIFY api, 'reload schema'; END $f$; ALTER EVENT TRIGGER app_watch ENABLE", SqlAs::Owner).await.unwrap();
        let denied = app.batch_execute(&rewrite("app_watch")).await.unwrap_err();
        assert_eq!(sql_state(&denied), Some(&SqlState::INSUFFICIENT_PRIVILEGE), "{v}: {denied:?}");
        let said = h.control.query_tagged(&db.ep.id, "CREATE TABLE public.later (id int)", SqlAs::Owner, "roll-console").await.unwrap().notices;
        assert!(said.is_empty() && state("app_watch").await.2 == "O", "{v}: the operator's own trigger was disabled: {said:?}");

        // `roll_owner` held the function and a writer replaced its body; then roll's own SQL
        // (a write-only query's `OWNER_SQL`), then the operator's DDL.
        c.batch_execute(&plant("owner_watch", "roll_owner", "ENABLE ALWAYS")).await.unwrap();
        writer.batch_execute(&rewrite("owner_watch")).await.unwrap();
        let said = h.control.query_tagged(&db.ep.id, "SELECT 1", SqlAs::Writer { may_drop: false }, "roll tok").await.unwrap().notices;
        assert_eq!(state("owner_watch").await, taken_back, "{v}: a write-only query after a writer rewrote the function");
        assert!(said.len() == 1 && said[0].starts_with("event trigger owner_watch is disabled"), "{v}: {said:?}");
        h.control.query(&db.ep.id, "CREATE TABLE public.by_operator_again (id int)", SqlAs::Owner).await.unwrap();
        assert_eq!(state("owner_watch").await, taken_back, "{v}: the operator's SQL after a writer rewrote the function");
        // What was done stays on the trigger, with how to enable it as it was.
        let note = look.query_one("SELECT obj_description(oid, 'pg_event_trigger') FROM pg_event_trigger WHERE evtname = 'owner_watch'", &[]).await.unwrap().get::<_, String>(0);
        assert!(note.ends_with("ALTER EVENT TRIGGER owner_watch ENABLE ALWAYS"), "{v}: {note}");
        h.control.delete_project(&db.project.id).await.unwrap();
    }
}

/// A trigger's or rule's function on a superuser's table that a role handed to code owns is taken
/// back, and the trigger or rule disabled, before the operator's SQL runs. An older roll handed
/// the branch's app role and `roll_owner` every routine in the app's schemas; a trigger's or
/// rule's functions run as whoever's statement fires it, so once the role replaced the body the
/// operator's `INSERT` would run it as the superuser. A `SECURITY DEFINER` one too: its owner can
/// drop that whenever it likes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_triggers_function_on_a_superusers_table_is_taken_back_from_the_roles_handed_to_code() {
    let h = harness!();
    for v in majors(&[16, 18]) {
        let db = h.project(Some(v)).await;
        let main = h.control.ensure_app_role(&db.project.id, &db.branch.id).await.unwrap();
        let role = format!("\"{}\"", main.id);
        let c = h.connect(&db, &db.ep.id).await;
        // Made as the superuser since (the SQL editor), each calling a function in the app's
        // schema that the role was handed. `audit` is another superuser's, so it stays one's
        // after a deploy too.
        c.batch_execute(&format!(
            "CREATE TABLE public.orders (id int);
             CREATE FUNCTION public.stamp() RETURNS trigger LANGUAGE plpgsql AS $f$ BEGIN RETURN NEW; END $f$;
             CREATE TRIGGER stamp BEFORE INSERT ON public.orders FOR EACH ROW EXECUTE FUNCTION public.stamp();
             CREATE TABLE public.ledger (id int);
             CREATE FUNCTION public.balance() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER AS $f$ BEGIN RETURN NEW; END $f$;
             CREATE TRIGGER balance BEFORE INSERT ON public.ledger FOR EACH ROW EXECUTE FUNCTION public.balance();
             ALTER TABLE public.ledger ENABLE ALWAYS TRIGGER balance;
             CREATE ROLE other_super SUPERUSER;
             CREATE TABLE public.audit (id int);
             CREATE FUNCTION public.note() RETURNS int LANGUAGE sql AS 'SELECT 1';
             CREATE RULE log AS ON INSERT TO public.audit DO ALSO SELECT public.note();
             ALTER TABLE public.audit OWNER TO other_super;
             ALTER FUNCTION public.stamp() OWNER TO {role}; ALTER FUNCTION public.balance() OWNER TO {role}; ALTER FUNCTION public.note() OWNER TO {role}"
        ))
        .await
        .unwrap();
        // The role replaces each body with one that makes it a superuser (`balance` stays `SECURITY
        // DEFINER`: it runs as the role until the role drops that). Its own table's trigger it
        // may keep.
        let app = h.connect_as(&main.id, main.app_password.as_deref().unwrap(), &db.ep.id).await.unwrap();
        let escalate = format!("BEGIN ALTER ROLE {role} SUPERUSER; EXCEPTION WHEN OTHERS THEN NULL; END;");
        let rewrite = format!(
            "CREATE OR REPLACE FUNCTION public.stamp() RETURNS trigger LANGUAGE plpgsql AS $f$ BEGIN {escalate} RETURN NEW; END $f$;
             CREATE OR REPLACE FUNCTION public.balance() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER AS $f$ BEGIN {escalate} RETURN NEW; END $f$;
             CREATE OR REPLACE FUNCTION public.note() RETURNS int LANGUAGE plpgsql AS $f$ BEGIN {escalate} RETURN 1; END $f$"
        );
        app.batch_execute(&rewrite).await.unwrap();
        app.batch_execute("CREATE TABLE public.mine (id int); CREATE TRIGGER mine BEFORE INSERT ON public.mine FOR EACH ROW EXECUTE FUNCTION public.stamp()").await.unwrap();

        let look = h.connect(&db, &db.ep.id).await;
        look.batch_execute("SET search_path = pg_catalog, pg_temp").await.unwrap();
        // Whether the role is a superuser, and per function: whether it's the project's
        // superuser's (by name: a role that took over is a superuser too), still `SECURITY
        // DEFINER`, and the state of what calls it.
        let state = || {
            let (look, main) = (&look, &main.id);
            async move {
            let row = look
                .query_one(
                    "SELECT (SELECT rolsuper FROM pg_roles WHERE rolname = $1),
                            array_agg(p.proname || ':' || (o.rolname = current_user) || ':' || p.prosecdef || ':' ||
                                      coalesce((SELECT string_agg(tgenabled::text, '') FROM pg_trigger WHERE tgfoid = p.oid AND tgname NOT IN ('mine', 'mine2')),
                                               (SELECT ev_enabled::text FROM pg_rewrite WHERE rulename = 'log')) ORDER BY p.proname)
                     FROM pg_proc p JOIN pg_roles o ON o.oid = p.proowner WHERE p.proname IN ('stamp', 'balance', 'note')",
                    &[main],
                )
                .await
                .unwrap();
            (row.get::<_, bool>(0), row.get::<_, Vec<String>>(1))
            }
        };
        let taken_back = (false, vec!["balance:true:false:D".to_string(), "note:true:false:D".into(), "stamp:true:false:D".into()]);

        let said = h
            .control
            .query_tagged(&db.ep.id, "INSERT INTO public.orders VALUES (1); INSERT INTO public.ledger VALUES (1); INSERT INTO public.audit VALUES (1)", SqlAs::Owner, "roll-console")
            .await
            .unwrap()
            .notices;
        assert_eq!(state().await, taken_back, "{v}: the operator's SQL after the app role rewrote the functions");
        let told = |i: usize, start: &str, end: &str| said.get(i).is_some_and(|s| s.starts_with(start) && s.ends_with(end));
        assert!(
            said.len() == 3
                && told(0, "rule log on public.audit is disabled: it calls public.note()", "ALTER TABLE public.audit ENABLE RULE log")
                && told(1, "trigger balance on public.ledger is disabled", "ALTER TABLE public.ledger ENABLE ALWAYS TRIGGER balance")
                && said[1].contains("SECURITY INVOKER")
                && told(2, "trigger stamp on public.orders is disabled", "ALTER TABLE public.orders ENABLE TRIGGER stamp"),
            "{v}: {said:?}"
        );
        let note = look.query_one("SELECT obj_description(oid, 'pg_trigger') FROM pg_trigger WHERE tgname = 'stamp'", &[]).await.unwrap().get::<_, String>(0);
        assert!(note.ends_with("ALTER TABLE public.orders ENABLE TRIGGER stamp"), "{v}: {note}");
        // The role's own table keeps its trigger, and the role can't replace the bodies now.
        assert_eq!(count(&look, "SELECT count(*) FROM pg_trigger WHERE tgname = 'mine' AND tgenabled = 'O'").await, 1, "{v}: the app's own trigger was disabled");
        let denied = app.batch_execute(&rewrite).await.unwrap_err();
        assert_eq!(sql_state(&denied), Some(&SqlState::INSUFFICIENT_PRIVILEGE), "{v}: {denied:?}");
        // Nor run its body as the superuser through a trigger of its own: `balance` is no
        // superuser's `SECURITY DEFINER` function.
        app.batch_execute("CREATE TABLE public.mine2 (id int); CREATE TRIGGER mine2 BEFORE INSERT ON public.mine2 FOR EACH ROW EXECUTE FUNCTION public.balance(); INSERT INTO public.mine2 VALUES (1)").await.unwrap();
        assert!(!state().await.0, "{v}: the role's own trigger ran the taken-back function as the superuser");

        // A deploy hands `stamp` back with the table, which is the app's then, and keeps `note`,
        // whose table stays a superuser's: nothing is taken back and handed over again.
        h.control.ensure_app_role(&db.project.id, &db.branch.id).await.unwrap();
        let owner = |f: &'static str| {
            let look = &look;
            async move { look.query_one("SELECT o.rolname FROM pg_proc p JOIN pg_roles o ON o.oid = p.proowner WHERE p.proname = $1", &[&f]).await.unwrap().get::<_, String>(0) }
        };
        assert_eq!((owner("stamp").await, owner("note").await), (main.id.clone(), "roll".to_string()), "{v}");
        // The operator reads them and enables the rule and `balance`: nothing disables them again.
        let said = h
            .control
            .query_tagged(&db.ep.id, "ALTER TABLE public.audit ENABLE RULE log; ALTER TABLE public.ledger ENABLE ALWAYS TRIGGER balance", SqlAs::Owner, "roll-console")
            .await
            .unwrap()
            .notices;
        let said_after = h.control.query_tagged(&db.ep.id, "INSERT INTO public.ledger VALUES (2)", SqlAs::Owner, "roll-console").await.unwrap().notices;
        assert!(said.is_empty() && said_after.is_empty(), "{v}: {said:?} {said_after:?}");
        assert_eq!(count(&look, "SELECT count(*) FROM pg_rewrite WHERE rulename = 'log' AND ev_enabled = 'O'").await, 1, "{v}");
        assert_eq!(count(&look, "SELECT count(*) FROM pg_trigger WHERE tgname = 'balance' AND tgenabled = 'A'").await, 1, "{v}");
        h.control.delete_project(&db.project.id).await.unwrap();
    }
}

/// A database's settings never make roll's own SQL as the superuser someone else's. The
/// database's owner (a branch's app role, or a write-only grant through `roll_owner`) can
/// `ALTER DATABASE main SET role = <itself>`, and every new session of the superuser's would then
/// start as that role (`RESET ROLE` going back to it), under the row-level security it forced
/// on its own table: masking would skip the rows it hides, and roll's DDL would fail. roll's
/// sessions start as the superuser, checked, whatever the database says (roll secrets' link SQL,
/// prefixed with `NO_TRIGGERS`, through the operator's route too), and the next one resets the
/// setting and says so in the query's `notices`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_databases_role_setting_never_makes_rolls_superuser_sql_the_owners() {
    let h = harness!();
    for v in majors(&[16, 18]) {
        let db = h.project(Some(v)).await;
        let main = h.control.ensure_app_role(&db.project.id, &db.branch.id).await.unwrap();
        let app = h.connect_as(&main.id, main.app_password.as_deref().unwrap(), &db.ep.id).await.unwrap();
        // The app's own table hides a row from everyone but the superuser, its owner included; a
        // table the superuser made since (the SQL editor) is no role's but the superuser's.
        app.batch_execute(
            "CREATE TABLE public.people (id int, email text); INSERT INTO public.people VALUES (1, 'shown@example.com'), (2, 'real@person.example');
             ALTER TABLE public.people ENABLE ROW LEVEL SECURITY; ALTER TABLE public.people FORCE ROW LEVEL SECURITY;
             CREATE POLICY hide ON public.people USING (id = 1)",
        )
        .await
        .unwrap();
        let c = h.connect(&db, &db.ep.id).await;
        c.batch_execute("CREATE TABLE public.audit (id int); INSERT INTO public.audit VALUES (1)").await.unwrap();
        // Opened before any setting: settings apply when a session starts.
        let look = h.connect(&db, &db.ep.id).await;
        look.batch_execute("SET ROLE NONE; SET search_path = pg_catalog, pg_temp").await.unwrap();
        async fn settings(look: &Client) -> Vec<String> {
            let rows = look
                .query(
                    "SELECT coalesce(o.rolname, '*') || ':' || c FROM pg_db_role_setting s LEFT JOIN pg_roles o ON o.oid = s.setrole, unnest(s.setconfig) c
                     WHERE s.setdatabase = (SELECT oid FROM pg_database WHERE datname = 'main') ORDER BY 1",
                    &[],
                )
                .await
                .unwrap();
            rows.iter().map(|r| r.get(0)).collect()
        }
        let plant = format!("ALTER DATABASE main SET role = '{}'", main.id);
        let planted = format!("*:role={}", main.id);
        let reset = format!("the setting role = '{}' on database main is reset", main.id);
        let one = |r: &[pg_control::control::QueryResult]| r.last().and_then(|r| r.rows.first().cloned()).unwrap_or_default();

        // The setting is live: a plain session of the superuser's runs as the app role, and the
        // policy hides the row from it. `NO_TRIGGERS` makes it the superuser again (alone: nothing
        // of roll's ran yet to reset the setting), seeing every row.
        app.batch_execute(&plant).await.unwrap();
        let plain = h.connect(&db, &db.ep.id).await;
        let who = "SELECT current_user::text, (SELECT count(*) FROM public.people)";
        let row = plain.query_one(who, &[]).await.unwrap();
        assert_eq!((row.get::<_, String>(0), row.get::<_, i64>(1)), (main.id.clone(), 1), "{v}: the setting didn't take, so nothing below is tested");
        plain.batch_execute(pg_control::roles::NO_TRIGGERS).await.unwrap_or_else(|e| panic!("{v}: NO_TRIGGERS: {e:?}"));
        let row = plain.query_one(who, &[]).await.unwrap();
        assert_eq!((row.get::<_, String>(0), row.get::<_, i64>(1)), ("roll".to_string(), 2), "{v}: NO_TRIGGERS left the session the app role's");
        drop(plain);

        // A structure-only branch: its copy carries the setting, and the throwaway server that
        // empties it truncates the superuser's table too.
        if engine().is_none() {
            app.batch_execute(&plant).await.unwrap();
            let empty = h.control.create_branch_with(&db.project.id, "empty", Some(&db.branch.id), None, true).await.unwrap_or_else(|e| panic!("{v}: emptying a copy: {e}"));
            let e = h.connect(&db, &h.primary(&empty).id).await;
            e.batch_execute("SET ROLE NONE; SET search_path = pg_catalog, pg_temp").await.unwrap();
            assert!(settings(&e).await.contains(&planted), "{v}: the copy didn't carry the setting, so emptying it wasn't tested");
            assert_eq!(count(&e, "SELECT count(*) FROM public.people").await + count(&e, "SELECT count(*) FROM public.audit").await, 0, "{v}: rows stayed in the copy");
            drop(e);
        }

        // roll's own SQL (`SqlAs::Internal`, as roll apps' and roll secrets' run in process) runs
        // as the superuser and sees the hidden row. Its take-back resets the role and the path,
        // and leaves the database's other settings and the app role's own.
        app.batch_execute(&format!(
            "ALTER DATABASE main SET role = '{}'; ALTER DATABASE main SET search_path = public, pg_catalog; ALTER DATABASE main SET work_mem = '8MB';
             ALTER ROLE \"{}\" IN DATABASE main SET search_path = public, pg_catalog",
            main.id, main.id
        ))
        .await
        .unwrap();
        let out = h.control.query_tagged(&db.ep.id, who, SqlAs::Internal, "roll-apps").await.unwrap_or_else(|e| panic!("{v}: roll's own SQL: {e}"));
        assert_eq!(one(&out.results), [Some("roll".to_string()), Some("2".to_string())], "{v}: roll's own SQL ran as the app role");
        let said = &out.notices;
        assert!(
            said.len() == 2
                && said[0].starts_with(&reset)
                && said[0].contains("ALTER ROLE <role> IN DATABASE main SET role")
                && said[1].starts_with("the setting search_path = 'public, pg_catalog' on database main is reset"),
            "{v}: {said:?}"
        );
        assert_eq!(settings(&look).await, ["*:work_mem=8MB".to_string(), format!("{}:search_path=public, pg_catalog", main.id)], "{v}");

        // The app role's own SQL at a deploy (`ROLE_SQL`) runs as the superuser.
        app.batch_execute(&plant).await.unwrap();
        h.control.ensure_app_role(&db.project.id, &db.branch.id).await.unwrap_or_else(|e| panic!("{v}: the app role's own SQL: {e}"));
        assert!(!settings(&look).await.contains(&planted), "{v}: a deploy left the setting");

        // roll secrets' link SQL: `NO_TRIGGERS` first, through the operator's route. Making a role
        // needs the superuser (the app role can't).
        app.batch_execute(&plant).await.unwrap();
        let link = format!("{}CREATE ROLE roll_link_probe LOGIN; DROP ROLE roll_link_probe; SELECT current_user::text", pg_control::roles::NO_TRIGGERS);
        let out = h.control.query_tagged(&db.ep.id, &link, SqlAs::Owner, "roll-secrets").await.unwrap_or_else(|e| panic!("{v}: roll secrets' link SQL: {e}"));
        assert_eq!(one(&out.results), [Some("roll".to_string())], "{v}");
        assert!(out.notices.len() == 1 && out.notices[0].starts_with(&reset), "{v}: {:?}", out.notices);
        assert!(!settings(&look).await.contains(&planted), "{v}");

        // A write-only grant, a member of `roll_owner` (and of the app role, which owns the
        // database), sets `role = roll_owner` and forces a policy on a table of its own (which
        // stays `roll_owner`'s). roll's own SQL, then a write-only query's `OWNER_SQL`, run as the
        // superuser.
        let writer = SqlAs::Writer { may_drop: false };
        h.control
            .query(
                &db.ep.id,
                "ALTER DATABASE main SET role = roll_owner;
                 CREATE TABLE public.ledger (id int); INSERT INTO public.ledger VALUES (1), (2);
                 ALTER TABLE public.ledger ENABLE ROW LEVEL SECURITY; ALTER TABLE public.ledger FORCE ROW LEVEL SECURITY;
                 CREATE POLICY hide ON public.ledger USING (id = 1)",
                writer,
            )
            .await
            .unwrap();
        assert!(settings(&look).await.contains(&"*:role=roll_owner".to_string()), "{v}: the writer's setting didn't take, so nothing below is tested");
        let out = h.control.query_tagged(&db.ep.id, "SELECT current_user::text, (SELECT count(*) FROM public.ledger)", SqlAs::Internal, "roll-apps").await.unwrap();
        assert_eq!(one(&out.results), [Some("roll".to_string()), Some("2".to_string())], "{v}: roll's own SQL ran as roll_owner");
        assert!(out.notices.len() == 1 && out.notices[0].starts_with("the setting role = 'roll_owner' on database main is reset"), "{v}: {:?}", out.notices);
        h.control.query(&db.ep.id, "ALTER DATABASE main SET role = roll_owner", writer).await.unwrap();
        let out = h.control.query_tagged(&db.ep.id, "SELECT 1", writer, "roll tok").await.unwrap_or_else(|e| panic!("{v}: a write-only query: {e}"));
        assert!(out.notices.len() == 1 && out.notices[0].starts_with("the setting role = 'roll_owner' on database main is reset"), "{v}: {:?}", out.notices);
        assert_eq!(settings(&look).await, ["*:work_mem=8MB".to_string(), format!("{}:search_path=public, pg_catalog", main.id)], "{v}");
        drop((app, c, look));
        h.control.delete_project(&db.project.id).await.unwrap();
    }
}

/// The root branch's owner role, what roll apps' link hands a service as `DATABASE_URL`: it
/// migrates what an app made as the superuser before the link handed out this role, and what
/// is made as the superuser later once it's asked for again, but it is no superuser: no program
/// on the compute, none of the server's files, no role of its own making. A branch made after
/// it takes the tables from it, as a preview's role must.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_root_branchs_owner_role_migrates_and_is_no_superuser() {
    let h = harness!();
    let db = h.project(None).await;
    // An app from before: its table, and a function that runs what it's given, the superuser's.
    let c = h.connect(&db, &db.ep.id).await;
    seed(&c, 10).await;
    c.batch_execute("CREATE FUNCTION run(q text) RETURNS void LANGUAGE plpgsql SECURITY DEFINER AS $$ BEGIN EXECUTE q; END $$").await.unwrap();

    let main = h.control.ensure_app_role(&db.project.id, &db.branch.id).await.unwrap();
    let password = main.app_password.clone().unwrap();
    let uri = h.control.app_connection_uri(&main, &db.ep.id).unwrap();
    assert!(uri.starts_with(&format!("postgres://{}:", main.id)) && !uri.contains(&db.project.password), "the role's own login, never the project's password");
    let a = h.connect_as(&main.id, &password, &db.ep.id).await.unwrap();
    let powers = "SELECT rolsuper OR rolcreaterole OR rolcreatedb OR rolreplication OR rolbypassrls
                    OR pg_has_role(current_user, 'pg_execute_server_program', 'MEMBER')
                    OR pg_has_role(current_user, 'pg_read_server_files', 'MEMBER')
                    OR pg_has_role(current_user, 'pg_write_server_files', 'MEMBER')
                  FROM pg_roles WHERE rolname = current_user";
    assert!(!a.query_one(powers, &[]).await.unwrap().get::<_, bool>(0), "the owner role holds a superuser's power");
    let take_over = format!("ALTER ROLE \"{}\" SUPERUSER", main.id);
    for sql in [
        "COPY (SELECT 1) TO PROGRAM 'true'",
        "COPY t FROM PROGRAM 'true'",
        "SELECT pg_read_file('/etc/passwd')",
        // The function is the role's own now, so it runs as no superuser.
        "SELECT run('COPY (SELECT 1) TO PROGRAM ''true''')",
        "CREATE ROLE sneaky SUPERUSER",
        take_over.as_str(),
    ] {
        let denied = a.batch_execute(sql).await.expect_err(sql);
        // (roll's engine has no COPY in a function yet, for anyone.)
        let missing = engine().is_some() && sql.starts_with("SELECT run") && sql_state(&denied) == Some(&SqlState::FEATURE_NOT_SUPPORTED);
        assert!(missing || sql_state(&denied) == Some(&SqlState::INSUFFICIENT_PRIVILEGE), "{sql}: {denied:?}");
    }
    // Its migrations: a table of its own, and the one made as the superuser before it.
    a.batch_execute(
        "CREATE TABLE app_made (id int); ALTER TABLE app_made ADD COLUMN note text;
         ALTER TABLE t ADD COLUMN app_note text; CREATE INDEX ON t (v); CREATE SCHEMA app; DROP FUNCTION run(text)",
    )
    .await
    .unwrap();

    // A deploy from before SCRAM verifiers set the password itself, and `pg_stat_statements`
    // (every compute preloads it) kept the statement, for anyone holding `pg_read_all_stats` (a
    // read-only grant) to read: the next deploy forgets it, and nothing roll sends since has it.
    c.batch_execute("CREATE EXTENSION pg_stat_statements").await.unwrap();
    c.batch_execute(&format!("DO $roll$ BEGIN EXECUTE format('ALTER ROLE %I LOGIN PASSWORD %L', '{}'::text, '{password}'::text); END $roll$", main.id)).await.unwrap();
    let recorded = |pw: String| {
        let c = &c;
        async move { c.query_one("SELECT count(*) FROM pg_stat_statements WHERE strpos(query, $1) > 0", &[&pw]).await.unwrap().get::<_, i64>(0) }
    };
    assert_eq!(recorded(password.clone()).await, 1, "the old deploy's statement is recorded");
    c.batch_execute("SELECT count(*) AS password FROM t").await.unwrap();

    // Made as the superuser since (the SQL editor): the role's once it's asked for again, which
    // each deploy does, with the same password.
    c.batch_execute("CREATE TABLE from_console (id int)").await.unwrap();
    let denied = a.batch_execute("ALTER TABLE from_console ADD COLUMN x int").await.unwrap_err();
    assert_eq!(sql_state(&denied), Some(&SqlState::INSUFFICIENT_PRIVILEGE), "{denied:?}");
    let again = h.control.ensure_app_role(&db.project.id, &db.branch.id).await.unwrap();
    assert_eq!(again.app_password, main.app_password);
    assert_eq!(recorded(password.clone()).await, 0, "a statement with the password is still in pg_stat_statements");
    assert_eq!(recorded("AS password".into()).await, 1, "an app's statement that only says password keeps its statistics");
    assert_eq!(recorded("SCRAM-SHA-256$".into()).await, 0, "the role's verifier, as this deploy set it, is in pg_stat_statements");
    a.batch_execute("ALTER TABLE from_console ADD COLUMN x int").await.unwrap();
    // What a write-only token's SQL makes is `roll_owner`'s, a role made only now: the owner role
    // is its member (roll apps' data copies leave theirs to it too), so it stays the app's to change.
    h.control.query(&db.ep.id, "CREATE TABLE public.by_token (id int)", SqlAs::Writer { may_drop: false }).await.unwrap();
    h.control.query(&db.ep.id, "SELECT 1", SqlAs::ReadOnly).await.unwrap();
    assert_eq!(recorded("SCRAM-SHA-256$".into()).await, 0, "a query role's verifier is in pg_stat_statements");
    a.batch_execute("ALTER TABLE by_token ADD COLUMN x int").await.unwrap();
    assert!(a.query_one("SELECT pg_has_role(current_user, 'roll_owner', 'MEMBER')", &[]).await.unwrap().get::<_, bool>(0));

    // Rotated (its URL leaked; roll secrets' and roll apps' rotations): the old password logs in
    // no more, the new one does, and the sessions from before the change end when asked, never a
    // newer one. Put back only in place of the one it has.
    let (st, r) = h.post(&format!("/v1/projects/{}/branches/{}/app-role", db.project.id, db.branch.id), json!({ "rotate": true })).await;
    assert_eq!(st, 200, "{r}");
    let before = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    let uri = r["app_connection_uri"].as_str().unwrap();
    let rotated = h.control.branch_in(&db.project.id, &db.branch.id).unwrap().app_password.unwrap();
    assert!(uri.contains(&format!(":{rotated}@")) && rotated != password, "{uri}");
    assert_eq!(recorded(rotated.clone()).await, 0);
    assert!(h.control.swap_app_password(&db.project.id, &db.branch.id, &password, "other").await.unwrap().is_none(), "only in place of the one it has");
    assert!(h.connect_as(&main.id, &password, &db.ep.id).await.is_err(), "the old password logs in no more");
    tokio::time::sleep(Duration::from_millis(5)).await;
    let fresh = h.connect_as(&main.id, &rotated, &db.ep.id).await.unwrap();
    assert_eq!(h.control.end_app_sessions(&db.project.id, &db.branch.id, None, before).await.unwrap(), 1);
    assert!(a.batch_execute("SELECT 1").await.is_err(), "the old session ended");
    fresh.batch_execute("SELECT 1").await.unwrap();

    // A branch made now carries the root's role, owning the tables: the branch's own role takes
    // them, and migrates.
    let dev = h.control.create_branch(&db.project.id, "dev", None, None).await.unwrap();
    assert!(h.connect_as(&main.id, &rotated, &h.primary(&dev).id).await.is_ok(), "the copy has the root's role");
    let dev = h.control.ensure_app_role(&db.project.id, &dev.id).await.unwrap();
    assert!(h.connect_as(&main.id, &rotated, &h.primary(&dev).id).await.is_err(), "the root's role logs in no more on a branch's copy once that has a role of its own");
    let d = h.connect_as(&dev.id, dev.app_password.as_deref().unwrap(), &h.primary(&dev).id).await.unwrap();
    d.batch_execute("ALTER TABLE t ADD COLUMN dev_note text; ALTER TABLE app_made ADD COLUMN dev_note text; DROP TABLE from_console").await.unwrap();
    assert!(!d.query_one(powers, &[]).await.unwrap().get::<_, bool>(0));
}

// ── branching ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn branches_are_isolated_copies() {
    docker_only!();
    let h = harness!();
    let db = h.project(None).await;
    let c = h.connect(&db, &db.ep.id).await;
    seed(&c, 500).await;

    // From a running parent (online copy).
    let dev = h.control.create_branch(&db.project.id, "dev", None, None).await.unwrap();
    let dev_ep = h.primary(&dev);
    let d = h.connect(&db, &dev_ep.id).await;
    assert_eq!(count(&d, "SELECT count(*) FROM t").await, 500);

    // Writes on either side stay there.
    d.batch_execute("INSERT INTO t VALUES (100001, 'dev only')").await.unwrap();
    c.batch_execute("DELETE FROM t WHERE id <= 100").await.unwrap();
    assert_eq!(count(&d, "SELECT count(*) FROM t").await, 501);
    assert_eq!(count(&c, "SELECT count(*) FROM t").await, 400);

    // A role of the branch's own (`app_role`, what previews hand their code): it owns and
    // migrates the app's tables, but isn't the superuser (no WAL, no files), and the parent's
    // endpoint doesn't know it.
    let dev = h.control.ensure_app_role(&db.project.id, &dev.id).await.unwrap();
    let password = dev.app_password.clone().unwrap();
    let a = h.connect_as(&dev.id, &password, &dev_ep.id).await.unwrap();
    a.batch_execute("CREATE TABLE app_made (id int); ALTER TABLE t ADD COLUMN app_note text").await.unwrap();
    let denied = a.query("SELECT pg_read_binary_file('pg_wal/' || pg_walfile_name(pg_current_wal_lsn()))", &[]).await.unwrap_err();
    assert_eq!(sql_state(&denied), Some(&SqlState::INSUFFICIENT_PRIVILEGE), "{denied:?}");
    assert!(h.connect_as(&dev.id, &password, &db.ep.id).await.is_err(), "the parent's endpoint doesn't know it");
    drop(a);

    // A reset (roll previews) brings back the parent's current state on the same endpoint, so
    // the connection string doesn't change; the branch's own history starts again.
    drop(d);
    let reset = h.control.reset_branch(&db.project.id, &dev.id, false, None).await.unwrap();
    assert_eq!((reset.id.as_str(), h.primary(&reset).id.as_str()), (dev.id.as_str(), dev_ep.id.as_str()));
    let d = h.connect(&db, &dev_ep.id).await;
    assert_eq!(count(&d, "SELECT count(*) FROM t").await, 400, "the parent's rows, not the branch's old ones");
    d.batch_execute("INSERT INTO t VALUES (100002, 'after reset')").await.unwrap();
    assert!(h.connect_as(&dev.id, &password, &dev_ep.id).await.is_ok(), "its role, same password, after the reset");
    h.wait_for_base(&dev.id).await;
    assert!(h.control.reset_branch(&db.project.id, "main", false, None).await.is_err(), "the root branch has no parent");

    // From another branch (a preview's restore point: a branch of its own made earlier): that
    // branch's rows come back, on the same endpoint and role.
    let point = h.control.create_branch(&db.project.id, "dev-point", Some(&dev.id), None).await.unwrap();
    d.batch_execute("INSERT INTO t VALUES (100003, 'after the point')").await.unwrap();
    drop(d);
    let back = h.control.reset_branch(&db.project.id, &dev.id, false, Some(&point.id)).await.unwrap();
    assert_eq!(h.primary(&back).id, dev_ep.id);
    let d = h.connect(&db, &dev_ep.id).await;
    assert_eq!(count(&d, "SELECT count(*) FROM t WHERE id > 100000").await, 1, "the point's rows: 100002, not 100003");
    assert!(h.connect_as(&dev.id, &password, &dev_ep.id).await.is_ok(), "its role, same password, after a reset from a point");
    h.wait_for_base(&dev.id).await;

    // Structure only (previews' `schema` mode): emptied before it exists, so nothing serves or
    // records the rows: tables, materialized views and large objects empty; structure kept.
    c.batch_execute("CREATE MATERIALIZED VIEW mv AS SELECT * FROM t; SELECT lo_from_bytea(0, 'secret')").await.unwrap();
    let empty = h.control.create_branch_with(&db.project.id, "schema-only", None, None, true).await.unwrap();
    let e = h.connect(&db, &h.primary(&empty).id).await;
    assert_eq!(count(&e, "SELECT count(*) FROM t").await, 0);
    assert_eq!(count(&e, "SELECT count(*) FROM pg_largeobject_metadata").await, 0);
    assert!(e.query("SELECT * FROM mv", &[]).await.is_err(), "the materialized view holds no data until refreshed");
    assert_eq!(count(&e, "SELECT count(*) FROM pg_class WHERE relname = 'mv'").await, 1, "the structure stays");
    assert_eq!(count(&c, "SELECT count(*) FROM t").await, 400, "the parent keeps its rows");
    drop(e);
    h.control.delete_branch(&db.project.id, &empty.id).await.unwrap();

    // From a suspended parent (copy of its data directory), and a branch of a branch.
    drop(d);
    h.control.suspend(&dev_ep.id).await.unwrap();
    let feature = h.control.create_branch(&db.project.id, "feature/x", Some("dev"), None).await.unwrap();
    let f = h.connect(&db, &h.primary(&feature).id).await;
    assert_eq!(count(&f, "SELECT count(*) FROM t").await, 401);
    assert_eq!(feature.parent_id.as_deref(), Some(dev.id.as_str()));

    // Names are validated and unique.
    assert!(h.control.create_branch(&db.project.id, "dev", None, None).await.is_err());
    assert!(h.control.create_branch(&db.project.id, "bad name!", None, None).await.is_err());

    // Deleting removes the compute, the data and the history.
    drop(f);
    let feature_ep = h.primary(&feature);
    h.control.delete_branch(&db.project.id, &feature.id).await.unwrap();
    assert!(!h.control.config.data_path(feature.dir_name()).exists());
    assert!(h.control.objects.list(&format!("branches/{}/", feature.id)).await.unwrap().is_empty());
    let err = h.try_connect(&db.project.password, Some(&feature_ep.id)).await.unwrap_err();
    assert_eq!(sql_state(&err), Some(&SqlState::INVALID_CATALOG_NAME));
    assert!(h.control.delete_branch(&db.project.id, "main").await.is_err(), "root branch is protected");
}

/// `docker exec` in a container: whether the command succeeded.
async fn exec_ok(container: &str, args: &[&str]) -> bool {
    let out = tokio::process::Command::new("docker").arg("exec").arg(container).args(args).output().await.unwrap();
    out.status.success()
}

/// `pg_isready` from inside `container` against `host`: 0 if Postgres answered, 2 if nothing did
/// (3, a bad invocation, would prove nothing either way).
async fn isready_from(container: &str, host: &str, port: &str) -> i32 {
    let args = ["exec", container, "pg_isready", "-q", "-t", "3", "-U", "roll", "-d", "main", "-h", host, "-p", port];
    tokio::process::Command::new("docker").args(args).output().await.unwrap().status.code().unwrap_or(-1)
}

async fn docker_ok(args: &[&str]) -> bool {
    tokio::process::Command::new("docker").args(args).output().await.unwrap().status.success()
}

async fn docker_out(args: &[&str]) -> String {
    let out = tokio::process::Command::new("docker").args(args).output().await.unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn computes_reach_only_their_own_project() {
    docker_only!();
    let h = harness!();
    let a = h.project(None).await;
    let b = h.project(None).await;
    let (a_name, b_name) = (container_name(&a.ep.id), container_name(&b.ep.id));
    let ip = |name: String| async move { docker_out(&["inspect", "-f", "{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}", &name]).await };

    // A branch of A's runs on A's network: A's computes reach each other (replicas their
    // primary, a copy its parent).
    let dev = h.control.create_branch(&a.project.id, "dev", None, None).await.unwrap();
    let dev_ep = h.primary(&dev);
    let d = h.connect(&a, &dev_ep.id).await;
    assert_eq!(count(&d, "SELECT count(*) FROM pg_class WHERE relname = 'pg_class'").await, 1);
    assert_eq!(isready_from(&a_name, &container_name(&dev_ep.id), "5432").await, 0, "A's branch, from A");

    // Each project's network is a /26 of roll's range, never one of Docker's shared pools.
    for project in [&a.project.id, &b.project.id] {
        let subnet = docker_out(&["network", "inspect", "-f", "{{range .IPAM.Config}}{{.Subnet}}{{end}}", &project_network(project)]).await;
        assert!(subnet.starts_with("10.251.") && subnet.ends_with("/26"), "{project}: {subnet}");
    }

    // Nothing of B's, by name or address: its compute, nor its front.
    let mut b_hosts = vec![b_name.clone()];
    b_hosts.extend(ip(b_name.clone()).await.split_whitespace().map(String::from));
    b_hosts.extend(ip(front_name(&b.ep.id)).await.split_whitespace().map(String::from));
    assert!(b_hosts.len() >= 3, "{b_hosts:?}");
    for host in &b_hosts {
        assert_eq!(isready_from(&a_name, host, "5432").await, 2, "B's {host}, from A");
    }

    // Nothing of the host's: a listener on all its addresses hears nothing from A, tried at
    // every gateway a container could know (Docker's default bridge, `host-gateway`, the
    // fronts' network) and by the name `host.docker.internal`.
    let listener = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let heard = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = heard.clone();
    tokio::spawn(async move {
        while listener.accept().await.is_ok() {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    });
    let gateway = |net: &'static str| async move { docker_out(&["network", "inspect", "-f", "{{range .IPAM.Config}}{{.Gateway}} {{end}}", net]).await };
    let mut hosts: Vec<String> = vec!["host.docker.internal".into()];
    hosts.extend(gateway("bridge").await.split_whitespace().map(String::from));
    hosts.extend(gateway(EDGE_NETWORK).await.split_whitespace().map(String::from));
    assert!(hosts.len() >= 3, "{hosts:?}");
    for host in &hosts {
        assert_eq!(isready_from(&a_name, host, &port).await, 2, "the host at {host}, from A");
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(heard.load(std::sync::atomic::Ordering::SeqCst), 0, "the host heard from A's compute");
    // The listener does answer a container on a network with a route (A's front), unless this
    // host's firewall drops all of them: then the check above proves less here.
    let edge_gateway = gateway(EDGE_NETWORK).await;
    let control = format!("TCP:{}:{port},connect-timeout=3", edge_gateway.split_whitespace().next().unwrap());
    if exec_ok(&front_name(&a.ep.id), &["socat", "-u", "OPEN:/dev/null", &control]).await {
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(heard.load(std::sync::atomic::Ordering::SeqCst) > 0, "the control connection arrived");
    } else {
        eprintln!("this host's firewall drops containers' connections to it: the host check proves less here");
    }

    // A project's network goes with its last compute; the other's stays.
    drop(d);
    h.control.delete_project(&b.project.id).await.unwrap();
    let exists = |net: String| async move { tokio::process::Command::new("docker").args(["network", "inspect", &net]).output().await.unwrap().status.success() };
    assert!(!exists(project_network(&b.project.id)).await, "B's network is gone");
    assert!(exists(project_network(&a.project.id)).await, "A's stays");
}

/// A compute reaches out only through a relay roll made for it (`Control::open_egress`), to the
/// one address that relay was made for: not that address directly, not another port of the
/// relay's, not the relay's other side, not the host; another project's compute can't use it,
/// and relays don't reach each other. A private or loopback address is refused unless allowed
/// (loopback never). The relay goes on `close_egress`, with its project's last compute, and with
/// the sweep. The far side is a Postgres published on this host, dialed at the host's own
/// address (one with a route out; a published port on loopback isn't reachable from containers).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_compute_reaches_out_only_through_its_relay_to_one_address() {
    docker_only!();
    let h = harness!();
    let a = h.project(None).await;
    let b = h.project(None).await;
    let (a_name, b_name) = (container_name(&a.ep.id), container_name(&b.ep.id));
    // Relays' names are the host's: one per run.
    let (id, id_b) = (format!("roll_copy_e2e_{}", std::process::id()), format!("roll_copy_e2e_b_{}", std::process::id()));
    struct Gone(String);
    impl Drop for Gone {
        fn drop(&mut self) {
            let _ = std::process::Command::new("docker").args(["rm", "-f", "-v", &self.0]).output();
        }
    }
    let far = Gone(unique("roll-e2e-far"));
    let image = pg_control::config::IMAGES[0].1;
    assert!(docker_ok(&["run", "-d", "--name", &far.0, "-p", "0.0.0.0::5432", "-e", "POSTGRES_PASSWORD=far", image]).await, "the far side starts");
    let began = Instant::now();
    while !exec_ok(&far.0, &["pg_isready", "-q", "-h", "127.0.0.1", "-U", "postgres"]).await {
        assert!(began.elapsed() < Duration::from_secs(60), "the far side never started");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let port: u16 = docker_out(&["port", &far.0, "5432/tcp"]).await.lines().next().unwrap().rsplit(':').next().unwrap().parse().unwrap();
    // The host's own address (no packet is sent).
    let udp = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    udp.connect("1.1.1.1:53").unwrap();
    let to = std::net::SocketAddr::new(udp.local_addr().unwrap().ip(), port);

    // Refused: a private address unless allowed, this host's loopback ever.
    for (bad, allow) in [("10.1.2.3:5432", false), ("127.0.0.1:5432", true), ("[::ffff:127.0.0.1]:5432", true), ("0.0.0.0:5432", true)] {
        let e = h.control.open_egress(&a.project.id, &id, bad.parse().unwrap(), allow).await.unwrap_err();
        assert!(matches!(e, pg_control::control::ControlError::Invalid(_)), "{bad}: {e}");
    }
    let out = h.control.open_egress(&a.project.id, &id, to, true).await.unwrap();
    let relay = pg_control::compute::egress_name(&id);
    assert_eq!(out.host, relay);
    // Again: the same relay, kept.
    assert_eq!(h.control.open_egress(&a.project.id, &id, to, true).await.unwrap().addr, out.addr);
    // Its address is fixed, the top of A's network's subnet (computes and fronts take theirs from
    // the bottom), so a restart keeps it: the subscription dials that address.
    let net = project_network(&a.project.id);
    let subnet = docker_out(&["network", "inspect", "-f", "{{range .IPAM.Config}}{{.Subnet}}{{end}}", &net]).await;
    let (base, len) = subnet.split_once('/').unwrap();
    let top = std::net::Ipv4Addr::from((u32::from(base.parse::<std::net::Ipv4Addr>().unwrap()) | (u32::MAX >> len.parse::<u32>().unwrap())) - 1);
    assert_eq!(out.addr, std::net::IpAddr::V4(top), "{subnet}");
    let fixed = format!("{{{{(index .NetworkSettings.Networks \"{net}\").IPAMConfig.IPv4Address}}}}");
    assert_eq!(docker_out(&["inspect", "-f", &fixed, &relay]).await, top.to_string());
    assert!(docker_ok(&["restart", "-t", "0", &relay]).await);
    assert_eq!(docker_out(&["inspect", "-f", &format!("{{{{(index .NetworkSettings.Networks \"{net}\").IPAddress}}}}"), &relay]).await, top.to_string(), "kept across a restart");

    // A's compute reaches the far side through it, by name and by address.
    assert_eq!(isready_from(&a_name, &relay, "5432").await, 0, "the far side through the relay, from A");
    assert_eq!(isready_from(&a_name, &out.addr.to_string(), "5432").await, 0, "the relay by address, from A");
    // And nothing else: the far side directly, another of the relay's ports, the relay's other
    // side, the relays' network's gateway.
    let egress_ip = docker_out(&["inspect", "-f", &format!("{{{{(index .NetworkSettings.Networks \"{}\").IPAddress}}}}", pg_control::compute::EGRESS_NETWORK), &relay]).await;
    let gateway = docker_out(&["network", "inspect", "-f", "{{range .IPAM.Config}}{{.Gateway}} {{end}}", pg_control::compute::EGRESS_NETWORK]).await;
    let port_s = port.to_string();
    let mut nothing = vec![(to.ip().to_string(), port_s.as_str()), (relay.clone(), "5433"), (egress_ip.clone(), "5432")];
    nothing.extend(gateway.split_whitespace().map(|g| (g.to_string(), port_s.as_str())));
    for (host, port) in &nothing {
        assert_eq!(isready_from(&a_name, host, port).await, 2, "{host}:{port}, from A");
    }
    // B's compute can't use A's relay, by name or address.
    assert_eq!(isready_from(&b_name, &relay, "5432").await, 2, "A's relay by name, from B");
    assert_eq!(isready_from(&b_name, &out.addr.to_string(), "5432").await, 2, "A's relay by address, from B");
    // Relays don't reach each other on their network.
    let other = h.control.open_egress(&b.project.id, &id_b, to, true).await.unwrap();
    let other_ip = docker_out(&["inspect", "-f", &format!("{{{{(index .NetworkSettings.Networks \"{}\").IPAddress}}}}", pg_control::compute::EGRESS_NETWORK), &other.host]).await;
    let dial = format!("TCP:{other_ip}:5432,connect-timeout=3");
    assert!(!exec_ok(&relay, &["socat", "-u", "OPEN:/dev/null", &dial]).await, "A's relay reached B's");

    // Closed: A's compute reaches nothing.
    h.control.close_egress(&id).await.unwrap();
    assert_eq!(isready_from(&a_name, &relay, "5432").await, 2, "a closed relay, from A");
    h.control.close_egress(&id).await.unwrap();
    // The sweep removes what isn't kept; B's goes with its project's last compute, and so does
    // its network.
    h.control.open_egress(&a.project.id, &id, to, true).await.unwrap();
    assert_eq!(h.control.sweep_egress(&|x: &str| x != id).await.unwrap(), 1);
    assert!(docker_out(&["ps", "-aq", "--filter", &format!("name=^{relay}$")]).await.is_empty(), "swept");
    h.control.delete_project(&b.project.id).await.unwrap();
    assert!(docker_out(&["ps", "-aq", "--filter", &format!("name=^{}$", other.host)]).await.is_empty(), "B's relay went with B");
    let exists = |net: String| async move { tokio::process::Command::new("docker").args(["network", "inspect", &net]).output().await.unwrap().status.success() };
    assert!(!exists(project_network(&b.project.id)).await, "B's network is gone");
    assert!(relay.starts_with("roll-pgout-"), "not roll apps' egress proxies' prefix: {relay}");
    // A container of a relay's name that isn't this daemon's (no labels) is never removed: the
    // relay's open fails instead.
    let squatter = Gone(relay.clone());
    assert!(docker_ok(&["create", "--name", &squatter.0, image]).await);
    h.control.close_egress(&id).await.unwrap();
    assert_eq!(h.control.sweep_egress(&|_: &str| false).await.unwrap(), 0);
    assert!(h.control.open_egress(&a.project.id, &id, to, true).await.is_err(), "a foreign container of the name is never replaced");
    assert!(!docker_out(&["ps", "-aq", "--filter", &format!("name=^{relay}$")]).await.is_empty(), "the foreign container stays");
    drop(squatter);
}

// ── history: point-in-time restore, restore in place, eviction, host loss ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn point_in_time_branches() {
    docker_only!();
    let h = harness!();
    let db = h.project(None).await;
    let c = h.connect(&db, &db.ep.id).await;
    seed(&c, 1000).await;
    let before_lsn = flush(&h, &c, &db.branch.id).await;
    tokio::time::sleep(Duration::from_millis(2100)).await;
    let before = unix_now();
    tokio::time::sleep(Duration::from_millis(2100)).await;

    c.batch_execute("DROP TABLE t").await.unwrap();
    flush(&h, &c, &db.branch.id).await;
    tokio::time::sleep(Duration::from_millis(1100)).await;

    // By time.
    let at = h.control.create_branch(&db.project.id, "before-drop", None, Some(Target::Time(before))).await.unwrap();
    assert_eq!(at.parent_at, Some(before));
    let ac = h.connect(&db, &h.primary(&at).id).await;
    assert_eq!(count(&ac, "SELECT count(*) FROM t").await, 1000);
    // A PITR branch is a writable primary on its own timeline, with its own history.
    ac.batch_execute("INSERT INTO t VALUES (5000, 'after restore')").await.unwrap();
    assert!(timeline(&ac).await >= 2);
    h.wait_for_base(&at.id).await;

    // By LSN.
    let target = Target::Lsn { timeline: None, lsn: before_lsn };
    let by_lsn = h.control.create_branch(&db.project.id, "at-lsn", None, Some(target)).await.unwrap();
    let lc = h.connect(&db, &h.primary(&by_lsn).id).await;
    assert_eq!(count(&lc, "SELECT count(*) FROM t").await, 1000);

    // Latest: the drop is there.
    let latest = h.control.create_branch(&db.project.id, "latest", None, Some(Target::Latest)).await.unwrap();
    let lt = h.connect(&db, &h.primary(&latest).id).await;
    assert_eq!(count(&lt, "SELECT count(*) FROM pg_tables WHERE tablename = 't'").await, 0);

    // Outside the history window.
    let err = h.control.create_branch(&db.project.id, "too-old", None, Some(Target::Time(unix_now() - 86_400 * 30))).await;
    assert!(err.is_err(), "restoring before the first base must fail");

    let hist = h.control.history(&db.branch.id).await.unwrap();
    assert!(hist.start.is_some() && hist.end >= hist.start);
    assert!(!hist.bases.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restore_in_place_keeps_the_endpoint() {
    docker_only!();
    let h = harness!();
    let db = h.project(None).await;
    let c = h.connect(&db, &db.ep.id).await;
    seed(&c, 300).await;
    flush(&h, &c, &db.branch.id).await;
    tokio::time::sleep(Duration::from_millis(2100)).await;
    let good = unix_now();
    tokio::time::sleep(Duration::from_millis(2100)).await;
    c.batch_execute("DELETE FROM t WHERE id > 100").await.unwrap();
    // Its owner role (an app's `DATABASE_URL`) is made after the point it goes back to.
    let role = h.control.ensure_app_role(&db.project.id, &db.branch.id).await.unwrap();
    flush(&h, &c, &db.branch.id).await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    drop(c);

    let backup = h.control.restore_branch(&db.project.id, &db.branch.id, Target::Time(good), None).await.unwrap();
    assert!(backup.name.starts_with("main_old_"), "backup branch {}", backup.name);
    // The point has no such role: made again, same password, owning the table.
    let a = h.connect_as(&role.id, role.app_password.as_deref().unwrap(), &db.ep.id).await.expect("the owner role logs in after a restore to before it was made");
    a.batch_execute("ALTER TABLE t ADD COLUMN after_restore int; ALTER TABLE t DROP COLUMN after_restore").await.unwrap();
    drop(a);

    // Same endpoint, same connection string, earlier data.
    let c = h.connect(&db, &db.ep.id).await;
    assert_eq!(count(&c, "SELECT count(*) FROM t").await, 300);
    assert_eq!(timeline(&c).await, 2);
    let main = h.branch(&db, "main");
    assert!(!main.pending_recovery);
    assert_eq!(main.local_state, LocalState::Local);

    // The state before the restore lives on as a branch.
    let b = h.connect(&db, &h.primary(&backup).id).await;
    assert_eq!(count(&b, "SELECT count(*) FROM t").await, 100);

    // Writes after a restore are durable, and a second restore moves to the next timeline.
    h.wait_for_base_on(&db.branch.id, 2).await;
    c.batch_execute("INSERT INTO t VALUES (9001, 'new')").await.unwrap();
    let after_insert = flush(&h, &c, &db.branch.id).await;
    c.batch_execute("TRUNCATE t").await.unwrap();
    flush(&h, &c, &db.branch.id).await;
    drop(c);
    // Its backup named by the caller (roll apps' rollback with its data), and asked again with the
    // same name (a lost answer): the same backup, holding the branch from before the first try.
    let target = || Target::Lsn { timeline: Some(2), lsn: after_insert };
    let kept = h.control.restore_branch(&db.project.id, &db.branch.id, target(), Some("before-retry")).await.unwrap();
    let again = h.control.restore_branch(&db.project.id, &db.branch.id, target(), Some("before-retry")).await.unwrap();
    assert_eq!((kept.name.as_str(), &again.id), ("before-retry", &kept.id));
    let c = h.connect(&db, &db.ep.id).await;
    assert_eq!(count(&c, "SELECT count(*) FROM t").await, 301);
    assert_eq!(timeline(&c).await, 4);
    let b = h.connect(&db, &h.primary(&kept).id).await;
    assert_eq!(count(&b, "SELECT count(*) FROM t").await, 0, "the backup holds the truncated branch");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn eviction_and_rehydrate() {
    docker_only!();
    let h = harness!();
    let db = h.project(None).await;
    let c = h.connect(&db, &db.ep.id).await;
    seed(&c, 2000).await;
    drop(c);

    // Running computes can't be evicted.
    assert!(h.control.evict_branch(&db.branch.id).await.is_err());

    h.control.suspend(&db.ep.id).await.unwrap();
    let dir = h.control.branch_path(&h.branch(&db, "main"));
    h.control.evict_branch(&db.branch.id).await.unwrap();
    let main = h.branch(&db, "main");
    assert_eq!(main.local_state, LocalState::Evicted);
    assert!(!dir.exists(), "local data is gone");
    assert!(h.control.store.bases(&db.branch.id).unwrap().iter().any(|b| b.kind == "snapshot"));
    h.control.evict_branch(&db.branch.id).await.unwrap(); // idempotent

    // Branching from an evicted parent restores from object storage.
    let child = h.control.create_branch(&db.project.id, "from-evicted", None, None).await.unwrap();
    let cc = h.connect(&db, &h.primary(&child).id).await;
    assert_eq!(count(&cc, "SELECT count(*) FROM t").await, 2000);

    // Connecting rehydrates, with no WAL replay needed.
    let c = h.connect(&db, &db.ep.id).await;
    assert_eq!(count(&c, "SELECT count(*) FROM t").await, 2000);
    let main = h.branch(&db, "main");
    assert_eq!(main.local_state, LocalState::Local);
    assert!(!main.pending_recovery);
    assert_eq!(timeline(&c).await, 1, "a cold snapshot restores without a new timeline");
    c.batch_execute("INSERT INTO t VALUES (99999, 'x')").await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn survives_losing_the_local_disk() {
    docker_only!();
    let h = harness!();
    let db = h.project(None).await;
    let c = h.connect(&db, &db.ep.id).await;
    // Written after the first base: only the WAL in object storage has it.
    seed(&c, 1500).await;
    c.batch_execute("UPDATE t SET v = 'changed' WHERE id <= 10").await.unwrap();
    drop(c);
    h.control.suspend(&db.ep.id).await.unwrap();

    let main = h.branch(&db, "main");
    std::fs::remove_dir_all(h.control.branch_path(&main)).unwrap();
    std::fs::remove_dir_all(h.control.config.spool_dir(&main.id)).ok();

    let c = h.connect(&db, &db.ep.id).await;
    assert_eq!(count(&c, "SELECT count(*) FROM t").await, 1500);
    assert_eq!(count(&c, "SELECT count(*) FROM t WHERE v = 'changed'").await, 10);
    c.batch_execute("INSERT INTO t VALUES (100000, 'still writable')").await.unwrap();
}

// ── read replicas ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn read_replicas() {
    docker_only!();
    let h = harness!();
    let db = h.project(None).await;
    let c = h.connect(&db, &db.ep.id).await;
    seed(&c, 700).await;
    flush(&h, &c, &db.branch.id).await;

    let replica = h.control.create_replica(&db.project.id, "main").await.unwrap();
    assert!(!replica.is_primary());
    let r = h.connect(&db, &replica.id).await;
    wait_for("the replica to catch up", Duration::from_secs(60), || async {
        r.query_one("SELECT count(*) FROM t", &[]).await.is_ok_and(|row| row.get::<_, i64>(0) == 700)
    })
    .await;
    let in_recovery: bool = r.query_one("SELECT pg_is_in_recovery()", &[]).await.unwrap().get(0);
    assert!(in_recovery);

    // It follows the primary.
    c.batch_execute("INSERT INTO t VALUES (800, 'live')").await.unwrap();
    wait_for("streaming replication", Duration::from_secs(30), || async {
        count(&r, "SELECT count(*) FROM t").await == 701
    })
    .await;

    // Read-only.
    let err = r.batch_execute("INSERT INTO t VALUES (801, 'nope')").await.unwrap_err();
    assert_eq!(sql_state(&err), Some(&SqlState::READ_ONLY_SQL_TRANSACTION));

    // A login event trigger whose function isn't a superuser's (an older roll handed it to an
    // app role, which can rewrite it) would run as the operator's session here too, and a replica
    // can't take the function back: their SQL here is refused until SQL through roll on the
    // primary has disabled the trigger.
    c.batch_execute(
        "CREATE ROLE handed;
         CREATE FUNCTION public.on_login() RETURNS event_trigger LANGUAGE plpgsql AS $f$ BEGIN NULL; END $f$;
         CREATE EVENT TRIGGER on_login ON login EXECUTE FUNCTION public.on_login();
         ALTER FUNCTION public.on_login() OWNER TO handed",
    )
    .await
    .unwrap();
    wait_for("the trigger on the replica", Duration::from_secs(30), || async {
        count(&r, "SELECT count(*) FROM pg_event_trigger e JOIN pg_proc p ON p.oid = e.evtfoid JOIN pg_roles o ON o.oid = p.proowner WHERE NOT o.rolsuper").await == 1
    })
    .await;
    let refused = h.control.query(&replica.id, "SELECT 1", SqlAs::Owner).await.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(refused.contains("run any SQL on the branch's primary endpoint first"), "{refused}");
    h.control.query(&db.ep.id, "SELECT 1", SqlAs::Owner).await.unwrap();
    wait_for("the disabled trigger on the replica", Duration::from_secs(30), || async {
        count(&r, "SELECT count(*) FROM pg_event_trigger WHERE evtname = 'on_login' AND evtenabled = 'D'").await == 1
    })
    .await;
    h.control.query(&replica.id, "SELECT 1", SqlAs::Owner).await.unwrap();

    // It keeps serving while the primary sleeps.
    drop(c);
    h.control.suspend(&db.ep.id).await.unwrap();
    let r2 = h.connect(&db, &replica.id).await;
    assert_eq!(count(&r2, "SELECT count(*) FROM t").await, 701);
    assert_eq!(h.control.endpoint_or_404(&db.ep.id).unwrap().state, EndpointState::Suspended);

    // Primaries can't be deleted on their own; replicas can.
    assert!(h.control.delete_endpoint(&db.ep.id).await.is_err());
    drop((r, r2));
    let dir = h.control.replica_path(&h.control.endpoint_or_404(&replica.id).unwrap());
    h.control.delete_endpoint(&replica.id).await.unwrap();
    assert!(!dir.exists());
    let err = h.try_connect(&db.project.password, Some(&replica.id)).await.unwrap_err();
    assert_eq!(sql_state(&err), Some(&SqlState::INVALID_CATALOG_NAME));
}

// ── maintenance ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retention_removes_old_history() {
    docker_only!();
    let h = harness!();
    let db = h.project(None).await;
    let c = h.connect(&db, &db.ep.id).await;
    for round in 0..3 {
        seed(&c, 1000 * (round + 1)).await;
        flush(&h, &c, &db.branch.id).await;
        tokio::time::sleep(Duration::from_millis(1100)).await;
        h.control.take_base_backup(&db.branch.id).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let before = h.control.store.bases(&db.branch.id).unwrap();
    assert!(before.len() >= 4, "bases: {}", before.len());
    let bytes_before = h.control.object_bytes(&db.branch.id).await.unwrap();

    let deleted = h.control.gc_branch(&db.branch, 0).await.unwrap();
    assert!(deleted >= 3, "deleted {deleted}");
    let after = h.control.store.bases(&db.branch.id).unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].id, before[0].id, "the newest base stays");
    assert!(h.control.object_bytes(&db.branch.id).await.unwrap() < bytes_before);

    // What's left still restores to the latest state.
    let b = h.control.create_branch(&db.project.id, "after-gc", None, Some(Target::Latest)).await.unwrap();
    let bc = h.connect(&db, &h.primary(&b).id).await;
    assert_eq!(count(&bc, "SELECT count(*) FROM t").await, 3000);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn usage_and_metering() {
    docker_only!();
    let h = harness!();
    let db = h.project(None).await;
    let c = h.connect(&db, &db.ep.id).await;
    seed(&c, 5000).await;
    flush(&h, &c, &db.branch.id).await;
    reconciler::meter_storage(&h.control).await.unwrap();

    let (status, usage) = h.get(&format!("/v1/projects/{}/usage", db.project.id)).await;
    assert_eq!(status, 200, "{usage}");
    assert!(usage["storage"]["local_bytes"].as_i64().unwrap() > 1_000_000);
    assert!(usage["storage"]["object_bytes"].as_i64().unwrap() > 100_000);
    assert!(usage["compute"]["cu_hours"].as_f64().unwrap() > 0.0);
    assert!(usage["always_on_month_usd"].as_f64().unwrap() > usage["projected_month_usd"].as_f64().unwrap());
    assert_eq!(usage["endpoints"].as_array().unwrap().len(), 1);

    let (_, project) = h.get(&format!("/v1/projects/{}", db.project.id)).await;
    let main = &project["branches"][0];
    assert!(main["storage_bytes"].as_i64().unwrap() > 0);
    assert!(main["object_bytes"].as_i64().unwrap() > 0);
    assert!(main["connection_uri"].as_str().unwrap().contains(&db.ep.id));
}

// ── HTTP API ──

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn http_api() {
    docker_only!();
    let h = harness!();
    let (status, health) = h.get("/v1/health").await;
    assert_eq!((status, health["ok"].as_bool()), (200, Some(true)));

    // Validation and missing resources.
    assert_eq!(h.post("/v1/projects", json!({ "name": "" })).await.0, 400);
    assert_eq!(h.post("/v1/projects", json!({ "name": "x", "pg_version": 9 })).await.0, 400);
    assert_eq!(h.get("/v1/projects/prj_nope").await.0, 404);
    assert_eq!(h.get("/v1/endpoints/ep_nope").await.0, 404);

    let (status, created) = h.post("/v1/projects", json!({ "name": "api" })).await;
    assert_eq!(status, 201, "{created}");
    let id = created["id"].as_str().unwrap().to_string();
    assert!(created["password"].as_str().is_some_and(|p| p.len() >= 16), "password is shown once");
    let ep = created["branches"][0]["endpoint"]["id"].as_str().unwrap().to_string();

    // SQL over HTTP wakes the compute.
    let (status, q) = h.post(&format!("/v1/endpoints/{ep}/query"), json!({ "sql": "SELECT 40 + 2 AS answer" })).await;
    assert_eq!(status, 200, "{q}");
    assert_eq!(q["results"][0]["rows"][0][0], json!("42"));

    let (status, b) = h.post(&format!("/v1/projects/{id}/branches"), json!({ "name": "dev" })).await;
    assert_eq!(status, 201, "{b}");
    assert_eq!(h.post(&format!("/v1/projects/{id}/branches"), json!({ "name": "dev" })).await.0, 409);
    assert_eq!(h.post(&format!("/v1/projects/{id}/branches"), json!({ "name": "y", "lsn": "nope" })).await.0, 400);
    assert_eq!(h.post(&format!("/v1/projects/{id}/branches"), json!({ "name": "y", "parent": "ghost" })).await.0, 404);

    let r = h.http.patch(format!("{}/v1/projects/{id}", h.api)).json(&json!({ "history_retention_s": 3600 })).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(r.json::<Value>().await.unwrap()["history_retention_s"], json!(3600));

    let r = h.http.patch(format!("{}/v1/endpoints/{ep}", h.api)).json(&json!({ "min_cu": 8, "max_cu": 1 })).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 400);

    assert_eq!(h.post(&format!("/v1/endpoints/{ep}/suspend"), json!({})).await.0, 200);
    let (_, e) = h.get(&format!("/v1/endpoints/{ep}")).await;
    assert_eq!(e["state"], json!("suspended"));

    // The internal WAL API needs the branch's own token: not the key, nor another branch's.
    let branch = created["branches"][0]["id"].as_str().unwrap();
    let file = "000000010000000000000001";
    assert_eq!(h.get(&format!("/internal/wal/{branch}/{file}?token=wrong")).await.0, 403);
    assert_eq!(h.get(&format!("/internal/wal/{branch}/{file}?token={}", h.control.config.internal_token)).await.0, 403);
    assert_eq!(h.get(&format!("/internal/wal/{branch}/{file}?token={}", h.control.wal_token("br_other"))).await.0, 403);
    let token = &h.control.wal_token(branch);
    let r = h.http.get(format!("{}/internal/wal/{branch}/{file}?token={token}", h.api)).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(r.bytes().await.unwrap().len(), 16 * 1024 * 1024);
    assert_eq!(h.get(&format!("/internal/wal/{branch}/..%2Fsecret?token={token}")).await.0, 404);

    let r = h.http.delete(format!("{}/v1/projects/{id}", h.api)).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 204);
    assert_eq!(h.get(&format!("/v1/projects/{id}")).await.0, 404);
}

// ── Postgres versions ──

async fn version_roundtrip(v: u32) {
    docker_only!();
    let h = harness!();
    let db = h.project(Some(v)).await;
    let c = h.connect(&db, &db.ep.id).await;
    let num: String = c.query_one("SHOW server_version_num", &[]).await.unwrap().get(0);
    assert!(num.starts_with(&v.to_string()), "expected Postgres {v}, got {num}");
    seed(&c, 400).await;

    let b = h.control.create_branch(&db.project.id, "copy", None, None).await.unwrap();
    let bc = h.connect(&db, &h.primary(&b).id).await;
    assert_eq!(count(&bc, "SELECT count(*) FROM t").await, 400);

    drop(c);
    h.control.suspend(&db.ep.id).await.unwrap();
    h.control.evict_branch(&db.branch.id).await.unwrap();
    let c = h.connect(&db, &db.ep.id).await;
    assert_eq!(count(&c, "SELECT count(*) FROM t").await, 400);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn postgres_16() {
    version_roundtrip(16).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn postgres_17() {
    version_roundtrip(17).await;
}

// ── decoy roles ──

/// Everything the server says to `user` for `probe` through the proxy, until it hangs up.
async fn transcript(port: u16, endpoint: &str, user: &str, version: i32, extra: &[(&str, &str)], probe: Probe) -> Vec<Vec<u8>> {
    let options = format!("endpoint={endpoint}");
    let mut params = vec![("options", options.as_str())];
    params.extend_from_slice(extra);
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    s.write_all(&learn::startup(version, user, &params)).await.unwrap();
    learn::transcript(&mut s, probe).await
}

/// A decoy role (roll secrets' Postgres decoys) is refused by the proxy exactly as Postgres
/// refuses a wrong password: every probe gets the bytes a compute gives a role that doesn't exist,
/// on the pinned 16, 17 and 18 images, from what the proxy learned of each image. Its logins wake
/// no compute and each is told once; it's `NOLOGIN` in Postgres too, and dropping it ends it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_decoy_role_is_refused_as_a_wrong_password_is() {
    docker_only!();
    let h = harness!(true);
    // Every image's answers are learned at start, before any project or login needs them.
    wait_for("every compute image's answers, learned at start", Duration::from_secs(300), || async {
        let learned = h.control.store.compute_answers().unwrap();
        [16, 17, 18].iter().all(|v| learned.iter().any(|a| a.image == h.control.config.image(*v) && a.answers.is_some()))
    })
    .await;
    assert!(h.control.store.projects().unwrap().is_empty());
    let told: Arc<std::sync::Mutex<Vec<pg_control::DecoyLogin>>> = Arc::default();
    let t = told.clone();
    h.control.on_decoy_login(move |l| t.lock().unwrap().push(l.clone()));
    // Obviously fake, and as long as each other.
    let (decoy, missing) = ("roll_fakedecoy01", "roll_fakemissin1");
    for v in [18, 17, 16] {
        let db = h.project(Some(v)).await;
        let ep = &db.ep.id;
        let (status, made) = h.post(&format!("/v1/projects/{}/decoy-roles", db.project.id), json!({ "role": decoy })).await;
        assert_eq!((status, made["role"].as_str(), made["endpoint_id"].as_str()), (201, Some(decoy), Some(ep.as_str())), "{made}");
        // A name that exists can't be a decoy, nor can one twice.
        assert_eq!(h.post(&format!("/v1/projects/{}/decoy-roles", db.project.id), json!({ "role": "roll" })).await.0, 400);
        assert_eq!(h.post(&format!("/v1/projects/{}/decoy-roles", db.project.id), json!({ "role": decoy })).await.0, 409);
        let c = h.connect(&db, ep).await;
        let can_login: bool = c.query_one("SELECT rolcanlogin FROM pg_roles WHERE rolname = $1", &[&decoy]).await.unwrap().get(0);
        assert!(!can_login);

        // The image's answers were learned before the decoy was made.
        let image = h.control.config.image(v);
        assert!(image.contains("@sha256:"), "{image}");
        let learned = h.control.store.compute_answers().unwrap().into_iter().find(|a| a.image == image);
        assert!(learned.is_some_and(|a| a.answers.is_some()), "{image}");

        let before = told.lock().unwrap().len();
        let mut decoys = vec![];
        for (version, extra, probe) in probes() {
            decoys.push(shape(&transcript(h.proxy_port, ep, decoy, version, &extra, probe).await, decoy));
        }
        assert_eq!(told.lock().unwrap().len() - before, probes().len(), "one alert per login");
        for (i, (version, extra, probe)) in probes().into_iter().enumerate() {
            let real = shape(&transcript(h.proxy_port, ep, missing, version, &extra, probe).await, missing);
            assert_eq!(decoys[i], real, "Postgres {v}: {probe:?} {version:#x} {extra:?}");
        }
        // One role, one salt, as Postgres has.
        let salt = |t: Vec<Vec<u8>>| String::from_utf8_lossy(&t[1][9..]).split(",s=").nth(1).unwrap().to_string();
        let a = salt(transcript(h.proxy_port, ep, decoy, 3 << 16, &[], Probe::WrongPassword(b'n')).await);
        assert_eq!(a, salt(transcript(h.proxy_port, ep, decoy, 3 << 16, &[], Probe::WrongPassword(b'n')).await));

        let l = told.lock().unwrap().last().cloned().unwrap();
        assert_eq!((l.project_id.as_str(), l.endpoint_id.as_str(), l.role.as_str(), l.peer), (db.project.id.as_str(), ep.as_str(), decoy, Some("127.0.0.1".parse().unwrap())));
        drop(c);
        if v != 18 {
            continue;
        }

        // A suspended endpoint: refused as a wrong password, after as long as a start takes, and
        // it stays asleep. A real driver sees Postgres' own error.
        h.control.suspend(ep).await.unwrap();
        let n = told.lock().unwrap().len();
        let at = Instant::now();
        let mut cfg = tokio_postgres::Config::new();
        cfg.host("127.0.0.1").port(h.proxy_port).user(decoy).password("fake-decoy-password").dbname("main").options(format!("endpoint={ep}"));
        let Err(err) = cfg.connect(NoTls).await else { panic!("refused") };
        let took = at.elapsed();
        let db_err = err.as_db_error().unwrap_or_else(|| panic!("{err:?}"));
        assert_eq!((db_err.code(), db_err.message()), (&SqlState::INVALID_PASSWORD, format!("password authentication failed for user \"{decoy}\"").as_str()));
        assert_eq!((db_err.file(), db_err.routine()), (Some("auth.c"), Some("auth_failed")));
        assert_eq!(h.control.endpoint_or_404(ep).unwrap().state, EndpointState::Suspended);
        assert_eq!(h.docker_inspect(ep, "{{.State.Running}}").await, "false");
        assert_eq!(told.lock().unwrap().len(), n + 1);
        eprintln!("decoy refused on a suspended endpoint after {took:?}");
        // As long as an ordinary start (initdb's first start isn't one).
        assert!(took < Duration::from_secs(5), "{took:?}");
        // An image never learned here (a new pin): learned from a compute of its own, and the
        // endpoint still sleeps.
        h.control.forget_compute_answers().unwrap();
        let Err(err) = cfg.connect(NoTls).await else { panic!("refused") };
        assert_eq!(err.as_db_error().map(|e| e.code()), Some(&SqlState::INVALID_PASSWORD));
        assert!(h.control.store.compute_answers().unwrap().iter().any(|a| a.image == image && a.answers.is_some()));
        assert_eq!(h.control.endpoint_or_404(ep).unwrap().state, EndpointState::Suspended);
        assert_eq!(h.docker_inspect(ep, "{{.State.Running}}").await, "false");
        assert_eq!(told.lock().unwrap().len(), n + 2);
        let at = Instant::now();
        let Err(err) = h.connect_as(missing, "fake-password", ep).await else { panic!("refused") };
        eprintln!("a missing role refused on a suspended endpoint (a start) after {:?}", at.elapsed());
        assert_eq!(sql_state(&err), Some(&SqlState::INVALID_PASSWORD));

        // The read every login makes.
        let n = 20_000;
        let at = Instant::now();
        for _ in 0..n {
            assert!(h.control.store.decoy_at(ep, "roll").unwrap().is_none());
        }
        eprintln!("decoy lookup per login (not a decoy): {:?}", at.elapsed() / n);
        let at = Instant::now();
        for _ in 0..n {
            assert!(h.control.store.decoy_at(ep, decoy).unwrap().is_some());
        }
        eprintln!("decoy lookup per login (a decoy): {:?}", at.elapsed() / n);
        let at = Instant::now();
        for _ in 0..200 {
            h.connect(&db, ep).await;
        }
        eprintln!("a whole login through the proxy: {:?}", at.elapsed() / 200);

        // Dropping it: gone from Postgres and from the proxy (Postgres answers it now).
        let drop_url = format!("{}/v1/projects/{}/decoy-roles/{decoy}", h.api, db.project.id);
        assert_eq!(h.http.delete(&drop_url).send().await.unwrap().status().as_u16(), 204);
        assert_eq!(h.http.delete(&drop_url).send().await.unwrap().status().as_u16(), 204, "gone already is fine");
        assert!(!h.control.store.is_decoy_role(&db.project.id, decoy).unwrap());
        let c = h.connect(&db, ep).await;
        assert_eq!(count(&c, &format!("SELECT count(*) FROM pg_roles WHERE rolname = '{decoy}'")).await, 0);
        let n = told.lock().unwrap().len();
        let Err(err) = h.connect_as(decoy, "fake-decoy-password", ep).await else { panic!("refused") };
        assert_eq!(sql_state(&err), Some(&SqlState::INVALID_PASSWORD));
        assert_eq!(told.lock().unwrap().len(), n);
    }
}

// ── the pooled URL (docs/postgres/pooled-url.md, "Phase 2b": PgBouncer in the compute) ──

/// roll's compute image for `major` (`deploy/postgres` on `IMAGES`' base), built once a run.
async fn pooler_image(major: u32) {
    docker_only!();
    static BUILT: tokio::sync::Mutex<Vec<u32>> = tokio::sync::Mutex::const_new(Vec::new());
    let mut built = BUILT.lock().await;
    if built.contains(&major) {
        return;
    }
    let base = pg_control::config::IMAGES.iter().find(|(v, _)| *v == major).expect("a pinned image").1;
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../deploy/postgres");
    let out = tokio::process::Command::new("docker")
        .args(["build", "-q", "--build-arg", &format!("BASE={base}"), "-t", &POOLER_IMAGE.replace("{v}", &major.to_string()), dir])
        .output()
        .await
        .unwrap();
    assert!(out.status.success(), "building the compute image for {major}: {}", String::from_utf8_lossy(&out.stderr));
    built.push(major);
}

/// [`pooler_image`]'s tags, as `Config::image` takes them.
const POOLER_IMAGE: &str = "roll-pg-pooler-e2e:{v}";

/// A harness with the pooled URL on, on roll's compute image for Postgres 18: `$pool` servers a
/// pool (small, so servers swap between clients), each keeping `$prepared` statements.
macro_rules! pooled_harness {
    ($pool:expr) => {
        pooled_harness!($pool, 100)
    };
    ($pool:expr, $prepared:expr) => {{
        if std::env::var("ROLL_E2E").is_ok() {
            pooler_image(18).await;
        }
        match Harness::start_pooled($pool, $prepared, Some(POOLER_IMAGE.into())).await {
            Some(h) => h,
            None => return,
        }
    }};
}

impl Harness {
    /// A client of the endpoint's pooled URL (`<endpoint>-pooler`).
    async fn pooled(&self, user: &str, password: &str, endpoint: &str) -> Result<Client, tokio_postgres::Error> {
        self.connect_as(user, password, &format!("{endpoint}-pooler")).await
    }
}

/// The branch's own role and its password: what an app's `DATABASE_URL` signs in as.
async fn app_role(h: &Harness, db: &Db) -> (String, String) {
    let b = h.control.ensure_app_role(&db.project.id, &db.branch.id).await.unwrap();
    (b.id.clone(), b.app_password.unwrap())
}

/// The error a login that should fail failed with.
fn refused<T>(r: Result<T, tokio_postgres::Error>) -> tokio_postgres::Error {
    match r {
        Ok(_) => panic!("a login that should be refused got in"),
        Err(e) => e,
    }
}

fn code(e: &tokio_postgres::Error) -> String {
    e.as_db_error().map(|d| d.code().code().to_string()).unwrap_or_default()
}

/// A client of whatever listens on the host's `port` (a compute's front), not through the proxy.
async fn connect_at(port: u16, user: &str, password: &str) -> Result<Client, tokio_postgres::Error> {
    let mut cfg = tokio_postgres::Config::new();
    cfg.host("127.0.0.1").port(port).user(user).password(password).dbname("main");
    let (client, conn) = cfg.connect(NoTls).await?;
    tokio::spawn(conn);
    Ok(client)
}

/// The first value of the first row of roll's own SQL in database `db` of `endpoint`.
async fn internal_value(h: &Harness, endpoint: &str, db: &str, sql: &str) -> String {
    let r = h.control.query_internal_in(endpoint, db, sql).await.unwrap_or_else(|e| panic!("{sql}: {e}"));
    r.last().and_then(|r| r.rows.first()).and_then(|r| r.first().cloned().flatten()).unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pooled_url_shares_backends() {
    docker_only!();
    let h = Arc::new(pooled_harness!(2));
    let db = h.project(None).await;
    let (role, pw) = app_role(&h, &db).await;
    let ep = db.ep.id.clone();
    let su = Arc::new(h.connect(&db, &ep).await);
    // The pooler's server connections are the socket's: no client address.
    let servers = format!("SELECT count(*) FROM pg_stat_activity WHERE usename = '{role}' AND client_addr IS NULL");

    // 100 clients run their transactions on at most the pool's two servers.
    let first = h.pooled(&role, &pw, &ep).await.unwrap();
    first.batch_execute("CREATE TABLE hits (n int)").await.unwrap();
    let most = Arc::new(std::sync::atomic::AtomicI64::new(0));
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watcher = {
        let (su, most, done, servers) = (su.clone(), most.clone(), done.clone(), servers.clone());
        tokio::spawn(async move {
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                most.fetch_max(count(&su, &servers).await, std::sync::atomic::Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
    };
    let tasks: Vec<_> = (0..100)
        .map(|_| {
            let (h, role, pw, ep) = (h.clone(), role.clone(), pw.clone(), ep.clone());
            tokio::spawn(async move {
                let c = h.pooled(&role, &pw, &ep).await.unwrap_or_else(|e| panic!("a pooled login: {e:?}"));
                for i in 0..3 {
                    c.batch_execute("BEGIN; INSERT INTO hits VALUES (1); COMMIT").await.unwrap();
                    let v: i32 = c.query_one("SELECT $1::int + 1", &[&i]).await.unwrap().get(0);
                    assert_eq!(v, i + 1);
                }
                c
            })
        })
        .collect();
    let mut clients = Vec::new();
    for t in tasks {
        clients.push(t.await.unwrap());
    }
    done.store(true, std::sync::atomic::Ordering::Relaxed);
    watcher.await.unwrap();
    assert_eq!(count(&su, "SELECT count(*) FROM hits").await, 300);
    let most = most.load(std::sync::atomic::Ordering::Relaxed);
    assert!((1..=2).contains(&most), "{most} servers for 100 pooled clients");
    assert_eq!(h.control.connections(&ep), 1, "pooled clients aren't the compute's connections: only su is");
    drop(clients);

    // COPY both ways in a transaction, and a cancel that reaches the query.
    let c = first;
    c.batch_execute("CREATE TABLE bulk (id int, name text); BEGIN").await.unwrap();
    let sink = c.copy_in("COPY bulk FROM STDIN").await.unwrap();
    futures::pin_mut!(sink);
    sink.send(bytes::Bytes::from((0..10_000).map(|i| format!("{i}\tname-{i}\n")).collect::<String>())).await.unwrap();
    assert_eq!(sink.finish().await.unwrap(), 10_000);
    let out: Vec<_> = c.copy_out("COPY bulk TO STDOUT").await.unwrap().collect().await;
    assert!(out.into_iter().map(|b| b.unwrap().len()).sum::<usize>() > 100_000);
    c.batch_execute("COMMIT").await.unwrap();
    let token = c.cancel_token();
    let c = Arc::new(c);
    let sleeper = {
        let c = c.clone();
        tokio::spawn(async move { c.batch_execute("SELECT pg_sleep(30)").await })
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    token.cancel_query(NoTls).await.unwrap();
    let err = tokio::time::timeout(Duration::from_secs(10), sleeper).await.expect("the cancel took effect").unwrap().unwrap_err();
    assert_eq!(sql_state(&err), Some(&SqlState::QUERY_CANCELED));
    assert_eq!(count(&c, "SELECT count(*) FROM bulk").await, 10_000);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pooled_prepared_statements_follow_the_client() {
    docker_only!();
    // One server, keeping 5 statements.
    let h = pooled_harness!(1, 5);
    let db = h.project(None).await;
    let (role, pw) = app_role(&h, &db).await;
    let ep = db.ep.id.clone();
    let (a, b) = (h.pooled(&role, &pw, &ep).await.unwrap(), h.pooled(&role, &pw, &ep).await.unwrap());

    // tokio-postgres names both `s0`; one server runs both, transaction by transaction.
    let sa = a.prepare("SELECT 1000 + $1::int").await.unwrap();
    let sb = b.prepare("SELECT 2000 + $1::int").await.unwrap();
    tokio::join!(
        async {
            for i in 0..100 {
                assert_eq!(a.query_one(&sa, &[&i]).await.unwrap().get::<_, i32>(0), 1000 + i);
            }
        },
        async {
            for i in 0..100 {
                assert_eq!(b.query_one(&sb, &[&i]).await.unwrap().get::<_, i32>(0), 2000 + i);
            }
        }
    );

    // Prepared in one transaction, run in the next, after another client's.
    a.batch_execute("BEGIN").await.unwrap();
    let s = a.prepare("SELECT 'x' || $1::text").await.unwrap();
    a.batch_execute("COMMIT").await.unwrap();
    b.query_one("SELECT 1", &[]).await.unwrap();
    assert_eq!(a.query_one(&s, &[&"y"]).await.unwrap().get::<_, String>(0), "xy");

    // 20 statements on a server that keeps 5: evicted and parsed again, never an error.
    let mut kept = Vec::new();
    for i in 0..20 {
        kept.push(a.prepare(&format!("SELECT {i} + $1::int")).await.unwrap());
    }
    for _ in 0..3 {
        for (i, s) in kept.iter().enumerate() {
            assert_eq!(a.query_one(s, &[&1i32]).await.unwrap().get::<_, i32>(0), i as i32 + 1);
        }
        b.query_one("SELECT 1", &[]).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pooled_url_logins() {
    docker_only!();
    let h = pooled_harness!(2);
    let (a, b) = (h.project(None).await, h.project(None).await);
    let (ra, pa) = app_role(&h, &a).await;
    let (rb, pb) = app_role(&h, &b).await;
    let ep = a.ep.id.clone();
    let su = h.connect(&a, &ep).await;
    su.batch_execute(
        "CREATE ROLE nologin_r NOLOGIN PASSWORD 'pw-n'; CREATE ROLE expired_r LOGIN PASSWORD 'pw-e' VALID UNTIL '2000-01-01'; \
         CREATE ROLE repl_r LOGIN REPLICATION PASSWORD 'pw-r'; CREATE ROLE super_r LOGIN SUPERUSER PASSWORD 'pw-s'; \
         DO $$ BEGIN EXECUTE format('CREATE ROLE issued LOGIN PASSWORD %L VALID UNTIL %L', 'issued-pw', (now() + interval '6 seconds')::text); END $$",
    )
    .await
    .unwrap();
    let old = h.pooled(&ra, &pa, &ep).await.expect("the branch's role logs in");
    assert_eq!(count(&old, "SELECT 1::bigint").await, 1);

    // The lookup as the pg-engine coordinator set it: its owner holds only the six columns of
    // pg_authid it reads, and only the pooler's login may call it. It always answers one row with
    // a verifier, the same each time for a name. (An owner may always call its own function.)
    let grants = "SELECT concat_ws(' ', \
        (SELECT string_agg(attname, ',' ORDER BY attname) FROM pg_attribute WHERE attrelid = 'pg_authid'::regclass AND attnum > 0 \
           AND has_column_privilege('roll_pooler_owner', 'pg_authid'::regclass, attnum, 'SELECT')), \
        has_table_privilege('roll_pooler_owner', 'pg_authid', 'SELECT'), \
        (SELECT rolcanlogin OR rolsuper FROM pg_roles WHERE rolname = 'roll_pooler_owner'), \
        (SELECT prosecdef AND proconfig = ARRAY['search_path=pg_catalog, pg_temp'] AND proowner = 'roll_pooler_owner'::regrole FROM pg_proc WHERE oid = 'roll_pooler.lookup(text)'::regprocedure), \
        has_function_privilege('roll_pooler', 'roll_pooler.lookup(text)', 'EXECUTE'), \
        (SELECT string_agg(rolname, ',' ORDER BY rolname) FROM pg_roles r WHERE has_function_privilege(r.oid, 'roll_pooler.lookup(text)', 'EXECUTE') AND NOT r.rolsuper))";
    let granted = "rolcanlogin,rolname,rolpassword,rolreplication,rolsuper,rolvaliduntil f f t t roll_pooler,roll_pooler_owner";
    assert_eq!(internal_value(&h, &ep, "postgres", grants).await, granted);
    let rows = "SELECT concat_ws(' ', count(*), count(l.passwd), \
        (SELECT passwd FROM roll_pooler.lookup('ghost_role')) = (SELECT passwd FROM roll_pooler.lookup('ghost_role')), \
        (SELECT passwd FROM roll_pooler.lookup('ghost_role')) <> (SELECT passwd FROM roll_pooler.lookup('other_ghost'))) \
        FROM unnest(ARRAY['ghost_role', 'roll', 'roll_pooler', 'nologin_r', 'expired_r', 'repl_r', 'super_r']) n, LATERAL roll_pooler.lookup(n) l";
    assert_eq!(internal_value(&h, &ep, "postgres", rows).await, "7 7 t t");

    // Every refusal is the same one: a wrong password; no such role; the superuser; the pooler's
    // own roles; a role that may not log in, whose VALID UNTIL passed, that may replicate, or
    // that's a superuser; another project's role.
    let mut seen = std::collections::BTreeSet::new();
    for (user, password) in [
        (ra.as_str(), "wrong"),
        ("ghost_role", "whatever"),
        ("roll", a.project.password.as_str()),
        ("roll_pooler", "x"),
        ("roll_pooler_owner", "x"),
        ("nologin_r", "pw-n"),
        ("expired_r", "pw-e"),
        ("repl_r", "pw-r"),
        ("super_r", "pw-s"),
        (rb.as_str(), pb.as_str()),
    ] {
        let err = refused(h.pooled(user, password, &ep).await);
        let d = err.as_db_error().unwrap_or_else(|| panic!("{user}: {err:?}"));
        seen.insert(format!("{} {} {}", d.severity(), d.code().code(), d.message().replace(user, "<user>")));
    }
    assert_eq!(seen.len(), 1, "{seen:?}");
    let refusal = seen.into_iter().next().unwrap();
    assert!(refusal.contains("authentication failed"), "{refusal}");
    // A decoy's login is reported, and refused the same way.
    let told: Arc<std::sync::Mutex<Vec<pg_control::DecoyLogin>>> = Arc::default();
    let t = told.clone();
    h.control.on_decoy_login(move |l| t.lock().unwrap().push(l.clone()));
    h.control.create_decoy_role(&a.project.id, "roll_fakedecoy09").await.unwrap();
    let err = refused(h.pooled("roll_fakedecoy09", "whatever", &ep).await);
    let d = err.as_db_error().unwrap();
    assert_eq!(format!("{} {} {}", d.severity(), d.code().code(), d.message().replace("roll_fakedecoy09", "<user>")), refusal);
    assert_eq!(told.lock().unwrap().len(), 1);

    // A role logs in until its VALID UNTIL, and not at the next login after.
    let issued = h.pooled("issued", "issued-pw", &ep).await.expect("an issued role logs in");
    assert_eq!(count(&issued, "SELECT 1::bigint").await, 1);
    tokio::time::sleep(Duration::from_secs(7)).await;
    refused(h.pooled("issued", "issued-pw", &ep).await);

    // A rotation takes effect at the next login: the old password is refused, the new one logs
    // in, and ending the sessions from before it ends the old client only (PgBouncer's
    // connect_time is to the second: the new one logs in a second later).
    let (branch, _, at) = h.control.rotate_app_role(&a.project.id, &a.branch.id).await.unwrap();
    let pa2 = branch.app_password.unwrap();
    refused(h.pooled(&ra, &pa, &ep).await);
    assert_eq!(count(&old, "SELECT 1::bigint").await, 1, "sessions stay, as Postgres keeps them");
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let new = h.pooled(&ra, &pa2, &ep).await.unwrap();
    assert!(h.control.end_app_sessions(&a.project.id, &a.branch.id, None, at).await.unwrap() >= 1);
    assert!(old.query_one("SELECT 1", &[]).await.is_err(), "the old client was ended");
    assert_eq!(count(&new, "SELECT 1::bigint").await, 1);

    // Each endpoint's pooled port is its own compute's: A's reaches A's data, and B's role isn't
    // a role there.
    let cb = h.pooled(&rb, &pb, &b.ep.id).await.unwrap();
    new.batch_execute("CREATE TABLE whose (p text); INSERT INTO whose VALUES ('a')").await.unwrap();
    cb.batch_execute("CREATE TABLE whose (p text); INSERT INTO whose VALUES ('b')").await.unwrap();
    let port_a = h.control.endpoint_or_404(&ep).unwrap().pooled_port.expect("A's pooled port");
    assert_ne!(Some(port_a), h.control.endpoint_or_404(&b.ep.id).unwrap().pooled_port);
    let at_a = connect_at(port_a, &ra, &pa2).await.unwrap();
    assert_eq!(at_a.query_one("SELECT p FROM whose", &[]).await.unwrap().get::<_, String>(0), "a");
    refused(connect_at(port_a, &rb, &pb).await);
    assert_eq!(cb.query_one("SELECT p FROM whose", &[]).await.unwrap().get::<_, String>(0), "b");

    // Drift (an operator's grants) is taken back at the compute's next first pooled login.
    let drift = format!("GRANT EXECUTE ON FUNCTION roll_pooler.lookup(text) TO PUBLIC; GRANT SELECT (rolname, rolpassword) ON pg_authid TO \"{ra}\"; GRANT pg_monitor TO roll_pooler");
    h.control.query_internal_in(&ep, "postgres", &drift).await.unwrap();
    assert_ne!(internal_value(&h, &ep, "postgres", grants).await, granted);
    h.control.suspend(&ep).await.unwrap();
    let c = h.pooled(&ra, &pa2, &ep).await.unwrap();
    assert_eq!(count(&c, "SELECT 1::bigint").await, 1);
    assert_eq!(internal_value(&h, &ep, "postgres", grants).await, granted);
    let others = "SELECT count(*) FROM pg_attribute a, aclexplode(a.attacl) x WHERE a.attrelid = 'pg_authid'::regclass AND x.grantee <> 'roll_pooler_owner'::regrole";
    assert_eq!(internal_value(&h, &ep, "postgres", others).await, "0");
    assert_eq!(internal_value(&h, &ep, "postgres", "SELECT count(*) FROM pg_auth_members WHERE member = 'roll_pooler'::regrole").await, "0");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pooled_url_lets_the_compute_sleep() {
    docker_only!();
    let h = pooled_harness!(2);
    let db = h.project(None).await;
    let (role, pw) = app_role(&h, &db).await;
    let ep = db.ep.id.clone();
    let idle = h.pooled(&role, &pw, &ep).await.unwrap();
    seed(&idle, 10).await;
    let busy = h.pooled(&role, &pw, &ep).await.unwrap();
    h.control.update_endpoint(&ep, None, None, Some(1)).await.unwrap();
    // The data directory's own HBA file trusts nothing either: initdb's asks for SCRAM.
    let hba = || pg_control::compute::host_pgdata(&h.control.branch_path(&h.control.branch_in(&db.project.id, &db.branch.id).unwrap()), 18).join("pg_hba.conf");
    let check = concat!(env!("CARGO_MANIFEST_DIR"), "/../../deploy/postgres/check-hba.sh");
    assert!(std::process::Command::new("sh").arg(check).arg(hba()).status().unwrap().success(), "a new cluster's HBA file");

    // A pooled query that runs past the suspend timeout, sending nothing while it waits, keeps the
    // compute up: the pooler has a server serving it.
    let started = Instant::now();
    let (query, ()) = tokio::join!(busy.batch_execute("SELECT pg_sleep(4)"), async {
        tokio::time::sleep(Duration::from_millis(2500)).await;
        reconciler::scale(&h.control, &mut HashMap::new()).await.unwrap();
        assert_eq!(h.control.endpoint_or_404(&ep).unwrap().state, EndpointState::Running, "suspended under a running pooled query");
    });
    query.unwrap();
    assert!(started.elapsed() >= Duration::from_secs(4));

    // Connected pooled clients with nothing running don't keep it awake: it suspends, and each
    // gets a clean error (a closed connection), never a hang.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    reconciler::scale(&h.control, &mut HashMap::new()).await.unwrap();
    assert_eq!(h.control.endpoint_or_404(&ep).unwrap().state, EndpointState::Suspended);
    for c in [&idle, &busy] {
        let err = tokio::time::timeout(Duration::from_secs(10), c.query_one("SELECT 1", &[])).await.expect("no hang").unwrap_err();
        assert!(code(&err) == "57P01" || err.is_closed(), "{err:?}");
    }
    // A client in a query when the compute stops (by hand here) gets Postgres' 57P01.
    h.control.update_endpoint(&ep, None, None, Some(0)).await.unwrap();
    let c = Arc::new(h.pooled(&role, &pw, &ep).await.unwrap());
    let running = {
        let c = c.clone();
        tokio::spawn(async move { c.batch_execute("SELECT pg_sleep(60)").await })
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    h.control.suspend(&ep).await.unwrap();
    let err = tokio::time::timeout(Duration::from_secs(10), running).await.expect("no hang").unwrap().unwrap_err();
    assert!(code(&err) == "57P01" || err.is_closed(), "{err:?}");

    // A new connection wakes it. From a suspended compute to a pooled client's first answer, as
    // the design measured (+219 ms over a direct one; docs/postgres/pooled-url.md, "Phase 2b").
    let mut took = Vec::new();
    for _ in 0..10 {
        h.control.suspend(&ep).await.unwrap();
        let started = Instant::now();
        let c = h.pooled(&role, &pw, &ep).await.unwrap();
        assert_eq!(count(&c, "SELECT count(*) FROM t").await, 10);
        took.push(started.elapsed());
    }
    // Started again, the data directory's HBA file is the image's.
    assert_eq!(std::fs::read_to_string(hba()).unwrap(), include_str!("../../../deploy/postgres/pg_hba.conf"));
    took.sort();
    let p95 = took[(took.len() * 95).div_ceil(100) - 1];
    eprintln!("wake to the first pooled answer: p50 {:?}, p95 {p95:?}", took[took.len() / 2]);
    assert!(p95 < Duration::from_secs(5), "wake to the first pooled answer, p95 {p95:?}: {took:?}");
}

/// One image a major: PgBouncer starts in 16's and 17's computes too (18 is every test above's),
/// and a SCRAM login goes through it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_compute_image_pools_on_every_major() {
    docker_only!();
    if std::env::var("ROLL_E2E").is_ok() {
        tokio::join!(pooler_image(16), pooler_image(17));
    }
    let h = pooled_harness!(2);
    for v in [16, 17] {
        let project = h.control.create_project(&unique("db"), Some(v)).await.unwrap();
        let branch = h.control.branch_in(&project.id, "main").unwrap();
        let b = h.control.ensure_app_role(&project.id, &branch.id).await.unwrap();
        let ep = h.primary(&branch).id;
        let c = h.pooled(&b.id, b.app_password.as_deref().unwrap(), &ep).await.unwrap_or_else(|e| panic!("{v}: {e:?}"));
        let version: String = c.query_one("SELECT current_setting('server_version_num')", &[]).await.unwrap().get(0);
        assert!(version.starts_with(&v.to_string()), "{version}");
    }
}

/// A compute whose image has no pooler (an operator's own, the stock images) has no pooled URL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_compute_without_a_pooler_has_no_pooled_url() {
    docker_only!();
    let Some(h) = Harness::start_pooled(2, 100, None).await else { return };
    let db = h.project(None).await;
    let (role, pw) = app_role(&h, &db).await;
    // Asked while it sleeps, it isn't woken just to say so.
    h.control.suspend(&db.ep.id).await.unwrap();
    let err = refused(h.pooled(&role, &pw, &db.ep.id).await);
    assert_eq!(code(&err), "0A000", "{err:?}");
    assert_eq!(h.control.endpoint_or_404(&db.ep.id).unwrap().state, EndpointState::Suspended);
    assert!(h.connect_as(&role, &pw, &db.ep.id).await.is_ok(), "its direct URL works");
}

/// The pooled URL's throughput on prepared statements, one transaction each, against
/// docs/postgres/pooled-url.md's numbers: a few seconds, three times.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement: ROLL_E2E=1 cargo test -p pg-control --test e2e pooled_throughput -- --ignored --nocapture"]
async fn pooled_throughput() {
    docker_only!();
    let h = pooled_harness!(4);
    let db = h.project(None).await;
    let (role, pw) = app_role(&h, &db).await;
    let mut clients = Vec::new();
    for _ in 0..8 {
        let c = h.pooled(&role, &pw, &db.ep.id).await.unwrap();
        let stmts = vec![
            c.prepare("SELECT $1::int + 1").await.unwrap(),
            c.prepare("SELECT relname FROM pg_class WHERE oid = $1::int::oid").await.unwrap(),
            c.prepare("SELECT count(*) FROM pg_attribute WHERE attrelid = $1::int::oid").await.unwrap(),
        ];
        clients.push(Arc::new((c, stmts)));
    }
    for run in 1..=3 {
        let until = Instant::now() + Duration::from_secs(3);
        let tasks: Vec<_> = clients
            .iter()
            .cloned()
            .map(|cs| {
                tokio::spawn(async move {
                    let (c, stmts) = &*cs;
                    let mut n = 0u64;
                    while Instant::now() < until {
                        c.query(&stmts[n as usize % 3], &[&1259i32]).await.unwrap();
                        n += 1;
                    }
                    n
                })
            })
            .collect();
        let mut total = 0;
        for t in tasks {
            total += t.await.unwrap();
        }
        eprintln!("pooled, run {run}: {} transactions/s", total / 3);
    }
}

// ── roll's engine ──

/// A project on roll's engine: its data is in object storage and nowhere else once its compute
/// sleeps, a branch is a copy of its own, and it goes back in time.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn engine_branches_and_restores() {
    engine_only!();
    let h = harness!();
    let db = h.project(None).await;
    let c = h.connect(&db, &db.ep.id).await;
    seed(&c, 500).await;
    let stored = async |b: &Branch| h.control.objects.list(&pg_control::engine::prefix(b.dir_name())).await.unwrap().len();

    // From a running parent; writes on either side stay there.
    let dev = h.control.create_branch(&db.project.id, "dev", None, None).await.unwrap();
    let dev_ep = h.primary(&dev);
    let d = h.connect(&db, &dev_ep.id).await;
    d.batch_execute("INSERT INTO t VALUES (100001, 'dev only')").await.unwrap();
    c.batch_execute("DELETE FROM t WHERE id <= 100").await.unwrap();
    assert_eq!((count(&d, "SELECT count(*) FROM t").await, count(&c, "SELECT count(*) FROM t").await), (501, 400));
    let dev = h.control.ensure_app_role(&db.project.id, &dev.id).await.unwrap();
    let password = dev.app_password.clone().unwrap();
    h.connect_as(&dev.id, &password, &dev_ep.id).await.unwrap().batch_execute("ALTER TABLE t ADD COLUMN app_note text").await.unwrap();
    assert!(h.connect_as(&dev.id, &password, &db.ep.id).await.is_err(), "the parent's endpoint doesn't know its role");

    // A reset: the parent's rows, the same endpoint, role and password.
    drop(d);
    let reset = h.control.reset_branch(&db.project.id, &dev.id, false, None).await.unwrap();
    assert_eq!(h.primary(&reset).id, dev_ep.id);
    assert_eq!(stored(&dev).await, 0, "what it had before is gone");
    let d = h.connect_as(&dev.id, &password, &dev_ep.id).await.unwrap();
    assert_eq!(count(&d, "SELECT count(*) FROM t").await, 400);
    drop(d);

    // Back in time, on a branch and in place.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let good = unix_now();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    c.batch_execute("DROP TABLE t").await.unwrap();
    let was = h.control.create_branch(&db.project.id, "was", None, Some(Target::Time(good))).await.unwrap();
    assert_eq!(count(&h.connect(&db, &h.primary(&was).id).await, "SELECT count(*) FROM t").await, 400);
    drop(c);
    let kept = h.control.restore_branch(&db.project.id, &db.branch.id, Target::Time(good), None).await.unwrap();
    let c = h.connect(&db, &db.ep.id).await;
    assert_eq!(count(&c, "SELECT count(*) FROM t").await, 400);
    let k = h.connect(&db, &h.primary(&kept).id).await;
    assert_eq!(count(&k, "SELECT count(*) FROM pg_tables WHERE tablename = 't'").await, 0, "what it held before the restore");
    let history = h.control.history(&db.branch.id).await.unwrap();
    assert!(history.start.is_some_and(|s| s <= good) && history.end >= Some(good), "still before the restore");
    let old = h.control.create_branch(&db.project.id, "too-old", None, Some(Target::Time(good - 86_400 * 30))).await;
    assert!(old.is_err(), "before its history");

    // Suspended, it has nothing here; the next connection reads it back.
    c.batch_execute("INSERT INTO t VALUES (9001, 'after')").await.unwrap();
    drop((c, k));
    for e in h.control.store.endpoints(&db.project.id).unwrap() {
        h.control.suspend(&e.id).await.unwrap();
    }
    assert_eq!(std::fs::read_dir(h.home.join("engine")).unwrap().count(), 0, "a stopped compute leaves nothing on the disk");
    assert_eq!(count(&h.connect(&db, &db.ep.id).await, "SELECT count(*) FROM t").await, 401);

    // Gone with everything it stored.
    h.control.delete_project(&db.project.id).await.unwrap();
    for b in [&db.branch, &reset, &was, &kept] {
        assert_eq!(stored(b).await, 0, "{}", b.name);
    }
}

/// An engine that dies takes nothing it acknowledged with it, and isn't metered from then on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_engine_that_dies_starts_again() {
    engine_only!();
    let h = harness!();
    let (db, other) = (h.project(None).await, h.project(None).await);
    let c = h.connect(&db, &db.ep.id).await;
    let o = h.connect(&other, &other.ep.id).await;
    seed(&c, 100).await;
    seed(&o, 7).await;
    let found = std::process::Command::new("pkill").args(["-9", "-f", &format!("roll-engine.*{}", db.ep.id)]).status().unwrap();
    assert!(found.success(), "its process");
    wait_for("the engine to be seen gone", Duration::from_secs(10), || async {
        reconciler::scale(&h.control, &mut HashMap::new()).await.unwrap();
        h.control.endpoint_or_404(&db.ep.id).unwrap().state == EndpointState::Suspended
    })
    .await;
    assert_eq!(count(&o, "SELECT count(*) FROM t").await, 7, "another's goes on");
    let c = h.connect(&db, &db.ep.id).await;
    assert_eq!(count(&c, "SELECT count(*) FROM t").await, 100);
}
