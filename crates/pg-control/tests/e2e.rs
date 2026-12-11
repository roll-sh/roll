//! End-to-end tests for serverless Postgres: a real control plane, proxy and Postgres computes in
//! Docker, driven over the wire protocol with a real driver and over the HTTP API.
//!
//! They need Docker and the compute images (`pg_control::config::IMAGES`), so they only run with
//! `ROLL_E2E=1` (`scripts/test-postgres.sh` sets it). Optional:
//! - `ROLL_E2E_S3_BUCKET` (+ `ROLL_E2E_S3_ENDPOINT`, AWS env vars) to use S3 instead of a directory

use futures::{SinkExt, StreamExt};
use pg_control::compute::{EDGE_NETWORK, container_name, front_name, project_network};
use pg_control::history::Target;
use pg_control::store::{Branch, Endpoint, EndpointState, LocalState, Project};
use pg_control::{Config, Control, SqlAs, api, reconciler};
use pg_proxy::decoy::learn::{self, Probe, probes, shape};
use pg_proxy::pool::Limits;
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

impl Harness {
    async fn start(learn_answers_at_start: bool) -> Option<Self> {
        Self::start_with(learn_answers_at_start, true).await
    }

    /// `tenant_superuser`: off as on roll's hosted fleet (`Config::tenant_superuser`).
    async fn start_with(learn_answers_at_start: bool, tenant_superuser: bool) -> Option<Self> {
        Self::start_full(learn_answers_at_start, tenant_superuser, None).await
    }

    /// With the pooled URL on, at `limits` (docs/postgres/pooled-url.md).
    async fn start_pooled(limits: Limits) -> Option<Self> {
        Self::start_full(false, true, Some(limits)).await
    }

    async fn start_full(learn_answers_at_start: bool, tenant_superuser: bool, pooler: Option<Limits>) -> Option<Self> {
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
        config.public_port = proxy_listen.port();
        config.learn_answers_at_start = learn_answers_at_start;
        config.tenant_superuser = tenant_superuser;
        config.pooler = pooler;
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
        self.wait_for_base(&branch.id).await;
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
    store.install(&roll_edge::tls::self_signed(&hosts.all_cert_names()).unwrap().parse().unwrap());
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
    assert_eq!(h.docker_inspect(&db.ep.id, "{{.State.Running}}").await, "false");

    // The next connection wakes it, with the data intact.
    let started = Instant::now();
    let c = h.connect(&db, &db.ep.id).await;
    assert_eq!(count(&c, "SELECT count(*) FROM t").await, 1000);
    eprintln!("cold start: {:?}", started.elapsed());
    assert_eq!(h.control.endpoint_or_404(&db.ep.id).unwrap().state, EndpointState::Running);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_resize_keeps_sessions() {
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
    let rows = h.control.query(&db.ep.id, "SELECT count(*) FROM t", SqlAs::ReadOnly).await.unwrap();
    assert_eq!(rows[0].rows[0][0].as_deref(), Some("10"));
    // It sees what other sessions run (slow-query and health tools read it), not "<insufficient privilege>".
    let rows = h.control.query(&db.ep.id, "SELECT count(*) FROM pg_stat_activity WHERE query = '<insufficient privilege>'", SqlAs::ReadOnly).await.unwrap();
    assert_eq!(rows[0].rows[0][0].as_deref(), Some("0"));
    // Its session names who sent it (an agent's queries in `postgres_activity`), whatever else
    // the tag held.
    let rows = h.control.query_tagged(&db.ep.id, "SELECT current_setting('application_name')", SqlAs::ReadOnly, "roll tok_a1' x=y").await.unwrap().results;
    assert_eq!(rows[0].rows[0][0].as_deref(), Some("roll tok_a1 xy"));
    for sql in [
        "INSERT INTO t VALUES (99, 'x')",
        "SET default_transaction_read_only = off; DELETE FROM t",
        "COMMIT; BEGIN READ WRITE; DROP TABLE t",
        "CREATE TABLE sneaky (id int)",
        "ALTER ROLE roll PASSWORD 'x'",
    ] {
        assert!(h.control.query(&db.ep.id, sql, SqlAs::ReadOnly).await.is_err(), "{sql} ran read-only");
    }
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
    let (status, q) = h.sql(&db.ep.id, "COPY (SELECT 1) TO PROGRAM 'true'").await;
    assert_eq!(status, 200, "{q}");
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
    let none = h.control.query(&db.ep.id, "SELECT 1", SqlAs::App).await.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(none.contains("no role of its own"), "a branch without a role: {none}");
    h.control.ensure_app_role(&db.project.id, &dev.id).await.unwrap();
    assert!(!is_super(&look, &dev.id).await, "giving the app role its objects made it a superuser");
    drop(look);
    let empty = h.control.create_branch_with(&db.project.id, "dev-empty", Some(&dev.id), None, true).await.unwrap();
    let e = catalog_only(&h, &db, &h.primary(&empty).id).await;
    assert_eq!(count(&e, "SELECT count(*) FROM public.t").await, 0);
    assert_eq!(count(&e, "SELECT count(*) FROM pg_tables WHERE tablename = 'kept'").await, 0, "a trigger kept the rows");
    // The trigger is the app's, as it was.
    assert_eq!(count(&e, "SELECT count(*) FROM pg_trigger WHERE tgname = 'keep_rows' AND tgenabled = 'A'").await, 1);
    assert!(!is_super(&e, &dev.id).await, "the app role made itself a superuser while its copy was emptied");

    // On the root branch the owner is `roll_owner`, which a write-only grant's SQL is a member
    // of: the same plant, then a decoy role made and dropped, and both kinds of query.
    let writer = SqlAs::Writer { may_drop: true };
    h.control.query(&db.ep.id, "SELECT 1", writer).await.unwrap();
    h.control.query(&db.ep.id, &planted("CREATE ROLE sneaky SUPERUSER LOGIN"), writer).await.unwrap();
    h.control.create_decoy_role(&db.project.id, "roll_fakedecoy02").await.unwrap();
    h.control.drop_decoy_role(&db.project.id, "roll_fakedecoy02").await.unwrap();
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
    for v in [16, 18] {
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
        h.control.create_decoy_role(&db.project.id, "roll_fakedecoy03").await.unwrap();
        h.control.drop_decoy_role(&db.project.id, "roll_fakedecoy03").await.unwrap();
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
    for v in [16, 18] {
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
    for v in [16, 18] {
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
    for v in [16, 18] {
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
        app.batch_execute(&plant).await.unwrap();
        let empty = h.control.create_branch_with(&db.project.id, "empty", Some(&db.branch.id), None, true).await.unwrap_or_else(|e| panic!("{v}: emptying a copy: {e}"));
        let e = h.connect(&db, &h.primary(&empty).id).await;
        e.batch_execute("SET ROLE NONE; SET search_path = pg_catalog, pg_temp").await.unwrap();
        assert!(settings(&e).await.contains(&planted), "{v}: the copy didn't carry the setting, so emptying it wasn't tested");
        assert_eq!(count(&e, "SELECT count(*) FROM public.people").await + count(&e, "SELECT count(*) FROM public.audit").await, 0, "{v}: rows stayed in the copy");
        drop(e);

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
        assert_eq!(sql_state(&denied), Some(&SqlState::INSUFFICIENT_PRIVILEGE), "{sql}: {denied:?}");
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

// ── the pooled URL (docs/postgres/pooled-url.md) ──

macro_rules! pooled_harness {
    ($limits:expr) => {
        match Harness::start_pooled($limits).await {
            Some(h) => h,
            None => return,
        }
    };
}

/// Small limits, so backends swap between clients.
fn small(pool_size: usize) -> Limits {
    Limits { pool_size, wait: Duration::from_secs(2), ..Limits::default() }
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

/// A client of the proxy speaking the protocol by hand, for what no driver here sends (an unnamed
/// statement bound after its transaction ended).
struct Raw {
    s: tokio::net::TcpStream,
    inbox: pg_proxy::protocol::Inbox,
}

impl Raw {
    /// Logged in to `endpoint` (`<id>` directly, `<id>-pooler` pooled) as `user`.
    async fn login(h: &Harness, user: &str, password: &str, endpoint: &str) -> Raw {
        use pg_proxy::protocol::{Inbox, encode_startup, message};
        use postgres_protocol::authentication::sasl::{ChannelBinding, ScramSha256};
        // A small receive buffer, so a client that reads slowly holds the proxy back soon.
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.set_recv_buffer_size(64 * 1024).unwrap();
        let mut s = socket.connect(std::net::SocketAddr::from(([127, 0, 0, 1], h.proxy_port))).await.unwrap();
        let params = [("user", user), ("database", "main"), ("options", &format!("endpoint={endpoint}"))].map(|(k, v)| (k.to_string(), v.to_string()));
        s.write_all(&encode_startup(196608, &params)).await.unwrap();
        let mut inbox = Inbox::default();
        assert_eq!(inbox.next(&mut s, 1 << 16).await.unwrap().0, b'R');
        let mut scram = ScramSha256::new(password.as_bytes(), ChannelBinding::unsupported());
        let first = [&b"SCRAM-SHA-256\0"[..], &(scram.message().len() as i32).to_be_bytes(), scram.message()].concat();
        s.write_all(&message(b'p', &first)).await.unwrap();
        let (_, challenge) = inbox.next(&mut s, 1 << 16).await.unwrap();
        scram.update(&challenge[4..]).unwrap();
        s.write_all(&message(b'p', scram.message())).await.unwrap();
        let mut raw = Raw { s, inbox };
        raw.until_ready().await;
        raw
    }

    async fn until_ready(&mut self) -> Vec<(u8, Vec<u8>)> {
        let mut got = Vec::new();
        loop {
            let (tag, body) = tokio::time::timeout(Duration::from_secs(10), self.inbox.next(&mut self.s, 1 << 20)).await.expect("an answer").unwrap();
            got.push((tag, body.to_vec()));
            if tag == b'Z' {
                return got;
            }
        }
    }

    /// `messages` sent, and what came back up to a `ReadyForQuery`.
    async fn send(&mut self, messages: &[bytes::BytesMut]) -> Vec<(u8, Vec<u8>)> {
        self.s.write_all(&messages.concat()).await.unwrap();
        self.until_ready().await
    }
}

/// The protocol's messages, for [`Raw`].
mod wire {
    use bytes::BytesMut;
    use pg_proxy::protocol::message;

    pub fn parse(name: &str, sql: &str) -> BytesMut {
        message(b'P', &[name.as_bytes(), b"\0", sql.as_bytes(), b"\0", &0i16.to_be_bytes()].concat())
    }
    pub fn bind(stmt: &str) -> BytesMut {
        message(b'B', &[b"\0", stmt.as_bytes(), b"\0", &0i16.to_be_bytes(), &0i16.to_be_bytes(), &0i16.to_be_bytes()].concat())
    }
    pub fn execute() -> BytesMut {
        message(b'E', &[&b"\0"[..], &0i32.to_be_bytes()].concat())
    }
    pub fn describe(stmt: &str) -> BytesMut {
        message(b'D', &[b"S", stmt.as_bytes(), b"\0"].concat())
    }
    pub fn sync() -> BytesMut {
        message(b'S', &[])
    }
    /// The statement `name` run: `Bind`, `Execute`.
    pub fn run(name: &str) -> [BytesMut; 2] {
        [bind(name), execute()]
    }
}

/// What a session's answers come to: the first value of each `DataRow`, and each error's code.
fn answered(got: &[(u8, Vec<u8>)]) -> Vec<String> {
    got.iter()
        .filter_map(|(tag, body)| match tag {
            b'D' => {
                let len = i32::from_be_bytes(body[2..6].try_into().unwrap()) as usize;
                Some(String::from_utf8_lossy(&body[6..6 + len]).into_owned())
            }
            b'E' => Some(format!("error {}", pg_proxy::protocol::error_fields(body).0)),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pooled_url_shares_backends() {
    let h = pooled_harness!(Limits { pool_size: 2, wait: Duration::from_secs(30), ..Limits::default() });
    let db = h.project(None).await;
    let (role, pw) = app_role(&h, &db).await;
    let ep = db.ep.id.clone();
    let backends = format!("SELECT count(*) FROM pg_stat_activity WHERE usename = '{role}'");

    // 300 clients, more than the compute's 200 connections, run their transactions on at most two
    // backends. (Opening 300 directly instead runs a small test compute out of memory.)
    let su = Arc::new(h.connect(&db, &ep).await);
    let first = h.pooled(&role, &pw, &ep).await.unwrap();
    first.batch_execute("CREATE TABLE hits (n int)").await.unwrap();
    let most = Arc::new(std::sync::atomic::AtomicI64::new(0));
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watcher = {
        let (su, most, done, backends) = (su.clone(), most.clone(), done.clone(), backends.clone());
        tokio::spawn(async move {
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                most.fetch_max(count(&su, &backends).await, std::sync::atomic::Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
    };
    let h = Arc::new(h);
    let tasks: Vec<_> = (0..300)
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
    assert_eq!(count(&su, "SELECT count(*) FROM hits").await, 900);
    let most = most.load(std::sync::atomic::Ordering::Relaxed);
    assert!((1..=2).contains(&most), "{most} backends for 300 pooled clients");
    drop(clients);

    // Simple and extended protocol, COPY in a transaction and a large result.
    let c = first;
    let stmt = c.prepare("SELECT $1::int + $2::int").await.unwrap();
    for i in 0..20 {
        assert_eq!(c.query_one(&stmt, &[&i, &1i32]).await.unwrap().get::<_, i32>(0), i + 1);
    }
    c.batch_execute("CREATE TABLE bulk (id int, name text); BEGIN").await.unwrap();
    let sink = c.copy_in("COPY bulk FROM STDIN").await.unwrap();
    futures::pin_mut!(sink);
    let data: String = (0..10_000).map(|i| format!("{i}\tname-{i}\n")).collect();
    sink.send(bytes::Bytes::from(data)).await.unwrap();
    assert_eq!(sink.finish().await.unwrap(), 10_000);
    let out: Vec<_> = c.copy_out("COPY bulk TO STDOUT").await.unwrap().collect().await;
    assert!(out.into_iter().map(|b| b.unwrap().len()).sum::<usize>() > 100_000);
    c.batch_execute("COMMIT").await.unwrap();
    let rows = c.query("SELECT g, repeat('x', 100) FROM generate_series(1, 200000) g", &[]).await.unwrap();
    assert_eq!(rows.len(), 200_000);

    // A client reading a 10 MiB result a row a second (a consumer doing slow work per row) isn't
    // cut: its backend is held back, as directly, and what the proxy buffers for it stays under
    // the cap the whole time (the pg-engine coordinator's choice, review 8). It reads off its
    // socket a row at a time (tokio-postgres would read the whole result into its own buffers
    // at once, whatever its consumer does).
    let pooler = h.control.pooler.clone().expect("pooled");
    let mut r = Raw::login(&h, &role, &pw, &format!("{ep}-pooler")).await;
    r.s.write_all(&pg_proxy::protocol::query("SELECT repeat('r', 512 * 1024) FROM generate_series(1, 20)")).await.unwrap();
    let (mut rows, mut most) = (0, 0);
    loop {
        let (tag, body) = tokio::time::timeout(Duration::from_secs(30), r.inbox.next(&mut r.s, 1 << 20)).await.expect("a row").unwrap();
        match tag {
            b'D' => {
                assert_eq!(body.len(), 2 + 4 + 512 * 1024);
                rows += 1;
                tokio::time::sleep(Duration::from_secs(1)).await;
                most = most.max(pooler.answers(&ep));
            }
            b'E' => panic!("{:?}", pg_proxy::protocol::error_fields(&body)),
            b'Z' => break,
            _ => {}
        }
    }
    assert_eq!(rows, 20);
    // (The counter has each connection's own few KiB too: its reported settings.)
    assert!(most > 0 && most <= pg_proxy::pool::ANSWERS + 8 * 1024, "the proxy buffered {most} bytes of answers for one slow reader");

    // A 4 MiB bytea parameter and a 4 MiB CopyData pass through in pieces, none held whole.
    let blob = vec![7u8; 4 << 20];
    c.batch_execute("CREATE TABLE blobs (b bytea)").await.unwrap();
    c.execute("INSERT INTO blobs VALUES ($1)", &[&blob]).await.unwrap();
    assert_eq!(c.query_one("SELECT length(b) FROM blobs", &[]).await.unwrap().get::<_, i32>(0), 4 << 20);
    let sink = c.copy_in("COPY bulk FROM STDIN").await.unwrap();
    futures::pin_mut!(sink);
    let lines: String = (0..200_000).map(|i| format!("{i}\tname-{i:012}\n")).collect();
    assert!(lines.len() > 4 << 20);
    sink.send(bytes::Bytes::from(lines)).await.unwrap();
    assert_eq!(sink.finish().await.unwrap(), 200_000);

    // A cancel reaches the query, and its backend isn't pooled again.
    c.batch_execute("BEGIN").await.unwrap();
    let pid: i32 = c.query_one("SELECT pg_backend_pid()", &[]).await.unwrap().get(0);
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
    c.batch_execute("ROLLBACK").await.unwrap();
    let gone = format!("SELECT count(*) FROM pg_stat_activity WHERE pid = {pid}");
    wait_for("the cancelled backend to close", Duration::from_secs(10), || async { count(&su, &gone).await == 0 }).await;
    assert_eq!(count(&c, "SELECT count(*) FROM bulk").await, 210_000);

    // A read replica's pooled URL, DISCARD ALL on a standby included.
    let replica = h.control.create_replica(&db.project.id, "main").await.unwrap();
    let r = h.pooled(&role, &pw, &replica.id).await.unwrap();
    wait_for("the replica to catch up", Duration::from_secs(60), || async {
        r.query_one("SELECT count(*) FROM hits", &[]).await.is_ok_and(|row| row.get::<_, i64>(0) == 900)
    })
    .await;
    for _ in 0..3 {
        assert!(r.query_one("SELECT pg_is_in_recovery()", &[]).await.unwrap().get::<_, bool>(0));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pooled_prepared_statements_follow_the_client() {
    let h = pooled_harness!(small(1));
    let db = h.project(None).await;
    let (role, pw) = app_role(&h, &db).await;
    let ep = db.ep.id.clone();
    let (a, b) = (h.pooled(&role, &pw, &ep).await.unwrap(), h.pooled(&role, &pw, &ep).await.unwrap());
    // tokio-postgres names both `s0`; one backend serves both, turn by turn.
    let sa = a.prepare("SELECT 1000 + $1::int").await.unwrap();
    let sb = b.prepare("SELECT 2000 + $1::int").await.unwrap();
    tokio::join!(
        async {
            for i in 0..300 {
                assert_eq!(a.query_one(&sa, &[&i]).await.unwrap().get::<_, i32>(0), 1000 + i);
            }
        },
        async {
            for i in 0..300 {
                assert_eq!(b.query_one(&sb, &[&i]).await.unwrap().get::<_, i32>(0), 2000 + i);
            }
        }
    );

    // Prepared in one transaction, run in the next (after a reset in between).
    a.batch_execute("BEGIN").await.unwrap();
    let s = a.prepare("SELECT 'x' || $1::text").await.unwrap();
    a.batch_execute("COMMIT").await.unwrap();
    b.query_one("SELECT 1", &[]).await.unwrap();
    assert_eq!(a.query_one(&s, &[&"y"]).await.unwrap().get::<_, String>(0), "xy");

    // Closed, then prepared again; and SQL's DEALLOCATE ALL in the middle of a transaction drops
    // the client's statements, as directly.
    drop(sa);
    let sa = a.prepare("SELECT 1000 + $1::int").await.unwrap();
    a.batch_execute("BEGIN").await.unwrap();
    assert_eq!(a.query_one(&sa, &[&1i32]).await.unwrap().get::<_, i32>(0), 1001);
    a.batch_execute("DEALLOCATE ALL").await.unwrap();
    assert_eq!(code(&a.query_one(&sa, &[&2i32]).await.unwrap_err()), "26000");
    a.batch_execute("ROLLBACK").await.unwrap();

    // psycopg 3 (libpq before 17) evicts a statement with SQL DEALLOCATE, by its own name, in a
    // transaction and out of one: gone, as directly, and its name free again.
    let mut seen = Vec::new();
    for endpoint in [format!("{ep}-pooler"), ep.clone()] {
        use pg_proxy::protocol::query;
        use wire::*;
        let mut r = Raw::login(&h, &role, &pw, &endpoint).await;
        let mut got = Vec::new();
        for tx in [false, true] {
            if tx {
                got.extend(r.send(&[query("BEGIN")]).await);
            }
            got.extend(r.send(&[&[parse("_pg3_0", "SELECT 'one'")][..], &run("_pg3_0")[..], &[sync()][..]].concat()).await);
            got.extend(r.send(&[query("DEALLOCATE _pg3_0")]).await);
            got.extend(r.send(&[&run("_pg3_0")[..], &[sync()][..]].concat()).await);
            if tx {
                got.extend(r.send(&[query("ROLLBACK; BEGIN")]).await);
            }
            got.extend(r.send(&[&[parse("_pg3_0", "SELECT 'two'")][..], &run("_pg3_0")[..], &[sync()][..]].concat()).await);
            got.extend(r.send(&[query("deallocate prepare \"_pg3_0\";")]).await);
            if tx {
                got.extend(r.send(&[query("COMMIT")]).await);
            }
        }
        seen.push(answered(&got));
    }
    assert_eq!(seen[0], seen[1], "pooled, then direct");
    assert_eq!(seen[1], ["one", "error 26000", "two", "one", "error 26000", "two"]);

    // A 64 KiB statement sent at full speed with one 20 s pause in the middle isn't cut: the floor
    // for a statement read whole is measured across it, not per read (the pg-engine
    // coordinator's condition on round 7).
    {
        use wire::*;
        let mut r = Raw::login(&h, &role, &pw, &format!("{ep}-pooler")).await;
        let big = parse("paused", &format!("SELECT '{}'", "p".repeat(64 * 1024)));
        r.s.write_all(&big[..32 * 1024]).await.unwrap();
        tokio::time::sleep(Duration::from_secs(20)).await;
        let got = r.send(&[bytes::BytesMut::from(&big[32 * 1024..]), sync()]).await;
        assert_eq!(got.iter().map(|m| m.0).collect::<Vec<_>>(), [b'1', b'Z'], "{got:?}");
        let got = r.send(&[&run("paused")[..], &[sync()][..]].concat()).await;
        assert_eq!(answered(&got), ["p".repeat(64 * 1024)]);
    }

    // An unnamed statement bound after the transaction that prepared it ended, on the next
    // backend, resolves its names as Postgres does when it plans one again (the coordinator's
    // condition on round 6): by the search_path when it's bound, the same as directly. A simple
    // query drops it, as directly.
    a.batch_execute(
        "CREATE SCHEMA sp_a; CREATE TABLE sp_a.t (v text); INSERT INTO sp_a.t VALUES ('a'); \
         CREATE SCHEMA sp_b; CREATE TABLE sp_b.t (v text); INSERT INTO sp_b.t VALUES ('b')",
    )
    .await
    .unwrap();
    let mut seen = Vec::new();
    for endpoint in [format!("{ep}-pooler"), ep.clone()] {
        use wire::*;
        let mut r = Raw::login(&h, &role, &pw, &endpoint).await;
        let names = [parse("b", "BEGIN"), parse("c", "COMMIT"), parse("sa", "SET LOCAL search_path = sp_a"), parse("sb", "SET LOCAL search_path = sp_b"), sync()];
        r.send(&names).await;
        let mut got = Vec::new();
        got.extend(r.send(&[&run("b")[..], &run("sa")[..], &[parse("", "SELECT v FROM t"), describe(""), sync()][..]].concat()).await);
        got.extend(r.send(&[&run("c")[..], &[sync()][..]].concat()).await);
        // Another client's transaction between, on the pooled URL's one backend.
        b.query_one("SELECT 1", &[]).await.unwrap();
        got.extend(r.send(&[&run("b")[..], &run("sb")[..], &run("")[..], &run("c")[..], &[sync()][..]].concat()).await);
        got.extend(r.send(&[pg_proxy::protocol::query("SELECT 'q'")]).await);
        got.extend(r.send(&[&run("")[..], &[sync()][..]].concat()).await);
        seen.push(answered(&got));
    }
    assert_eq!(seen[0], seen[1], "pooled, then direct");
    assert_eq!(seen[1], ["b", "q", "error 26000"], "as Postgres plans it again");

    // A connection keeps at most 1,000 named statements.
    let c = h.pooled(&role, &pw, &ep).await.unwrap();
    let mut kept = Vec::new();
    for i in 0..1000 {
        kept.push(c.prepare(&format!("SELECT {i}")).await.unwrap());
    }
    let err = c.prepare("SELECT 1000").await.unwrap_err();
    assert_eq!(code(&err), "54000", "{err:?}");
    assert_eq!(c.query_one(&kept[7], &[]).await.unwrap().get::<_, i32>(0), 7, "the connection goes on");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pooled_backend_held_until_idle() {
    let h = pooled_harness!(Limits { idle_in_transaction: Duration::from_secs(4), ..small(1) });
    let db = h.project(None).await;
    let (role, pw) = app_role(&h, &db).await;
    let ep = db.ep.id.clone();
    let a = h.pooled(&role, &pw, &ep).await.unwrap();
    let b = Arc::new(h.pooled(&role, &pw, &ep).await.unwrap());
    a.batch_execute("CREATE TABLE held (n int)").await.unwrap();
    let b_counts = || {
        let b = b.clone();
        tokio::spawn(async move { b.query_one("SELECT count(*) FROM held", &[]).await.map(|r| r.get::<_, i64>(0)) })
    };

    // In a transaction (T), and in a failed one (E), A keeps the backend until its ROLLBACK.
    a.batch_execute("BEGIN; INSERT INTO held VALUES (1)").await.unwrap();
    let waiting = b_counts();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!waiting.is_finished(), "B waits while A is in a transaction");
    assert_eq!(code(&a.batch_execute("SELECT 1/0").await.unwrap_err()), "22012");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!waiting.is_finished(), "B waits while A's transaction has failed");
    a.batch_execute("ROLLBACK").await.unwrap();
    assert_eq!(tokio::time::timeout(Duration::from_secs(5), waiting).await.unwrap().unwrap().unwrap(), 0);

    // A's COMMIT lets B in.
    a.batch_execute("BEGIN; INSERT INTO held VALUES (1)").await.unwrap();
    let waiting = b_counts();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!waiting.is_finished());
    a.batch_execute("COMMIT").await.unwrap();
    assert_eq!(tokio::time::timeout(Duration::from_secs(5), waiting).await.unwrap().unwrap().unwrap(), 1);

    // A pipeline of two Syncs gets both answers.
    let (x, y) = tokio::join!(a.query_one("SELECT 1::int", &[]), a.query_one("SELECT 2::int", &[]));
    assert_eq!((x.unwrap().get::<_, i32>(0), y.unwrap().get::<_, i32>(0)), (1, 2));

    // Past the wait (2 s), B is told the pool was busy.
    a.batch_execute("BEGIN").await.unwrap();
    let err = tokio::time::timeout(Duration::from_secs(10), b_counts()).await.unwrap().unwrap().unwrap_err();
    assert_eq!(code(&err), "53300", "{err:?}");
    a.batch_execute("ROLLBACK").await.unwrap();

    // Idle in a transaction past the proxy's own limit (4 s here), whatever the client set, A is
    // ended and the backend goes to the next client.
    a.batch_execute("SET idle_in_transaction_session_timeout = 0; BEGIN").await.unwrap();
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert!(a.query_one("SELECT 1", &[]).await.is_err(), "A was ended");
    let c = h.pooled(&role, &pw, &ep).await.unwrap();
    assert_eq!(count(&c, "SELECT count(*) FROM held").await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pooled_session_state_is_reset() {
    let h = pooled_harness!(small(1));
    let db = h.project(None).await;
    let (role, pw) = app_role(&h, &db).await;
    let ep = db.ep.id.clone();
    let su = h.connect(&db, &ep).await;
    su.batch_execute(&format!("CREATE ROLE pooled_other; GRANT pooled_other TO \"{role}\"; CREATE SCHEMA elsewhere AUTHORIZATION \"{role}\"")).await.unwrap();
    let (a, b) = (h.pooled(&role, &pw, &ep).await.unwrap(), h.pooled(&role, &pw, &ep).await.unwrap());

    // A leaves session state behind: B, on the same backend, sees none of it, and A's next
    // message is refused, naming what it lost, rather than run without it.
    let pid_a: i32 = a.query_one("SELECT pg_backend_pid()", &[]).await.unwrap().get(0);
    a.batch_execute(
        "SET search_path = elsewhere; SET app.tenant_id = '7'; CREATE TEMP TABLE tmp_a (n int); SELECT pg_advisory_lock(42); \
         DECLARE c CURSOR WITH HOLD FOR SELECT 1; SET ROLE pooled_other",
    )
    .await
    .unwrap();
    let row = b
        .query_one(
            "SELECT pg_backend_pid(), current_setting('search_path'), coalesce(current_setting('app.tenant_id', true), ''), current_user::text, \
             to_regclass('pg_temp.tmp_a') IS NULL, (SELECT count(*) FROM pg_cursors WHERE name = 'c')",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, i32>(0), pid_a, "one backend");
    assert_eq!(row.get::<_, String>(1), "\"$user\", public");
    assert_eq!(row.get::<_, String>(2), "");
    assert_eq!(row.get::<_, String>(3), role);
    assert!(row.get::<_, bool>(4), "A's temporary table is gone");
    assert_eq!(row.get::<_, i64>(5), 0, "A's cursor is closed");
    assert_eq!(count(&su, "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory'").await, 0, "A's advisory lock is free");
    let err = a.query_one("SELECT 1", &[]).await.err().map(|e| e.as_db_error().map(|d| (d.code().code().to_string(), d.message().to_string())));
    let (c, m) = err.flatten().expect("A's next query is refused");
    assert_eq!(c, "0A000");
    for named in ["SET search_path", "SET ROLE", "session advisory locks", "temporary tables", "WITH HOLD cursors", "DATABASE_URL"] {
        assert!(m.contains(named), "{named} in {m}");
    }

    // Inside a transaction, SET LOCAL and transaction locks keep the connection; a reported
    // setting follows it to its next backend.
    let a = h.pooled(&role, &pw, &ep).await.unwrap();
    a.batch_execute("BEGIN; SET LOCAL search_path = elsewhere; SELECT pg_advisory_xact_lock(7); COMMIT; SET TimeZone = 'Asia/Tokyo'").await.unwrap();
    b.query_one("SELECT 1", &[]).await.unwrap();
    assert_eq!(a.query_one("SELECT current_setting('TimeZone')", &[]).await.unwrap().get::<_, String>(0), "Asia/Tokyo");
    assert_eq!(b.query_one("SELECT current_setting('TimeZone')", &[]).await.unwrap().get::<_, String>(0), su.query_one("SHOW TimeZone", &[]).await.unwrap().get::<_, String>(0));

    // LISTEN ends the client, pointing at the direct URL.
    let err = a.batch_execute("LISTEN x").await.unwrap_err();
    assert_eq!(code(&err), "0A000", "{err:?}");
    assert!(err.as_db_error().unwrap().message().contains("DATABASE_URL"));

    // A startup option is refused at login.
    let mut cfg = tokio_postgres::Config::new();
    cfg.host("127.0.0.1").port(h.proxy_port).user(&role).password(&pw).dbname("main").options(format!("endpoint={ep}-pooler -c search_path=x"));
    let err = refused(cfg.connect(NoTls).await);
    assert_eq!(code(&err), "0A000", "{err:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pooled_url_lets_the_compute_sleep() {
    let h = pooled_harness!(Limits { pool_size: 2, wait: Duration::from_secs(60), idle: Duration::from_secs(1), ..Limits::default() });
    let db = h.project(None).await;
    let (role, pw) = app_role(&h, &db).await;
    let ep = db.ep.id.clone();
    let c = h.pooled(&role, &pw, &ep).await.unwrap();
    seed(&c, 300).await;
    h.control.update_endpoint(&ep, None, None, Some(1)).await.unwrap();

    // Connected, but holding no backend: the idle ones close and the compute suspends.
    wait_for("idle backends to close", Duration::from_secs(15), || async { h.control.connections(&ep) == 0 }).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    reconciler::scale(&h.control, &mut HashMap::new()).await.unwrap();
    assert_eq!(h.control.endpoint_or_404(&ep).unwrap().state, EndpointState::Suspended);

    // The same connection's next query wakes it.
    assert_eq!(count(&c, "SELECT count(*) FROM t").await, 300);
    assert_eq!(h.control.endpoint_or_404(&ep).unwrap().state, EndpointState::Running);

    // A restore replaces the compute: the pool starts again, and the client doesn't notice.
    h.control.update_endpoint(&ep, None, None, Some(0)).await.unwrap();
    let su = h.connect(&db, &ep).await;
    flush(&h, &su, &db.branch.id).await;
    tokio::time::sleep(Duration::from_millis(2100)).await;
    let good = unix_now();
    tokio::time::sleep(Duration::from_millis(2100)).await;
    c.batch_execute("DELETE FROM t WHERE id > 100").await.unwrap();
    flush(&h, &su, &db.branch.id).await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    drop(su);
    h.control.restore_branch(&db.project.id, &db.branch.id, Target::Time(good), None).await.unwrap();
    assert_eq!(count(&c, "SELECT count(*) FROM t").await, 300);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pooled_url_logins() {
    let h = pooled_harness!(small(2));
    let (a, b) = (h.project(None).await, h.project(None).await);
    let (ra, pa) = app_role(&h, &a).await;
    let (rb, pb) = app_role(&h, &b).await;
    let ep = a.ep.id.clone();

    // A wrong password and a role that doesn't exist get the same answer.
    for (user, password) in [(ra.as_str(), "wrong"), ("ghost_role", "wrong")] {
        let err = refused(h.pooled(user, password, &ep).await);
        assert_eq!(code(&err), "28P01", "{err:?}");
        assert_eq!(err.as_db_error().unwrap().message(), format!("password authentication failed for user \"{user}\""));
    }
    // The superuser never signs in here, whatever its password.
    let err = refused(h.pooled("roll", &a.project.password, &ep).await);
    assert_eq!(code(&err), "28000", "{err:?}");
    // A decoy is refused and reported.
    let told: Arc<std::sync::Mutex<Vec<pg_control::DecoyLogin>>> = Arc::default();
    let t = told.clone();
    h.control.on_decoy_login(move |l| t.lock().unwrap().push(l.clone()));
    h.control.create_decoy_role(&a.project.id, "roll_fakedecoy09").await.unwrap();
    let err = refused(h.pooled("roll_fakedecoy09", "whatever", &ep).await);
    assert_eq!(code(&err), "28P01", "{err:?}");
    assert_eq!(told.lock().unwrap().len(), 1);

    // An issued role logs in until its VALID UNTIL.
    let su = h.connect(&a, &ep).await;
    su.batch_execute("DO $$ BEGIN EXECUTE format('CREATE ROLE issued LOGIN PASSWORD %L VALID UNTIL %L', 'issued-pw', (now() + interval '4 seconds')::text); END $$")
        .await
        .unwrap();
    let issued = h.pooled("issued", "issued-pw", &ep).await.expect("an issued role logs in");
    assert_eq!(count(&issued, "SELECT 1::bigint").await, 1);
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(code(&refused(h.pooled("issued", "issued-pw", &ep).await)), "28P01");

    // After a rotation the old password is refused, and ending the old sessions ends the old
    // pooled clients but not the new ones.
    let old = h.pooled(&ra, &pa, &ep).await.unwrap();
    assert_eq!(count(&old, "SELECT 1::bigint").await, 1);
    let (branch, _, at) = h.control.rotate_app_role(&a.project.id, &a.branch.id).await.unwrap();
    let pa2 = branch.app_password.unwrap();
    assert_eq!(code(&refused(h.pooled(&ra, &pa, &ep).await)), "28P01");
    let new = h.pooled(&ra, &pa2, &ep).await.unwrap();
    assert!(h.control.end_app_sessions(&a.project.id, &a.branch.id, None, at).await.unwrap() >= 1);
    assert!(old.query_one("SELECT 1", &[]).await.is_err(), "the old client was ended");
    assert_eq!(count(&new, "SELECT 1::bigint").await, 1);

    // Two projects' clients never share a backend.
    let cb = h.pooled(&rb, &pb, &b.ep.id).await.unwrap();
    new.batch_execute("CREATE TABLE whose (p text); INSERT INTO whose VALUES ('a')").await.unwrap();
    cb.batch_execute("CREATE TABLE whose (p text); INSERT INTO whose VALUES ('b')").await.unwrap();
    for _ in 0..50 {
        let (x, y) = tokio::join!(new.query_one("SELECT p FROM whose", &[]), cb.query_one("SELECT p FROM whose", &[]));
        assert_eq!((x.unwrap().get::<_, String>(0), y.unwrap().get::<_, String>(0)), ("a".to_string(), "b".to_string()));
    }

    // A login whose exchange straddles a rotation counts from before it (as a direct session's
    // backend_start does): ending the sessions that logged in before the rotation ends it, even
    // while its exchange is still open.
    use pg_proxy::protocol::{Inbox, encode_startup, error_fields, message};
    use postgres_protocol::authentication::sasl::{ChannelBinding, ScramSha256};
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", h.proxy_port)).await.unwrap();
    let params = [("user", ra.as_str()), ("database", "main"), ("options", &format!("endpoint={ep}-pooler"))].map(|(k, v)| (k.to_string(), v.to_string()));
    s.write_all(&encode_startup(196608, &params)).await.unwrap();
    let mut inbox = Inbox::default();
    assert_eq!(inbox.next(&mut s, 1 << 16).await.unwrap().0, b'R');
    let mut scram = ScramSha256::new(pa2.as_bytes(), ChannelBinding::unsupported());
    let first = [&b"SCRAM-SHA-256\0"[..], &(scram.message().len() as i32).to_be_bytes(), scram.message()].concat();
    s.write_all(&message(b'p', &first)).await.unwrap();
    let (_, challenge) = inbox.next(&mut s, 1 << 16).await.unwrap();
    scram.update(&challenge[4..]).unwrap();
    let (_, _, at) = h.control.rotate_app_role(&a.project.id, &a.branch.id).await.unwrap();
    assert!(h.control.end_app_sessions(&a.project.id, &a.branch.id, None, at).await.unwrap() >= 1, "the login in flight is counted");
    let _ = s.write_all(&message(b'p', scram.message())).await;
    let (tag, body) = tokio::time::timeout(Duration::from_secs(5), inbox.next(&mut s, 1 << 16)).await.unwrap().unwrap();
    assert_eq!((tag, error_fields(&body).0.as_str()), (b'E', "57P01"), "{:?}", error_fields(&body));
}

/// The pooled URL's throughput on prepared statements, one transaction each (docs/postgres/
/// pooled-url.md, "Built (phase 2)"): a few seconds, three times.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement: ROLL_E2E=1 cargo test -p pg-control --test e2e pooled_throughput -- --ignored --nocapture"]
async fn pooled_throughput() {
    {
        let h = pooled_harness!(Limits { pool_size: 4, ..Limits::default() });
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
}
