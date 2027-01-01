//! roll apps on real Docker (`ROLL_APPS_DOCKER=1`; `pnpm test:apps --docker`): a build from an
//! uploaded tree, and the three ways a request reaches an instance, timed. The numbers go in
//! docs/apps/README.md, "Measured".
//!
//! Everything it makes is named `roll-apps-…` and removed at the end (the service's delete
//! removes its containers and images; the networks by their exact names, and every other network
//! labelled with the test's home).

use apps_control::integrations::{NoSecrets, StaticDns};
use apps_control::runtime::docker::{Docker, DockerBuilder};
use apps_control::store::{Sealer, Store};
use apps_control::{Apps, AppsConfig, Deps};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tower::ServiceExt;

#[path = "common/storage.rs"]
mod storage;

/// Delete a service for good (a first delete only stops it, for a restore): what it made goes.
async fn delete_for_good(r: &axum::Router, id: &str) -> (StatusCode, Value) {
    call(r, "DELETE", &format!("/v1/apps/services/{id}"), None, "application/json", None).await;
    call(r, "DELETE", &format!("/v1/apps/services/{id}"), None, "application/json", None).await
}

async fn call(r: &axum::Router, method: &str, path: &str, body: Option<Value>, ct: &str, raw: Option<Vec<u8>>) -> (StatusCode, Value) {
    let b = match (body, raw) {
        (_, Some(raw)) => Body::from(raw),
        (Some(b), None) => Body::from(b.to_string()),
        (None, None) => Body::empty(),
    };
    let resp = r.clone().oneshot(Request::builder().method(method).uri(path).header("content-type", ct).body(b).unwrap()).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn get(public: &axum::Router, host: &str) -> (StatusCode, Duration) {
    let t = Instant::now();
    let resp = public.clone().oneshot(Request::get("/").header("host", host).body(Body::empty()).unwrap()).await.unwrap();
    let status = resp.status();
    let _ = resp.into_body().collect().await;
    (status, t.elapsed())
}

/// The ports links are served on: any, as these tests' databases and listeners are on ports the
/// OS picks (rolld names its own listeners'; `links::Links::allowing`).
const ANY_PORT: std::ops::RangeInclusive<u16> = 1..=u16::MAX;

/// A roll database on this host's loopback, as rolld's Postgres proxy is (`127.0.0.1:55432`):
/// `postgres/main`'s `DATABASE_URL` is whatever [`LOOPBACK_DB`] says, when a test sets it.
struct LoopbackDb;
static LOOPBACK_DB: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
/// `postgres/copied`'s, for the data copy's test: a real Postgres on this host's loopback, and
/// its container (the product's own way in: roles and extensions are made as its superuser).
static COPIED_DB: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
static COPIED_SERVER: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
/// `redis/copied`'s `REDIS_URL`, for the Redis copy's test: a real Redis on this host's loopback.
static COPIED_REDIS: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
/// The copy's own role there, and the role what it made is left to.
const COPY_ROLE: &str = "roll_copytest";
const COPY_OWNER: &str = "copied_owner";

/// SQL on `postgres/copied` as its superuser: its output, or the error's.
fn copied_sql(sql: &str) -> anyhow::Result<String> {
    let server = COPIED_SERVER.lock().unwrap().clone().ok_or_else(|| anyhow::anyhow!("no postgres copied"))?;
    let o = std::process::Command::new("docker").args(["exec", &server, "psql", "-U", "postgres", "-X", "-At", "-v", "ON_ERROR_STOP=1", "-c", sql]).output()?;
    anyhow::ensure!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr).trim());
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

#[async_trait::async_trait]
impl apps_control::integrations::Resources for LoopbackDb {
    async fn link_vars(&self, kind: apps_control::model::LinkKind, r#ref: &str) -> anyhow::Result<Vec<(String, String)>> {
        match (kind.as_str(), r#ref, LOOPBACK_DB.lock().unwrap().clone()) {
            ("postgres", "main", Some(url)) => Ok(vec![("DATABASE_URL".into(), url)]),
            ("postgres", "copied", _) => COPIED_DB.lock().unwrap().clone().map(|url| vec![("DATABASE_URL".into(), url)]).ok_or_else(|| anyhow::anyhow!("no postgres copied")),
            ("redis", "copied", _) => COPIED_REDIS.lock().unwrap().clone().map(|url| vec![("REDIS_URL".into(), url)]).ok_or_else(|| anyhow::anyhow!("no redis copied")),
            _ => anyhow::bail!("no {} {ref}", kind.as_str()),
        }
    }

    /// A copy into `postgres/copied` signs in as a role of its own, as roll Postgres' does: write
    /// on the data, create in `public` and in the database, no superuser.
    async fn copy_login_reserve(&self, kind: apps_control::model::LinkKind, r#ref: &str, _app_roles: &[String]) -> anyhow::Result<Option<String>> {
        Ok(((kind.as_str(), r#ref) == ("postgres", "copied") && COPIED_DB.lock().unwrap().is_some()).then(|| COPY_ROLE.to_string()))
    }

    async fn copy_login(&self, _kind: apps_control::model::LinkKind, _ref: &str, kept: &str, _ttl_minutes: u64) -> anyhow::Result<apps_control::integrations::CopyLogin> {
        let url = COPIED_DB.lock().unwrap().clone().ok_or_else(|| anyhow::anyhow!("no postgres copied"))?;
        copied_sql(&format!("create role {kept} login password 'copy-role-pw'; grant pg_read_all_data, pg_write_all_data to {kept}; grant all on schema public to {kept}; grant create on database postgres to {kept}"))?;
        let mut url = url::Url::parse(&url)?;
        let _ = url.set_username(kept);
        let _ = url.set_password(Some("copy-role-pw"));
        Ok(apps_control::integrations::CopyLogin { url: url.to_string(), kept: kept.to_string(), image: None })
    }

    /// The source's extensions, made by the superuser (one of them isn't trusted).
    async fn copy_extensions(&self, _kind: apps_control::model::LinkKind, _ref: &str, _kept: &str, extensions: &[(String, String)]) -> anyhow::Result<Option<Vec<(String, String)>>> {
        for (name, schema) in extensions {
            copied_sql(&format!("create schema if not exists \"{schema}\"; create extension if not exists \"{name}\" with schema \"{schema}\" cascade"))?;
        }
        Ok(Some(Vec::new()))
    }

    async fn end_copy_login(&self, _kind: apps_control::model::LinkKind, _ref: &str, kept: &str) -> anyhow::Result<()> {
        copied_sql(&format!(
            "do $$ begin if not exists (select 1 from pg_roles where rolname = '{COPY_OWNER}') then create role {COPY_OWNER} nologin; end if; \
             if exists (select 1 from pg_roles where rolname = '{kept}') then reassign owned by {kept} to {COPY_OWNER}; drop owned by {kept}; drop role {kept}; end if; end $$"
        ))
        .map(|_| ())
    }
}

fn median(mut v: Vec<Duration>) -> Duration {
    v.sort();
    v[v.len() / 2]
}

/// A measured median held to its ceiling, about 3× docs/apps/README.md's "Measured", so a slide
/// fails rather than only prints. `ROLL_APPS_COLD_START_SLACK` multiplies every ceiling on a host
/// too loaded to measure (`2` doubles them).
fn within_ceiling(what: &str, measured: Duration, ceiling_ms: u64) {
    let slack: f64 = std::env::var("ROLL_APPS_COLD_START_SLACK").ok().and_then(|v| v.parse().ok()).unwrap_or(1.0);
    let ceiling = Duration::from_secs_f64(ceiling_ms as f64 * slack / 1000.0);
    assert!(measured <= ceiling, "{what}: median {} ms, over its ceiling of {} ms (README \"Measured\" ×3; ROLL_APPS_COLD_START_SLACK={slack})", measured.as_millis(), ceiling.as_millis());
}

struct World {
    _dir: tempfile::TempDir,
    apps: Arc<Apps>,
    api: axum::Router,
    public: axum::Router,
    project: String,
    db: code_sql::Db,
    ws: Arc<roll_workspace::Workspace>,
    /// Its Docker objects go when it does ([`Cleanup`]).
    _cleanup: Cleanup,
}

impl World {
    /// roll apps again on the same store and home, a new process (nothing in memory): the old
    /// one's loops stop, its containers don't.
    async fn restart(&mut self) {
        self.apps.shutdown().await;
        let store = Store::new(self.db.clone(), Sealer::new("0123456789abcdef0123456789abcdef").unwrap()).unwrap();
        let cluster = roll_cluster::Cluster::join(Box::new(roll_cluster::Memory::solo()), roll_cluster::ClusterConfig::new("n1", "http://127.0.0.1:1", b"0123456789abcdef".to_vec())).unwrap();
        let mut cfg = AppsConfig::new(self._dir.path().to_path_buf());
        cfg.live.probe_every = Duration::from_millis(5);
        let deps = Deps {
            runtime: Arc::new(Docker::new(self._dir.path().join("scratch")).with_link_ports(ANY_PORT)),
            builder: Arc::new(DockerBuilder::new(2).with_layouts(apps_control::runtime::docker::layouts_beside(&self._dir.path().join("scratch")))),
            sources: None,
            secrets: Arc::new(NoSecrets),
            resources: Arc::new(LoopbackDb),
            resolver: Arc::new(StaticDns::default()),
            tls: Arc::new(apps_control::integrations::NoTls),
            objects: None,
            cluster,
            workspace: Some(self.ws.clone()),
        };
        let apps = Apps::new(cfg, store, deps);
        apps.start();
        (self.api, self.public, self.apps) = (apps_control::api::router(apps.clone()), apps_control::public::router(apps.clone()), apps);
    }
}

/// What a test made on Docker goes with it, a failing one's too (a [`World`]'s guard): its services' containers and its
/// project's networks (a network left behind holds one of Docker's address pools, and a host
/// whose pools run out refuses every network after it). Only this test's: the services in its own
/// store, the networks named for its own project.
struct Cleanup {
    db: code_sql::Db,
    project: String,
    /// Its runtime's scratch directory, which names its build proxy's relay.
    scratch: std::path::PathBuf,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let docker = |args: &[&str]| std::process::Command::new("docker").args(args).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
        // Deleted ones too (kept for a restore until they're deleted for good).
        let ids: Vec<String> = Store::new(self.db.clone(), Sealer::new("0123456789abcdef0123456789abcdef").unwrap())
            .and_then(|s| Ok(s.services(None)?.into_iter().map(|x| x.id).chain(s.deleted_services(None)?.into_iter().map(|(x, _)| x.id)).collect()))
            .unwrap_or_default();
        let rm = |ids: String| {
            let ids: Vec<&str> = ids.split_whitespace().collect();
            if !ids.is_empty() {
                docker(&[&["rm", "-f", "-v"][..], &ids].concat());
            }
        };
        for svc in ids {
            rm(docker(&["ps", "-aq", "--filter", &format!("label=sh.roll.apps={svc}")]));
        }
        let p = self.project.strip_prefix("prj_").unwrap_or(&self.project);
        // Its builders (closed builds' and the others'), then each network with what's still on
        // it (its relays).
        docker(&["buildx", "rm", "-f", &apps_control::runtime::docker::build_network_name(&self.project)]);
        docker(&["buildx", "rm", "-f", &apps_control::runtime::docker::open_builder_name(&self.project)]);
        drop_build_relay(&self.scratch);
        for net in docker(&["network", "ls", "--filter", &format!("name={p}"), "--format", "{{.Name}}"]).lines().filter(|n| n.starts_with("roll-apps-") && n.contains(p)) {
            rm(docker(&["ps", "-aq", "--filter", &format!("network={net}")]));
            docker(&["network", "rm", net]);
        }
        // And every other network its runtime made (sandboxes' own, peers' ways out, probes'),
        // by its home's label; never the retired shared build network, which an older rolld on
        // the host may still have.
        let home = format!("label={}={}", apps_control::runtime::docker::HOME_LABEL, self.scratch.parent().unwrap_or(&self.scratch).display());
        for net in docker(&["network", "ls", "--filter", &home, "--format", "{{.Name}}"]).lines().filter(|n| n.starts_with("roll-apps-") && *n != apps_control::runtime::docker::SHARED_BUILD_NETWORK) {
            rm(docker(&["ps", "-aq", "--filter", &format!("network={net}")]));
            docker(&["network", "rm", net]);
        }
    }
}

/// A network a test makes itself, on a /27 of apps' range like the runtime's own: a host's Docker
/// address pools may be full (other runs' networks).
async fn test_network(name: &str, label: &str) -> anyhow::Result<()> {
    use apps_control::runtime::subnets;
    subnets::create(&subnets::NETWORKS, subnets::SMALL, subnets::used, |subnet| async move { apps_control::runtime::docker::docker(&["network", "create", "--subnet", &subnet, "--label", label, name]).await.map(drop) }).await
}

/// The build relays of the runtime on `scratch` (one container on all its builders' networks),
/// then its builders' networks (their builders removed first).
fn drop_build_relay(scratch: &std::path::Path) {
    let docker = |args: &[&str]| std::process::Command::new("docker").args(args).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    let ours = apps_control::runtime::docker::open_build_relay_prefix(scratch);
    for relay in docker(&["ps", "-a", "--filter", &format!("name={ours}"), "--format", "{{.Names}}"]).lines().map(str::trim).filter(|n| n.starts_with(&ours)) {
        docker(&["rm", "-fv", relay]);
    }
    let home = format!("label={}={}", apps_control::runtime::docker::HOME_LABEL, scratch.parent().unwrap_or(scratch).display());
    let builders = apps_control::runtime::docker::open_builder_name("");
    for net in docker(&["network", "ls", "--filter", &home, "--format", "{{.Name}}"]).lines().map(str::trim).filter(|n| n.starts_with(&builders)) {
        docker(&["network", "rm", net]);
    }
}

/// roll apps on this host's Docker, or None when the Docker tests aren't asked for.
async fn docker_world() -> Option<World> {
    docker_world_netns(None).await
}

async fn docker_world_netns(netns: Option<bool>) -> Option<World> {
    docker_world_with(netns, |_| {}).await
}

async fn docker_world_with(netns: Option<bool>, setup: impl FnOnce(&mut AppsConfig)) -> Option<World> {
    docker_world_secrets(netns, setup, Arc::new(NoSecrets)).await
}

async fn docker_world_secrets(netns: Option<bool>, setup: impl FnOnce(&mut AppsConfig), secrets: Arc<dyn apps_control::integrations::SecretSource>) -> Option<World> {
    let docker = move |scratch: std::path::PathBuf| match netns {
        Some(on) => Docker::new(scratch).with_netns(on),
        None => Docker::new(scratch),
    };
    docker_world_on(docker, setup, secrets).await
}

/// roll apps on the Docker runtime `docker` makes (from its scratch directory).
async fn docker_world_on(docker: impl FnOnce(std::path::PathBuf) -> Docker, setup: impl FnOnce(&mut AppsConfig), secrets: Arc<dyn apps_control::integrations::SecretSource>) -> Option<World> {
    if std::env::var("ROLL_APPS_DOCKER").ok().as_deref() != Some("1") || !apps_control::runtime::docker::available().await {
        eprintln!("skipped: set ROLL_APPS_DOCKER=1 with Docker running");
        return None;
    }
    let dir = tempfile::tempdir().unwrap();
    let ws = Arc::new(roll_workspace::Workspace::open(&code_sql::Target::Sqlite(dir.path().join("ws.db")), Default::default()).unwrap());
    let project = ws.create("", "measure", "", None).unwrap().id;
    let db = code_sql::Db::open_sqlite(&dir.path().join("apps.db"), code_sql::SqliteOptions { readers: 2, cache_kib: 1024 }).unwrap();
    let store = Store::new(db.clone(), Sealer::new("0123456789abcdef0123456789abcdef").unwrap()).unwrap();
    let cluster = roll_cluster::Cluster::join(Box::new(roll_cluster::Memory::solo()), roll_cluster::ClusterConfig::new("n1", "http://127.0.0.1:1", b"0123456789abcdef".to_vec())).unwrap();
    let mut cfg = AppsConfig::new(dir.path().to_path_buf());
    cfg.live.probe_every = Duration::from_millis(5);
    // A TCP service's port: one free here.
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    cfg.tcp_ports = Some((free, free));
    cfg.tcp_host = "127.0.0.1".into();
    setup(&mut cfg);
    let dns = Arc::new(StaticDns::default());
    let deps = Deps {
        runtime: Arc::new(docker(dir.path().join("scratch")).with_link_ports(ANY_PORT)),
        builder: Arc::new(DockerBuilder::new(2).with_layouts(apps_control::runtime::docker::layouts_beside(&dir.path().join("scratch")))),
        sources: None,
        secrets,
        resources: Arc::new(LoopbackDb),
        resolver: dns.clone(),
        tls: Arc::new(apps_control::integrations::NoTls),
        objects: Some(pg_storage::Objects::new(&pg_storage::StorageConfig::Local(dir.path().join("objects"))).unwrap()),
        cluster,
        workspace: Some(ws.clone()),
    };
    let apps = Apps::new(cfg, store, deps);
    apps.start();
    let api = apps_control::api::router(apps.clone());
    let public = apps_control::public::router(apps.clone());
    let _cleanup = Cleanup { db: db.clone(), project: project.clone(), scratch: dir.path().join("scratch") };
    Some(World { _dir: dir, apps, api, public, project, db, ws, _cleanup })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_static_site_builds_and_its_cold_starts_are_measured() {
    let Some(w) = docker_world().await else { return };
    let (apps, api, public, project) = (w.apps.clone(), w.api.clone(), w.public.clone(), w.project.clone());
    // A pull through the Engine API with a login header (an empty one is anonymous): what a
    // private registry's pull runs, its progress read off the stream.
    {
        let engine = apps_control::runtime::engine::Engine::local().expect("a local docker socket");
        let login = apps_control::runtime::RegistryLogin { server: "https://index.docker.io/v1/".into(), username: String::new(), password: String::new() };
        let hub = apps_control::logs::LogHub::new(None);
        engine.pull("busybox:1.37", &login, &hub.sink("pull", apps_control::logs::Stream::Build)).await.unwrap();
        let lines = hub.tail("pull", 50, None).await;
        assert!(lines.iter().any(|l| l.text.contains("busybox:1.37") || l.text.contains("Image is up to date") || l.text.contains("Downloaded")), "{lines:?}");
    }

    let (st, svc) = call(&api, "POST", "/v1/apps/services", Some(json!({ "project": project, "name": "site", "source": {"kind": "upload"}, "build": {"build": "test \"$GREETING\" = hej", "start": "httpd -f -p $PORT -h /site"}, "run": {"memory_mb": 256, "cpu": 0.25, "pre_deploy": "test \"$GREETING\" = hej"} })), "application/json", None).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    // The build step sees the environment's variables (a BuildKit secret): it fails without.
    let (st, v) = call(&api, "PATCH", &format!("/v1/apps/services/{id}/environments/production/variables"), Some(json!({"set": {"GREETING": "hej"}})), "application/json", None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let tree = tempfile::tempdir().unwrap();
    std::fs::write(tree.path().join("index.html"), "<!doctype html><h1>roll apps</h1>").unwrap();
    let mut bundle = Vec::new();
    roll_fetch::pack(&mut bundle, &Default::default(), Some(tree.path()), roll_fetch::Limits::default()).unwrap();
    let built = Instant::now();
    let (st, d) = call(&api, "POST", &format!("/v1/apps/services/{id}/environments/production/deploys"), None, "application/gzip", Some(bundle)).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    let dep = d["id"].as_str().unwrap().to_string();
    let mut d = Value::Null;
    for _ in 0..1200 {
        let (_, x) = call(&api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys/{dep}"), None, "application/json", None).await;
        if !["queued", "building", "deploying"].contains(&x["status"].as_str().unwrap_or("")) {
            d = x;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let first_deploy = built.elapsed();
    let (_, log) = call(&api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys/{dep}/logs?tail=400"), None, "application/json", None).await;
    assert_eq!(d["status"], "active", "{d}\n{log}");
    assert!(log.as_array().unwrap().iter().any(|l| l["text"] == "pre-deploy done"), "the pre-deploy command ran in a container of the new image");
    // A one-off job: the live image, its variables, to its exit, its container gone after.
    let (st, job) = call(&api, "POST", &format!("/v1/apps/services/{id}/environments/production/jobs"), Some(json!({"command": "test \"$GREETING\" = hej && echo ran"})), "application/json", None).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{job}");
    let mut job_status = Value::Null;
    for _ in 0..300 {
        let (_, j) = call(&api, "GET", &format!("/v1/apps/services/{id}/environments/production/jobs/{}", job["id"].as_str().unwrap()), None, "application/json", None).await;
        if j["status"] != "running" {
            job_status = j;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(job_status["status"], "succeeded", "{job_status}");
    // A shell in the running instance (a TTY exec over the Engine API), over a WebSocket.
    {
        use futures::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(axum::serve(listener, api.clone()).into_future());
        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/v1/apps/services/{id}/environments/production/shell?cols=120&rows=40")).await.unwrap();
        ws.send(Message::Binary(b"echo \"[$GREETING]\"; exit\r".to_vec().into())).await.unwrap();
        let mut screen = Vec::new();
        while let Ok(Some(Ok(m))) = tokio::time::timeout(Duration::from_secs(10), ws.next()).await {
            screen.extend_from_slice(&m.into_data());
            if screen.windows(5).any(|w| w == b"[hej]") {
                break;
            }
        }
        assert!(screen.windows(5).any(|w| w == b"[hej]"), "{}", String::from_utf8_lossy(&screen));
    }
    let (_, env) = call(&api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None, "application/json", None).await;
    let host = env["url"].as_str().unwrap().trim_start_matches("http://").split(':').next().unwrap().to_string();
    let live = apps.live(&id, "production");

    // Five rounds of each path: from stopped (a start), from suspended (a thaw), warm.
    let (mut cold, mut thaw, mut warm) = (Vec::new(), Vec::new(), Vec::new());
    for _ in 0..5 {
        live.sleep().await;
        let (st, t) = get(&public, &host).await;
        assert_eq!(st, StatusCode::OK);
        cold.push(t);
        warm.push(get(&public, &host).await.1);
        live.backdate(Duration::from_secs(31));
        live.tick().await;
        assert_eq!(live.state(), apps_control::model::InstanceState::Suspended);
        let (st, t) = get(&public, &host).await;
        assert_eq!(st, StatusCode::OK);
        thaw.push(t);
    }
    // It started with the boost and runs within its own limit once it answered.
    let (st, _) = get(&public, &host).await;
    assert_eq!(st, StatusCode::OK);
    let name = live.instances()[0].name.clone();
    let mut nanos = String::new();
    for _ in 0..50 {
        nanos = apps_control::runtime::docker::docker(&["inspect", "-f", "{{.HostConfig.NanoCpus}}", &name]).await.unwrap();
        if nanos == "250000000" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(nanos, "250000000", "a running instance is held to its cpu: 0.25");
    // A static site is served from its files, exported from its image once: no container runs, so
    // there's no cold start; the first request reads the site's index, the rest are warm.
    let (files, files_host) = deploy_tree(&w, "files", &[("index.html", "<!doctype html><h1>from files</h1>")]).await;
    let (mut first, mut files_warm) = (Vec::new(), Vec::new());
    for i in 0..6 {
        let began = Instant::now();
        let resp = public.clone().oneshot(Request::get("/").header("host", files_host.as_str()).body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(&resp.into_body().collect().await.unwrap().to_bytes()[..], b"<!doctype html><h1>from files</h1>");
        if i == 0 { first.push(began.elapsed()) } else { files_warm.push(began.elapsed()) }
    }
    // Its image's scan may still run beside it (`roll-apps-scan-…`): no instance serves it.
    let running = apps_control::runtime::docker::docker(&["ps", "--format", "{{.Names}}", "--filter", &format!("label=sh.roll.apps={files}")]).await.unwrap();
    assert!(running.lines().all(|n| n.starts_with("roll-apps-scan-")), "no container serves it: {running}");
    eprintln!("MEASURED static site from its files: first request {} ms (reads its index), warm median {} ms", first[0].as_millis(), median(files_warm).as_millis());
    assert_eq!(delete_for_good(&api, &files).await.0, StatusCode::NO_CONTENT);
    // Idle: stopped, and nothing metered meanwhile.
    live.sleep().await;
    let (cold_median, thaw_median) = (median(cold.clone()), median(thaw));
    eprintln!(
        "MEASURED first deploy (build + health check): {:.1} s; cold start from stopped: median {} ms (all {:?}); resume from suspended: median {} ms; warm: median {} ms",
        first_deploy.as_secs_f64(),
        cold_median.as_millis(),
        cold.iter().map(|d| d.as_millis()).collect::<Vec<_>>(),
        thaw_median.as_millis(),
        median(warm).as_millis(),
    );
    within_ceiling("a cold start from stopped", cold_median, 800);
    within_ceiling("a resume from suspended", thaw_median, 45);
    // Its environment's network is a /24 of roll apps' own range, never one of Docker's pools.
    let net = apps_control::network_name(&project, "production");
    let subnet = apps_control::runtime::docker::docker(&["network", "inspect", "-f", "{{range .IPAM.Config}}{{.Subnet}}{{end}}", &net]).await.unwrap();
    assert!(subnet.starts_with("10.252.") && subnet.ends_with("/24"), "{net}: {subnet}");
    let (st, _) = delete_for_good(&api, &id).await;
    assert_eq!(st, StatusCode::NO_CONTENT);
    let _ = apps_control::runtime::docker::docker(&["network", "rm", &net]).await;
    assert!(apps_control::runtime::docker::docker(&["ps", "-aq", "--filter", &format!("label=sh.roll.apps={id}")]).await.unwrap().is_empty(), "nothing left");
    apps.shutdown().await;
}

/// A service from an upload of `files`, built from its generated Dockerfile and live: its id and host.
async fn deploy_tree(w: &World, name: &str, files: &[(&str, &str)]) -> (String, String) {
    deploy_tree_with(w, name, files, json!({})).await
}

/// [`deploy_tree`] with the service's build settings.
async fn deploy_tree_with(w: &World, name: &str, files: &[(&str, &str)], build: Value) -> (String, String) {
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": name, "source": {"kind": "upload"}, "build": build, "run": {"memory_mb": 256, "cpu": 0.5} })), "application/json", None).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    upload_tree(w, &id, files).await;
    let (_, env) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None, "application/json", None).await;
    (id, env["url"].as_str().unwrap().trim_start_matches("http://").split(':').next().unwrap().to_string())
}

/// `files` uploaded to an upload service's production, as `roll up` sends them, and live: the
/// deployment.
async fn upload_tree(w: &World, id: &str, files: &[(&str, &str)]) -> Value {
    let tree = tempfile::tempdir().unwrap();
    for (path, body) in files {
        let p = tree.path().join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }
    let mut bundle = Vec::new();
    roll_fetch::pack(&mut bundle, &Default::default(), Some(tree.path()), roll_fetch::Limits::default()).unwrap();
    let (st, d) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/deploys"), None, "application/gzip", Some(bundle)).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    let dep = d["id"].as_str().unwrap().to_string();
    let mut d = Value::Null;
    for _ in 0..3000 {
        let (_, x) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys/{dep}"), None, "application/json", None).await;
        if !["queued", "building", "deploying"].contains(&x["status"].as_str().unwrap_or("")) {
            d = x;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let (_, log) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys/{dep}/logs?tail=200"), None, "application/json", None).await;
    assert_eq!(d["status"], "active", "{id}: {d}\n{log}");
    d
}

/// Where a redeploy's time went, read off its deployment (its `steps`, `build_steps` and
/// `ready_ms`; nothing timed apart), in ms: so a slower one names its phase.
#[derive(Clone, Copy, Default)]
struct Phases {
    /// The deploy request to the new deployment answering on its URL.
    total: i64,
    /// Made to its build begun.
    queued: i64,
    /// Its build step: BuildKit (`dockerfile`, `context`, `export`, `cache` below) and what roll
    /// does with the image before it rolls out (`after_buildkit`).
    build: i64,
    dockerfile: i64,
    context: i64,
    /// BuildKit's image export (`exporting to image`, or the tarball `--load` sends).
    export: i64,
    /// Writing the project's layers to roll storage (`exporting cache`).
    cache: i64,
    /// The build step's time past BuildKit's steps: the image loaded into the daemon, inspected,
    /// and whatever else roll does before the rollout.
    after_buildkit: i64,
    /// The new instance started and its health check passed (`ready_ms`).
    start_health: i64,
    /// Healthy to the switch's write (`finished_at`).
    switch: i64,
    /// The switch to the first request answering the new code.
    answer: i64,
}

impl Phases {
    fn of(d: &Value, asked: i64, answered: i64) -> Phases {
        let at = |s: &str| d["steps"].as_array().and_then(|v| v.iter().find(|x| x["step"] == s)).and_then(|x| x["at"].as_i64()).unwrap_or_else(|| panic!("no {s} step: {d}"));
        let (build, rollout) = (at("build"), at("rollout"));
        let ready = d["ready_ms"].as_i64().unwrap_or(0);
        let finished = d["finished_at"].as_i64().unwrap_or(rollout + ready);
        let steps = d["build_steps"].as_array().cloned().unwrap_or_default();
        let sum = |f: &dyn Fn(&str) -> bool| steps.iter().filter(|s| f(s["name"].as_str().unwrap_or(""))).map(|s| s["ms"].as_i64().unwrap_or(0)).sum::<i64>();
        let dockerfile = sum(&|n| n.starts_with('[') && !n.starts_with("[internal]"));
        let context = sum(&|n| n == "[internal] load build context");
        let export = sum(&|n| n.starts_with("exporting to"));
        let cache = sum(&|n| n.starts_with("exporting cache"));
        Phases {
            total: answered - asked,
            queued: build - d["created_at"].as_i64().unwrap(),
            build: rollout - build,
            dockerfile,
            context,
            export,
            cache,
            after_buildkit: rollout - build - dockerfile - context - export - cache,
            start_health: ready,
            switch: finished - rollout - ready,
            answer: answered - finished,
        }
    }

    fn line(&self) -> String {
        format!(
            "{} ms = queued {} + build {} (Dockerfile steps {}, context {}, image export {}, layers to roll storage {}, the rest {}) + start and health {} + switch {} + answered {}",
            self.total, self.queued, self.build, self.dockerfile, self.context, self.export, self.cache, self.after_buildkit, self.start_health, self.switch, self.answer
        )
    }

    /// Each phase's median over `runs`.
    fn median(runs: &[Phases]) -> Phases {
        let m = |f: fn(&Phases) -> i64| {
            let mut v: Vec<i64> = runs.iter().map(f).collect();
            v.sort();
            v[v.len() / 2]
        };
        Phases {
            total: m(|p| p.total),
            queued: m(|p| p.queued),
            build: m(|p| p.build),
            dockerfile: m(|p| p.dockerfile),
            context: m(|p| p.context),
            export: m(|p| p.export),
            cache: m(|p| p.cache),
            after_buildkit: m(|p| p.after_buildkit),
            start_health: m(|p| p.start_health),
            switch: m(|p| p.switch),
            answer: m(|p| p.answer),
        }
    }
}

/// An image goes into the daemon from a builder's OCI layout only whole: with one of its layers
/// missing from the layout, the pull fails and leaves no image, by its name or the pull's. With
/// the layer back, it's pulled and named. (A `docker load` of the same layout exits 0 with an
/// image that can't run.) The image is made here, with a layer of random bytes no daemon has.
#[tokio::test]
async fn a_layout_missing_a_layer_puts_no_image_in_the_daemon() {
    use roll_crypto::sha2::{Digest, Sha256};
    if std::env::var("ROLL_APPS_DOCKER").ok().as_deref() != Some("1") || !apps_control::runtime::docker::available().await {
        eprintln!("skipped: set ROLL_APPS_DOCKER=1 with Docker running");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let put = |bytes: &[u8]| {
        let hex = hex::encode(Sha256::digest(bytes));
        std::fs::create_dir_all(dir.path().join("blobs/sha256")).unwrap();
        std::fs::write(dir.path().join("blobs/sha256").join(&hex), bytes).unwrap();
        (format!("sha256:{hex}"), bytes.len())
    };
    let mut tar = tar::Builder::new(Vec::new());
    let mut h = tar::Header::new_gnu();
    let body = apps_control::model::random(32);
    h.set_size(body.len() as u64);
    h.set_mode(0o644);
    tar.append_data(&mut h, "roll-layout-test", body.as_bytes()).unwrap();
    let tar = tar.into_inner().unwrap();
    let diff_id = format!("sha256:{}", hex::encode(Sha256::digest(&tar)));
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    std::io::Write::write_all(&mut gz, &tar).unwrap();
    let (layer, layer_size) = put(&gz.finish().unwrap());
    let config = json!({"architecture": "amd64", "os": "linux", "config": {}, "rootfs": {"type": "layers", "diff_ids": [diff_id]}});
    let (config, config_size) = put(config.to_string().as_bytes());
    let manifest = json!({"schemaVersion": 2, "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": {"mediaType": "application/vnd.oci.image.config.v1+json", "digest": config, "size": config_size},
        "layers": [{"mediaType": "application/vnd.oci.image.layer.v1.tar+gzip", "digest": layer, "size": layer_size}]});
    let (manifest, _) = put(manifest.to_string().as_bytes());
    let tag = format!("roll-apps-layout-test-{}:x", apps_control::model::random(8));
    let docker = apps_control::runtime::docker::docker;
    let pulls = async || docker(&["image", "ls", "--format", "{{.Repository}}"]).await.unwrap().lines().filter(|r| r.contains(apps_control::runtime::layout::REPOSITORY_PREFIX)).count();
    let left = pulls().await;
    let blob = dir.path().join("blobs/sha256").join(layer.strip_prefix("sha256:").unwrap());
    let kept = std::fs::read(&blob).unwrap();
    std::fs::remove_file(&blob).unwrap();
    let missing = apps_control::runtime::layout::into_daemon(dir.path(), &manifest, &tag, Duration::from_secs(120), &Default::default()).await;
    // The image's own failure (the registry was reached): it doesn't count against the node.
    assert!(matches!(missing, Err(apps_control::runtime::layout::PullError::Image(_))), "a pull missing a layer: {missing:?}");
    assert!(docker(&["image", "inspect", &tag]).await.is_err(), "{tag} was made without its layer");
    assert_eq!(pulls().await, left, "the failed pull left an image under its own name");
    std::fs::write(&blob, kept).unwrap();
    apps_control::runtime::layout::into_daemon(dir.path(), &manifest, &tag, Duration::from_secs(120), &Default::default()).await.unwrap();
    let layers = docker(&["image", "inspect", "-f", "{{json .RootFS.Layers}}", &tag]).await;
    let _ = docker(&["image", "rm", &tag]).await;
    assert_eq!(layers.unwrap(), json!([diff_id]).to_string());
    assert_eq!(pulls().await, left, "the pull's own name stayed");
    assert!(docker(&["image", "inspect", &tag]).await.is_err());
}

fn unix_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64
}

/// The number teams feel daily: a one-line change to a deployed Node service (its dependency
/// installed in a layer of its own, as the generated Dockerfile does) uploaded again, timed from
/// the deploy request to the new code answering on the service's URL. First on the node's warm
/// BuildKit, then on a builder made again (another node's, or one made again) reading the
/// project's layers from roll storage, as rolld's builds do wherever roll storage runs beside it.
/// The phases come from what the deployment records. The numbers go in docs/apps/README.md,
/// "Measured".
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_warm_redeploy_is_measured_and_held_to_a_ceiling() {
    let Some(w) = docker_world().await else { return };
    let st = storage::start().await;
    w.apps.set_layer_cache(apps_control::layer_cache::LayerCache::new(st.control(), st.s3.clone()));
    let package = r#"{"name": "redeploy", "version": "1.0.0", "scripts": {"start": "node server.js"}, "dependencies": {"ms": "2.1.3"}}"#;
    let server = |n: usize| format!("const ms = require('ms');\nrequire('http').createServer((q, r) => r.end('version {n} ' + ms(60000))).listen(process.env.PORT)\n");
    let (id, host) = deploy_tree(&w, "redeploy", &[("package.json", package), ("server.js", &server(0))]).await;
    let body = async || {
        let resp = w.public.clone().oneshot(Request::get("/").header("host", host.as_str()).body(Body::empty()).unwrap()).await.unwrap();
        String::from_utf8_lossy(&resp.into_body().collect().await.unwrap().to_bytes()).into_owned()
    };
    assert_eq!(body().await, "version 0 1m");
    let env = format!("/v1/apps/services/{id}/environments/production");
    // The first deploy installed the dependency (what a redeploy's log must not say).
    let (_, list) = call(&w.api, "GET", &format!("{env}/deploys"), None, "application/json", None).await;
    let first = list.as_array().or_else(|| list["deployments"].as_array()).and_then(|v| v.first()).and_then(|d| d["id"].as_str()).unwrap_or_else(|| panic!("{list}")).to_string();
    let (_, log) = call(&w.api, "GET", &format!("{env}/deploys/{first}/logs?tail=400"), None, "application/json", None).await;
    assert!(log.as_array().unwrap().iter().any(|l| l["text"].as_str().unwrap_or("").contains("added 1 package")), "{log}");
    // Its base is pinned to the digest BuildKit built it on (its `FROM … @sha256:…` line).
    let (_, d) = call(&w.api, "GET", &format!("{env}/deploys/{first}"), None, "application/json", None).await;
    let digest = d["plan"]["bases"][0]["digest"].as_str().unwrap_or_else(|| panic!("no base pinned: {d}"));
    assert!(log.as_array().unwrap().iter().any(|l| l["text"].as_str().unwrap_or("").contains(&format!("FROM docker.io/library/node:22-slim@{digest}"))), "{digest}: {log}");
    let mut version = 0;
    let mut redeploy = async |fresh_builder: bool| -> (Phases, Value) {
        version += 1;
        if fresh_builder {
            apps_control::runtime::docker::docker(&["buildx", "rm", "-f", &apps_control::runtime::docker::open_builder_name(&w.project)]).await.unwrap();
        }
        let tree = tempfile::tempdir().unwrap();
        std::fs::write(tree.path().join("package.json"), package).unwrap();
        std::fs::write(tree.path().join("server.js"), server(version)).unwrap();
        let mut bundle = Vec::new();
        roll_fetch::pack(&mut bundle, &Default::default(), Some(tree.path()), roll_fetch::Limits::default()).unwrap();
        let want = format!("version {version} 1m");
        let asked = unix_ms();
        let (status, d) = call(&w.api, "POST", &format!("{env}/deploys"), None, "application/gzip", Some(bundle)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{d}");
        let dep = d["id"].as_str().unwrap().to_string();
        let began = Instant::now();
        let answered = loop {
            if body().await == want {
                break unix_ms();
            }
            if began.elapsed() > Duration::from_secs(300) {
                let (_, d) = call(&w.api, "GET", &format!("{env}/deploys/{dep}"), None, "application/json", None).await;
                let (_, log) = call(&w.api, "GET", &format!("{env}/deploys/{dep}/logs?tail=200"), None, "application/json", None).await;
                panic!("version {version} never answered: {d}\n{log}");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        // The router moves just before the store's switch: the store follows within moments.
        let mut d = Value::Null;
        for _ in 0..250 {
            d = call(&w.api, "GET", &format!("{env}/deploys/{dep}"), None, "application/json", None).await.1;
            if d["status"] == "active" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(d["status"], "active", "{d}");
        // npm's install never ran: its layer came from the cache (this builder's, or roll
        // storage's on a new one), and only the one-line change built.
        let (_, log) = call(&w.api, "GET", &format!("{env}/deploys/{dep}/logs?tail=400"), None, "application/json", None).await;
        assert!(log.as_array().unwrap().iter().all(|l| !l["text"].as_str().unwrap_or("").contains("added 1 package")), "the dependency installed again: {log}");
        // How the image reached the daemon, and BuildKit's export.
        for l in log.as_array().unwrap().iter().filter_map(|l| l["text"].as_str()).filter(|t| t.contains("into Docker") || (["exporting", "copying", "sending"].iter().any(|w| t.contains(w)) && t.ends_with("done"))) {
            eprintln!("  {l}");
        }
        (Phases::of(&d, asked, answered), d)
    };
    let cached = |d: &Value| d["build_steps"].as_array().map(|v| v.iter().filter(|s| s["cached"] == true).count()).unwrap_or(0);
    // One untimed first: the first deploy pulled the base images and wrote the layers.
    redeploy(false).await;
    let mut node = Vec::new();
    for _ in 0..5 {
        let (p, d) = redeploy(false).await;
        eprintln!("MEASURED a warm redeploy on one node: {} ({} build steps cached)", p.line(), cached(&d));
        node.push(p);
    }
    let mut fresh = Vec::new();
    for _ in 0..3 {
        let (p, d) = redeploy(true).await;
        eprintln!("MEASURED a redeploy on a new builder reading roll storage's layers: {} ({} build steps cached)", p.line(), cached(&d));
        fresh.push(p);
    }
    let (node_m, fresh_m) = (Phases::median(&node), Phases::median(&fresh));
    let spread = |v: &[Phases]| (v.iter().map(|p| p.total).min().unwrap(), v.iter().map(|p| p.total).max().unwrap());
    eprintln!("MEASURED a warm redeploy on one node, median of {}: {} (spread {:?} ms)", node.len(), node_m.line(), spread(&node));
    eprintln!("MEASURED a redeploy on a new builder reading roll storage's layers, median of {}: {} (spread {:?} ms)", fresh.len(), fresh_m.line(), spread(&fresh));
    within_ceiling("a warm redeploy on one node", Duration::from_millis(node_m.total as u64), 11_000);
    within_ceiling("a redeploy on a new builder reading roll storage's layers", Duration::from_millis(fresh_m.total as u64), 36_000);
    assert_eq!(delete_for_good(&w.api, &id).await.0, StatusCode::NO_CONTENT);
    let _ = apps_control::runtime::docker::docker(&["network", "rm", &apps_control::network_name(&w.project, "production")]).await;
    w.apps.shutdown().await;
}

/// A function from the dashboard (README "Functions from the dashboard"): one `index.ts`, built
/// by the functions builder, answers every path; an edit's upload (Node's `(req, res)` now, and a
/// second file) is a new version, live in seconds with the layer cache.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_function_from_one_file_builds_answers_and_an_edit_goes_live() {
    let Some(w) = docker_world().await else { return };
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "hello-fn", "source": {"kind": "upload", "function": true}, "build": {"builder": "functions"}, "run": {"port": 8080, "memory_mb": 256, "cpu": 0.5} })), "application/json", None).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    upload_tree(&w, &id, &[("index.ts", "export default (req: Request): Response => new Response(`one ${new URL(req.url).pathname}`);\n")]).await;
    let (_, env) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None, "application/json", None).await;
    let host = env["url"].as_str().unwrap().trim_start_matches("http://").split(':').next().unwrap().to_string();
    let fetch = |path: &'static str| {
        let req = Request::get(path).header("host", host.as_str()).body(Body::empty()).unwrap();
        let public = w.public.clone();
        async move {
            let resp = public.oneshot(req).await.unwrap();
            let st = resp.status();
            (st, String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap())
        }
    };
    assert_eq!(fetch("/any/path").await, (StatusCode::OK, "one /any/path".to_string()));
    let began = Instant::now();
    upload_tree(&w, &id, &[("index.js", "const { word } = require('./lib/word.js');\nmodule.exports = (req, res) => res.status(201).send(word);\n"), ("lib/word.js", "exports.word = 'two';\n"), ("package.json", "{\"type\": \"commonjs\"}")]).await;
    let took = began.elapsed();
    eprintln!("an edit live in {:.2} s", took.as_secs_f64());
    assert_eq!(fetch("/").await, (StatusCode::CREATED, "two".to_string()));
    assert_eq!(delete_for_good(&w.api, &id).await.0, StatusCode::NO_CONTENT);
    let _ = apps_control::runtime::docker::docker(&["network", "rm", &apps_control::network_name(&w.project, "production")]).await;
    w.apps.shutdown().await;
}

/// A static site's functions run (the `functions` builder): Netlify's Web handler and its Lambda
/// one, Vercel's `(req, res)` and a TypeScript Web handler, each answering at its path. Its edge
/// functions run on Deno (Netlify's): one answers its own path, one wraps the site's answer
/// through `context.next()`, which comes back to the apps listener signed (as instances reach it
/// for traces) and answers the site's files.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_static_sites_functions_build_and_answer() {
    // The apps listener, where `next()` comes back: served for real (instances reach it).
    let listener = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let Some(w) = docker_world_with(None, |c| c.otlp_base = Some(format!("http://127.0.0.1:{port}"))).await else { return };
    let app = w.public.clone();
    tokio::spawn(async move { axum::serve(listener, app.into_make_service()).await });
    let files = [
        ("index.html", "<h1>site</h1>"),
        ("netlify/functions/hello.mjs", "export default async (req) => new Response(`hello ${new URL(req.url).searchParams.get('who')}`)"),
        ("netlify/functions/legacy.js", "exports.handler = async (event) => ({ statusCode: 201, body: `legacy ${event.httpMethod}` })"),
        ("api/ping.js", "module.exports = (req, res) => res.status(200).json({ pong: req.query.n })"),
        ("api/web.ts", "export default async (req: Request): Promise<Response> => new Response('typed')"),
        ("netlify/edge-functions/hi.ts", "export default (req: Request) => new Response(`hi from ${typeof Deno}`);\nexport const config = { path: '/hi' };\n"),
        ("netlify/edge-functions/shout.ts", "export default async (req: Request, ctx: any) => new Response((await (await ctx.next()).text()).toUpperCase(), { headers: { 'x-edge': '1' } });\nexport const config = { path: ['/', '/index.html'] };\n"),
        ("netlify/edge-functions/flag.ts", "export default (req: Request, ctx: any) => new Response(String(ctx.config.banner));\nexport const config = { path: '/flag' };\n"),
    ];
    let (site, site_host) = deploy_tree(&w, "site", &files).await;
    // The site's runtime config, set before its functions deploy: they read it as `context.config`.
    let site_env = format!("/v1/apps/services/{site}/environments/production");
    assert_eq!(call(&w.api, "PUT", &site_env, Some(json!({"config": {"banner": "sale"}})), "application/json", None).await.0, StatusCode::OK);
    // What "Run its functions" makes: a functions build kept as the site's (`functions_for`).
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "site-fn", "source": {"kind": "upload"}, "build": {"builder": "functions"}, "run": {"memory_mb": 256, "cpu": 0.5}, "functions_for": site })), "application/json", None).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let fns = svc["id"].as_str().unwrap().to_string();
    upload_tree(&w, &fns, &files).await;
    let (_, env) = call(&w.api, "GET", &format!("/v1/apps/services/{fns}/environments/production"), None, "application/json", None).await;
    let host = env["url"].as_str().unwrap().trim_start_matches("http://").split(':').next().unwrap().to_string();
    let fetch = |path: &'static str| {
        let req = Request::get(path).header("host", host.as_str()).body(Body::empty()).unwrap();
        let public = w.public.clone();
        async move {
            let resp = public.oneshot(req).await.unwrap();
            let st = resp.status();
            (st, String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap())
        }
    };
    assert_eq!(fetch("/.netlify/functions/hello?who=roll").await, (StatusCode::OK, "hello roll".to_string()));
    assert_eq!(fetch("/.netlify/functions/legacy").await, (StatusCode::CREATED, "legacy GET".to_string()));
    assert_eq!(fetch("/api/ping?n=7").await, (StatusCode::OK, r#"{"pong":"7"}"#.to_string()));
    assert_eq!(fetch("/api/web").await, (StatusCode::OK, "typed".to_string()));
    assert_eq!(fetch("/api/nope").await.0, StatusCode::NOT_FOUND);
    let fetch = |path: &'static str| {
        let req = Request::get(path).header("host", site_host.as_str()).body(Body::empty()).unwrap();
        let public = w.public.clone();
        async move {
            let resp = public.oneshot(req).await.unwrap();
            let st = resp.status();
            (st, String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap())
        }
    };
    assert_eq!(fetch("/hi").await, (StatusCode::OK, "hi from object".to_string()));
    let got = fetch("/").await;
    let (_, log) = call(&w.api, "GET", &format!("/v1/apps/services/{fns}/environments/production/logs?tail=40"), None, "application/json", None).await;
    assert_eq!(got, (StatusCode::OK, "<H1>SITE</H1>".to_string()), "next() read the site's own file: {log}");
    // Its config, and a change to it without a deploy (the server's long poll has it at once).
    let mut flag = (StatusCode::NOT_FOUND, String::new());
    for _ in 0..100 {
        flag = fetch("/flag").await;
        if flag.1 == "sale" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(flag, (StatusCode::OK, "sale".to_string()));
    call(&w.api, "PUT", &site_env, Some(json!({"config": {"banner": "gone"}})), "application/json", None).await;
    for _ in 0..100 {
        flag = fetch("/flag").await;
        if flag.1 == "gone" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(flag, (StatusCode::OK, "gone".to_string()), "no deploy");
    for id in [&site, &fns] {
        assert_eq!(delete_for_good(&w.api, id).await.0, StatusCode::NO_CONTENT);
    }
    let _ = apps_control::runtime::docker::docker(&["network", "rm", &apps_control::network_name(&w.project, "production")]).await;
    w.apps.shutdown().await;
}

/// What the generated Dockerfiles of Node, Python and Go make actually builds and answers, and a
/// Node cold start (node started directly, no npm in front) is measured. A multi-stage
/// Dockerfile's `build.target` builds its stage; the pinned OpenTelemetry agents (`build.otel`)
/// install and start (their traces to an intake that isn't there: an exporter's failure never
/// stops the app); a variable kept as a file is in the container at its path before it starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn generated_node_python_and_go_images_build_and_answer() {
    let Some(w) = docker_world_with(None, |c| c.otlp_base = Some("http://127.0.0.1:9".into())).await else { return };
    let node = deploy_tree(&w, "node", &[
        ("package.json", r#"{"name": "n", "version": "1.0.0", "scripts": {"start": "node server.js"}}"#),
        ("server.js", "require('http').createServer((q, r) => r.end('node ok')).listen(process.env.PORT)"),
    ]).await;
    let python = deploy_tree(&w, "python", &[
        ("requirements.txt", ""),
        ("main.py", "import os, http.server\nclass H(http.server.BaseHTTPRequestHandler):\n    def do_GET(self):\n        self.send_response(200); self.end_headers(); self.wfile.write(b'python ok')\nhttp.server.HTTPServer(('0.0.0.0', int(os.environ['PORT'])), H).serve_forever()\n"),
    ]).await;
    let go = deploy_tree(&w, "go", &[
        ("go.mod", "module example.com/g\n\ngo 1.24\n"),
        ("main.go", "package main\n\nimport (\n\t\"net/http\"\n\t\"os\"\n)\n\nfunc main() {\n\thttp.HandleFunc(\"/\", func(w http.ResponseWriter, r *http.Request) { w.Write([]byte(\"go ok\")) })\n\thttp.ListenAndServe(\":\"+os.Getenv(\"PORT\"), nil)\n}\n"),
    ]).await;
    for ((_, host), want) in [(&node, "node ok"), (&python, "python ok"), (&go, "go ok")] {
        let resp = w.public.clone().oneshot(Request::get("/").header("host", host.as_str()).body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{want}");
        assert_eq!(&resp.into_body().collect().await.unwrap().to_bytes()[..], want.as_bytes());
    }
    let live = w.apps.live(&node.0, "production");
    let mut cold = Vec::new();
    for _ in 0..5 {
        live.sleep().await;
        let (st, t) = get(&w.public, &node.1).await;
        assert_eq!(st, StatusCode::OK);
        cold.push(t);
    }
    eprintln!("MEASURED Node 22 cold start from stopped (node server.js, no npm): median {} ms (all {:?})", median(cold.clone()).as_millis(), cold.iter().map(|d| d.as_millis()).collect::<Vec<_>>());
    within_ceiling("a Node 22 cold start from stopped", median(cold), 1100);
    // The last stage would exit at once: `build.target` builds the one that serves.
    let staged = "FROM busybox:1.37 AS web\nRUN mkdir /site && echo '<h1>the web stage</h1>' > /site/index.html\nCMD [\"sh\", \"-c\", \"httpd -f -p $PORT -h /site\"]\n\nFROM busybox:1.37\nCMD [\"false\"]\n";
    builds_and_answers(&w, "staged", &[("Dockerfile", staged)], "the web stage", json!({"builder": "dockerfile", "target": "web"})).await;
    let traces = json!({"traces": true});
    builds_and_answers_in(&w, "node-otel", &[
        ("package.json", r#"{"name": "n", "version": "1.0.0", "scripts": {"start": "node server.js"}}"#),
        ("server.js", "require('http').createServer((q, r) => r.end('node ' + (process.env.NODE_OPTIONS || ''))).listen(process.env.PORT)"),
    ], "auto-instrumentations-node", json!({"otel": true}), traces.clone()).await;
    builds_and_answers_in(&w, "python-otel", &[
        ("requirements.txt", ""),
        ("main.py", "import os, sys, http.server
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        ok = 'opentelemetry' in sys.modules
        self.send_response(200); self.end_headers(); self.wfile.write(b'python otel ' + str(ok).encode())
http.server.HTTPServer(('0.0.0.0', int(os.environ['PORT'])), H).serve_forever()
"),
    ], "python otel True", json!({"otel": true}), traces.clone()).await;
    // .NET's: its zip checked for the build's architecture, its startup hook and native profiler
    // both loaded (a wrong profiler path only logs).
    builds_and_answers_in(&w, "dotnet-otel", &[
        ("app.csproj", "<Project Sdk=\"Microsoft.NET.Sdk.Web\"><PropertyGroup><TargetFramework>net9.0</TargetFramework><ImplicitUsings>enable</ImplicitUsings></PropertyGroup></Project>\n"),
        ("Program.cs", "var app = WebApplication.CreateBuilder(args).Build();\napp.MapGet(\"/\", () => \"dotnet otel \" + (AppDomain.CurrentDomain.GetAssemblies().Any(a => a.GetName().Name!.StartsWith(\"OpenTelemetry.AutoInstrumentation\")) && File.ReadAllText(\"/proc/self/maps\").Contains(\"OpenTelemetry.AutoInstrumentation.Native.so\")));\napp.Run();\n"),
    ], "dotnet otel True", json!({"otel": true}), traces).await;
    {
        let start = "mkdir -p /tmp/w; cat /etc/secrets/app.conf > /tmp/w/index.html; httpd -f -p $PORT -h /tmp/w";
        let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "filed", "source": {"kind": "image", "image": "busybox:1.37"}, "run": {"port": 8080, "start": start, "memory_mb": 256, "cpu": 0.5} })), "application/json", None).await;
        assert_eq!(st, StatusCode::CREATED, "{svc}");
        let id = svc["id"].as_str().unwrap().to_string();
        let env = format!("/v1/apps/services/{id}/environments/production");
        let settled = |dep: String| {
            let (api, env) = (w.api.clone(), env.clone());
            async move {
                for _ in 0..1200 {
                    let (_, x) = call(&api, "GET", &format!("{env}/deploys/{dep}"), None, "application/json", None).await;
                    if !["queued", "building", "deploying"].contains(&x["status"].as_str().unwrap_or("")) {
                        return x;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Value::Null
            }
        };
        settled(svc["environments"][0]["latest"]["id"].as_str().unwrap().to_string()).await;
        let (st, v) = call(&w.api, "PATCH", &format!("{env}/variables"), Some(json!({"set": {"APP_CONF": "from-a-file\nline two"}, "files": {"APP_CONF": "/etc/secrets/app.conf"}})), "application/json", None).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        let (_, r) = call(&w.api, "POST", &format!("{env}/redeploy"), Some(json!({})), "application/json", None).await;
        let d = settled(r["id"].as_str().unwrap_or_else(|| panic!("{r}")).to_string()).await;
        assert_eq!(d["status"], "active", "{d}");
        let host = svc["environments"][0]["url"].as_str().unwrap().trim_start_matches("http://").split(':').next().unwrap().to_string();
        let resp = w.public.clone().oneshot(Request::get("/").header("host", &host).body(Body::empty()).unwrap()).await.unwrap();
        let body = String::from_utf8_lossy(&resp.into_body().collect().await.unwrap().to_bytes()).to_string();
        assert_eq!(body, "from-a-file\nline two");
        delete_for_good(&w.api, &id).await;
    }
    for (id, _) in [&node, &python, &go] {
        assert_eq!(delete_for_good(&w.api, id).await.0, StatusCode::NO_CONTENT);
    }
    let _ = apps_control::runtime::docker::docker(&["network", "rm", &apps_control::network_name(&w.project, "production")]).await;
    w.apps.shutdown().await;
}

/// `builder = "buildpacks"`: a tiny Node app built by the pinned builder's lifecycle as a
/// BuildKit step (no Docker socket), answering from the buildpacks' web process; then, on the
/// same image, a start command, which roll runs with `sh` and so through the launcher (node is
/// on the buildpacks' PATH). Its images go with the service; the builder and run images stay in
/// BuildKit's cache, as every base image does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_buildpacks_build_runs_on_the_pinned_builder() {
    let Some(w) = docker_world().await else { return };
    let files = [
        ("package.json", r#"{"name": "bp", "version": "1.0.0", "scripts": {"start": "node index.js"}, "engines": {"node": "22.x"}}"#),
        ("package-lock.json", r#"{"name": "bp", "version": "1.0.0", "lockfileVersion": 3, "requires": true, "packages": {"": {"name": "bp", "version": "1.0.0", "engines": {"node": "22.x"}}}}"#),
        ("index.js", "require('http').createServer((q, r) => r.end('buildpacks ' + (process.env.HOW || 'web'))).listen(process.env.PORT)"),
    ];
    let t = Instant::now();
    let (id, host) = deploy_tree_with(&w, "roll-apps-test-buildpacks", &files, json!({"builder": "buildpacks"})).await;
    eprintln!("MEASURED a buildpacks build of a tiny Node app, deployed: {} s", t.elapsed().as_secs());
    let answer = || async {
        let resp = w.public.clone().oneshot(Request::get("/").header("host", host.as_str()).body(Body::empty()).unwrap()).await.unwrap();
        String::from_utf8_lossy(&resp.into_body().collect().await.unwrap().to_bytes()).into_owned()
    };
    assert_eq!(answer().await, "buildpacks web");
    let env = format!("/v1/apps/services/{id}/environments/production");
    let (st, v) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"start": "HOW=start node index.js"}})), "application/json", None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let (_, r) = call(&w.api, "POST", &format!("{env}/redeploy"), Some(json!({})), "application/json", None).await;
    let dep = r["id"].as_str().unwrap_or_else(|| panic!("{r}")).to_string();
    let mut d = Value::Null;
    for _ in 0..1200 {
        d = call(&w.api, "GET", &format!("{env}/deploys/{dep}"), None, "application/json", None).await.1;
        if !["queued", "building", "deploying"].contains(&d["status"].as_str().unwrap_or("")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(d["status"], "active", "{d}");
    assert_eq!(answer().await, "buildpacks start");
    assert_eq!(delete_for_good(&w.api, &id).await.0, StatusCode::NO_CONTENT);
    let _ = apps_control::runtime::docker::docker(&["network", "rm", &apps_control::network_name(&w.project, "production")]).await;
    w.apps.shutdown().await;
}

/// A volume's backup reads back as a tar that restores it; a cut-short backup restores nothing
/// and leaves the volume as it was. Removing it removes roll apps' own helper still mounting it
/// (the hourly `du`), and fails while another container holds it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_volume_restores_from_its_tar_and_a_broken_one_changes_nothing() {
    use apps_control::runtime::Runtime;
    use tokio::io::AsyncReadExt;
    if std::env::var("ROLL_APPS_DOCKER").ok().as_deref() != Some("1") || !apps_control::runtime::docker::available().await {
        eprintln!("skipped: set ROLL_APPS_DOCKER=1 with Docker running");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let rt = Docker::new(dir.path().join("scratch"));
    let vol = format!("roll-apps-test-restore-{}", std::process::id());
    let sh = |script: &str| {
        let out = std::process::Command::new("docker").args(["run", "--rm", "-v", &format!("{vol}:/data"), "busybox:1.37", "sh", "-c", script]).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap()
    };
    sh("mkdir -p /data/a && echo one > /data/a/f && echo dot > /data/.hidden");
    let mut tar = Vec::new();
    rt.read_volume(&vol).await.unwrap().read_to_end(&mut tar).await.unwrap();
    sh("rm -rf /data/* /data/.hidden && echo later > /data/later");
    // Cut short: refused, and the volume keeps what it had.
    let err = rt.write_volume(&vol, Box::new(std::io::Cursor::new(tar[..700].to_vec()))).await;
    assert!(err.is_err(), "a broken tar is refused");
    assert_eq!(sh("ls -A /data"), "later\n");
    // Whole: exactly the backup's files.
    rt.write_volume(&vol, Box::new(std::io::Cursor::new(tar))).await.unwrap();
    assert_eq!(sh("ls -A /data && cat /data/a/f"), ".hidden\na\none\n");
    let hold = format!("roll-apps-test-hold-{}", std::process::id());
    let held = |label: &[&str]| {
        let mount = format!("{vol}:/data:ro");
        let out = std::process::Command::new("docker").args(["run", "-d", "--name", &hold]).args(label).args(["-v", &mount, "busybox:1.37", "sleep", "300"]).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    };
    held(&["--label", "sh.roll.apps=usage"]);
    assert!(rt.remove_volume(&vol).await.unwrap(), "removed, its usage helper with it");
    assert!(!rt.remove_volume(&vol).await.unwrap(), "gone");
    sh("true");
    held(&[]);
    let refused = rt.remove_volume(&vol).await;
    let _ = std::process::Command::new("docker").args(["rm", "-fv", &hold]).output();
    assert!(refused.is_err(), "another's container still mounts it: it stays, and says so");
    assert!(rt.remove_volume(&vol).await.unwrap());
}

/// MySQL from its template on real Docker (README, "MySQL"): it initializes on its volume and
/// listens on the project's network only; a worker that links it runs a query with the link's
/// variables; and a volume backup dumps the database beside its files first.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_mysql_template_answers_a_linked_service_on_docker() {
    let start = r#"until MYSQL_PWD="$MYSQL_PASSWORD" mysql -h "$MYSQL_HOST" -P "$MYSQL_PORT" -u "$MYSQL_USER" -N -e "CREATE TABLE IF NOT EXISTS t (v INT); INSERT INTO t VALUES (42); SELECT CONCAT('answer=', SUM(v)) FROM t" "$MYSQL_DATABASE"; do sleep 1; done; echo "scheme=${DATABASE_URL%%://*}"; exec sleep 3600"#;
    a_template_answers_a_linked_service_on_docker("mysql", apps_build::templates::MYSQL_IMAGE, start, "scheme=mysql", None).await;
}

/// MongoDB from its template on real Docker (README, "MongoDB"), as MySQL's above: a worker's
/// insert and read through `MONGODB_URL` as the app user, and mongodump's archive before a backup.
/// Then its password rotates: the worker is redeployed as `app_2`, which reads, and `app`'s
/// password is refused once the worker's old deployment is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_mongodb_template_answers_a_linked_service_on_docker() {
    let start = r#"until mongosh --quiet "$MONGODB_URL" --eval 'db.t.insertOne({v: 42}); print("answer=" + db.t.findOne().v)'; do sleep 1; done; echo "scheme=${MONGODB_URL%%://*}"; exec sleep 3600"#;
    let check = ("MONGODB_URL", r#"mongosh --quiet "$U" --eval 'print("read=" + db.t.findOne().v)'"#);
    a_template_answers_a_linked_service_on_docker("mongodb", apps_build::templates::MONGODB_IMAGE, start, "scheme=mongodb", Some(check)).await;
}

/// RabbitMQ from its template on real Docker (README, "RabbitMQ"), as MySQL's above: a worker
/// publishes a message and gets it back through `AMQP_URL` (the image's own Erlang AMQP client),
/// and the definitions are exported before a backup.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_rabbitmq_template_answers_a_linked_service_on_docker() {
    let start = r#"until ERL_CRASH_DUMP_SECONDS=0 erl -noshell -pa /opt/rabbitmq/plugins/*/ebin -eval '{ok, _} = application:ensure_all_started(amqp_client), {ok, P} = amqp_uri:parse(os:getenv("AMQP_URL")), {ok, C} = amqp_connection:start(P), {ok, Ch} = amqp_connection:open_channel(C), {_, Q, _, _} = amqp_channel:call(Ch, {'"'"'queue.declare'"'"', 0, <<"t">>, false, true, false, false, false, []}), ok = amqp_channel:call(Ch, {'"'"'basic.publish'"'"', 0, <<>>, Q, false, false}, {amqp_msg, {'"'"'P_basic'"'"', undefined, undefined, undefined, 2, undefined, undefined, undefined, undefined, undefined, undefined, undefined, undefined, undefined, undefined}, <<"42">>}), timer:sleep(200), {_, {amqp_msg, _, V}} = amqp_channel:call(Ch, {'"'"'basic.get'"'"', 0, Q, true}), io:format("answer=~s~n", [V]), halt(0).'; do sleep 1; done; echo "scheme=${AMQP_URL%%://*}"; exec sleep 3600"#;
    a_template_answers_a_linked_service_on_docker("rabbitmq", apps_build::templates::RABBITMQ_IMAGE, start, "scheme=amqp", None).await;
}

/// A template's database, and a worker of the same image (it has the client) that links it and
/// runs `start`: its output has `answer=42` and `scheme`. With `rotated` (the link's URL variable,
/// and a command in the worker that reads 42 with the URL `$U`), the password rotates after.
async fn a_template_answers_a_linked_service_on_docker(template: &str, image: &str, start: &str, scheme: &str, rotated: Option<(&str, &str)>) {
    use apps_control::runtime::docker::{docker, docker_within};
    let Some(w) = docker_world().await else { return };
    // Pulled first: what's timed is its start, not the download.
    docker_within(&["pull", "-q", image], Some(Duration::from_secs(900))).await.unwrap();
    let t = Instant::now();
    let (st, db) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "db", "template": template })), "application/json", None).await;
    assert_eq!(st, StatusCode::CREATED, "{db}");
    let id = db["id"].as_str().unwrap().to_string();
    let env = format!("/v1/apps/services/{id}/environments/production");
    let dep = db["environments"][0]["latest"]["id"].as_str().unwrap().to_string();
    let logs = |path: String| {
        let api = w.api.clone();
        async move { call(&api, "GET", &format!("{path}/logs?tail=200"), None, "application/json", None).await.1.as_array().into_iter().flatten().map(|l| l["text"].as_str().unwrap_or("").to_string()).collect::<Vec<_>>().join("\n") }
    };
    for _ in 0..3000 {
        let (_, x) = call(&w.api, "GET", &format!("{env}/deploys/{dep}"), None, "application/json", None).await;
        if x["status"] == "active" {
            break;
        }
        assert!(!["failed", "canceled"].contains(&x["status"].as_str().unwrap_or("")), "{x}\n{}", logs(env.clone()).await);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let started = t.elapsed();
    // A worker of the same image (it has the client) that links it: the query over the network.
    let (st, client) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "client", "source": {"kind": "image", "image": image}, "run": {"type": "worker", "start": start, "memory_mb": 256, "cpu": 0.5}, "links": [{"kind": "service", "ref": id}] })), "application/json", None).await;
    assert_eq!(st, StatusCode::CREATED, "{client}");
    let cid = client["id"].as_str().unwrap().to_string();
    let cenv = format!("/v1/apps/services/{cid}/environments/production");
    let mut out = String::new();
    for _ in 0..1200 {
        out = logs(cenv.clone()).await;
        if out.contains("scheme=") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(out.contains("answer=42") && out.contains(scheme), "the query went through the link: {out}");
    let queried = t.elapsed();
    // The data tab reads it in its instance (README, "Data tab"): the worker's table, then its
    // rows, cut at the limit; a write is refused by the server's read-only session.
    let data = |path: &str, body: Option<Value>| {
        let (api, path) = (w.api.clone(), format!("{env}/template/{path}"));
        async move { call(&api, if body.is_some() { "POST" } else { "GET" }, &path, body, "application/json", None).await }
    };
    // As roll_read, which the deploy going live makes (a 409 until it has).
    let (mut st, mut tables) = data("tables", None).await;
    for _ in 0..300 {
        if st != StatusCode::CONFLICT {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        (st, tables) = data("tables", None).await;
    }
    assert!(st == StatusCode::OK && tables["tables"].as_array().unwrap().iter().any(|x| x["name"] == "t"), "{tables}");
    match template {
        "mysql" => {
            let (st, q) = data("query", Some(json!({ "query": "SELECT v, NULL AS n, 'NULL' AS s FROM t\nUNION ALL SELECT 7, NULL, 'x' -- two", "limit": 1 }))).await;
            assert_eq!((st, &q["columns"], &q["rows"], &q["cut"]), (StatusCode::OK, &json!(["v", "n", "s"]), &json!([["42", null, "NULL"]]), &json!("rows")), "{q}");
            let (st, e) = data("query", Some(json!({ "query": "WITH x AS (SELECT 1) DELETE FROM t" }))).await;
            assert!(st == StatusCode::BAD_REQUEST && (e.to_string().contains("READ ONLY") || e.to_string().contains("denied")), "{st}: {e}");
            // A line break before a digit stays one (review 25, finding 4: `\012` then `4` was `T`).
            let (st, q) = data("query", Some(json!({ "query": "SELECT v FROM t WHERE v IN (1,\n42)" }))).await;
            assert_eq!((st, &q["rows"]), (StatusCode::OK, &json!([["42"]])), "{q}");
            // The table browser's read (README, "Data tab"): an integer compared with a hex
            // literal, a `contains` with LIKE's own characters, a hostile value that matches nothing.
            let browse = |filters: Value| json!({ "browse": { "table": "t", "sort": [{ "column": "v", "desc": true }], "filters": filters } });
            let (st, q) = data("query", Some(browse(json!([{ "column": "v", "op": "gt", "value": "41" }, { "column": "v", "op": "contains", "value": "4" }])))).await;
            assert_eq!((st, &q["rows"][0][0]), (StatusCode::OK, &json!("42")), "{q}");
            let (st, q) = data("query", Some(browse(json!([{ "column": "v", "op": "contains", "value": "%_!\\' OR 1=1 -- `" }])))).await;
            assert_eq!((st, &q["rows"]), (StatusCode::OK, &json!([])), "{q}");
            // Review 25, finding 1: the client read `--\x01` as no comment and ran the rest as root.
            // Refused, as a plain write is; and roll_read's own grants refuse a write that gets past
            // every check, with the table as it was.
            for query in ["SELECT 1 --\u{1} ;SET SESSION TRANSACTION READ WRITE;DROP DATABASE app;", "DROP TABLE t"] {
                let (st, e) = data("query", Some(json!({ "query": query }))).await;
                assert_eq!(st, StatusCode::BAD_REQUEST, "{query}: {e}");
            }
            let reader = w.apps.store.variables(&id, "production").unwrap().remove("MYSQL_READ_PASSWORD").expect("the reader's password, sealed");
            // The instance (`roll-apps-<service>-production-<deployment>-<n>`), not a helper beside it.
            let db = docker(&["ps", "--format", "{{.Names}}", "--filter", &format!("label=sh.roll.apps={id}")]).await.unwrap();
            let db = db.lines().find(|n| n.contains("-production-") && n.rsplit_once('-').is_some_and(|(_, i)| i.parse::<u32>().is_ok())).unwrap_or_else(|| panic!("the database runs: {db}")).to_string();
            let as_reader = |sql: &str| {
                let o = std::process::Command::new("docker").args(["exec", "-e", "MYSQL_PWD", &db, "mysql", "-uroll_read", "-N", "-e", sql, "app"]).env("MYSQL_PWD", &reader).output().unwrap();
                (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned() + &String::from_utf8_lossy(&o.stderr))
            };
            let (ok, grants) = as_reader("SHOW GRANTS");
            assert!(ok && grants.trim().lines().count() == 1 && grants.contains("GRANT SELECT, SHOW VIEW ON *.* TO `roll_read`@`localhost`"), "{grants}");
            for sql in ["SET SESSION TRANSACTION READ WRITE; DROP TABLE t", "SET SESSION TRANSACTION READ WRITE; DELETE FROM t", "SET GLOBAL read_only = ON", "SELECT LOAD_FILE('/etc/passwd') IS NULL"] {
                let (ok, out) = as_reader(sql);
                assert!(!ok || out.trim() == "1", "{sql}: {out}");
            }
            let (st, q) = data("query", Some(json!({ "query": "SELECT COUNT(*) AS n FROM t" }))).await;
            assert!(st == StatusCode::OK && q["rows"][0][0].as_str().is_some_and(|n| n != "0"), "the table is as it was: {q}");
            // Text in any language (review 33, finding 6): a name and a value past ASCII come back
            // as written, and a browse's `eq` on them finds the row.
            let root = w.apps.store.variables(&id, "production").unwrap().remove("MYSQL_ROOT_PASSWORD").expect("root's password");
            let made = std::process::Command::new("docker")
                .args(["exec", "-e", "MYSQL_PWD", &db, "mysql", "-uroot", "--default-character-set=utf8mb4", "-e", "CREATE TABLE u (id INT PRIMARY KEY, prénom VARCHAR(40)) DEFAULT CHARSET utf8mb4; INSERT INTO u VALUES (1, 'café ő 😀'); CREATE TABLE o (id INT PRIMARY KEY, u_id INT, meta JSON, at DATETIME, paid BOOL, FOREIGN KEY (u_id) REFERENCES u (id)); INSERT INTO o VALUES (1, 1, '{\"it''s\": 1}', '2024-01-02 03:04:05', TRUE), (2, 1, '{}', '2024-01-02 03:04:05', FALSE)", "app"])
                .env("MYSQL_PWD", &root)
                .output()
                .unwrap();
            assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
            let (st, q) = data("query", Some(json!({ "query": "SELECT * FROM u" }))).await;
            assert_eq!((st, &q["columns"], &q["rows"]), (StatusCode::OK, &json!(["id", "prénom"]), &json!([["1", "café ő 😀"]])), "{q}");
            let (st, q) = data("query", Some(json!({ "browse": { "table": "u", "filters": [{ "column": "prénom", "op": "eq", "value": "café ő 😀" }] } }))).await;
            assert_eq!((st, &q["rows"]), (StatusCode::OK, &json!([["1", "café ő 😀"]])), "{q}");
            // The browser knows the table (README, "Data tab"): a key and a foreign key in the
            // columns read, and a date, a boolean and a JSON key filtered by literals roll wrote.
            let (st, c) = data("tables/o/columns", None).await;
            assert_eq!((st, &c["fields"][0]["primary_key"], &c["fields"][1]["references"], &c["fields"][4]["type"]), (StatusCode::OK, &json!(true), &json!({ "database": "app", "table": "u", "column": "id" }), &json!("tinyint(1)")), "{c}");
            let typed = json!([{ "column": "at", "op": "after", "value": "2024-01-02T03:04" }, { "column": "at", "op": "before", "value": "2024-01-03" }, { "column": "paid", "op": "is_true" }, { "column": "meta", "op": "has_key", "value": "it's" }]);
            let (st, q) = data("query", Some(json!({ "browse": { "table": "o", "filters": typed } }))).await;
            assert_eq!((st, q["rows"].as_array().map(|r| r.iter().map(|r| r[0].clone()).collect::<Vec<_>>())), (StatusCode::OK, Some(vec![json!("1")])), "{q}");
            // A download past 500 rows and the first MiB streams, and says it was cut at 50,000
            // in its last line (README, "Downloads").
            let digits = "(SELECT 0 d UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4 UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9)";
            let many = format!("SELECT a.d * 10000 + b.d * 1000 + c.d * 100 + e.d * 10 + f.d AS i, REPEAT('x', 20) AS p FROM {digits} a, {digits} b, {digits} c, {digits} e, {digits} f");
            let req = Request::builder().method("POST").uri(format!("{env}/template/query")).header("content-type", "application/json").body(Body::from(json!({ "query": many, "format": "csv" }).to_string())).unwrap();
            let resp = w.api.clone().oneshot(req).await.unwrap();
            let (st, cut) = (resp.status(), resp.headers().get("x-roll-cut").cloned());
            let csv = String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
            let lines: Vec<&str> = csv.lines().collect();
            assert!(st == StatusCode::OK && cut.is_none() && lines.len() == 50_002 && lines[0] == "\"i\",\"p\"" && lines[50_001].starts_with("# roll: cut at 50000 rows"), "{st} {:?} {:?}", lines.len(), lines.last());
        }
        "mongodb" => {
            let (st, q) = data("query", Some(json!({ "query": r#"{"find": "t", "projection": {"_id": 0}}"# }))).await;
            assert_eq!((st, &q["columns"], &q["rows"][0]), (StatusCode::OK, &json!(["v"]), &json!([42])), "{q}");
            // A collection's fields: its documents' keys, read by the server alone.
            let (st, c) = data("tables/t/columns", None).await;
            assert_eq!((st, &c["columns"], &c["fields"][0]["primary_key"], &c["fields"][0]["type"]), (StatusCode::OK, &json!(["_id", "v"]), &json!(true), &json!("objectId")), "{c}");
            // The table browser's find (README, "Data tab"): a number typed as text matches, the
            // sort a list in its order, a regex's characters escaped.
            let (st, q) = data("query", Some(json!({ "browse": { "table": "t", "sort": [{ "column": "v", "desc": true }, { "column": "_id" }], "filters": [{ "column": "v", "op": "eq", "value": "42" }] } }))).await;
            assert_eq!((st, &q["columns"], &q["rows"][0][1]), (StatusCode::OK, &json!(["_id", "v"]), &json!(42)), "{q}");
            let (st, q) = data("query", Some(json!({ "browse": { "table": "t", "filters": [{ "column": "_id", "op": "contains", "value": ".*" }] } }))).await;
            assert_eq!((st, &q["rows"]), (StatusCode::OK, &json!([])), "{q}");
        }
        _ => assert_eq!(data("query", Some(json!({ "query": "x" }))).await.0, StatusCode::BAD_REQUEST),
    }
    // Never on the host's public side: no port of its own, only its private name.
    let (_, e) = call(&w.api, "GET", &env, None, "application/json", None).await;
    assert!(e["url"].is_null() && e["tcp"].is_null(), "{e}");
    // A backup dumps it first.
    let (st, b) = call(&w.api, "POST", &format!("{env}/volume/backups"), Some(json!({})), "application/json", None).await;
    assert!(st.is_success(), "{b}");
    let said = logs(env.clone()).await;
    assert!(said.contains("beside its files for the backup"), "{said}");
    eprintln!("MEASURED the {template} template: live {} ms after it was made (first start, data directory initialized), a linked worker's query answered at {} ms", started.as_millis(), queried.as_millis());
    if let Some((var, read)) = rotated {
        let values = format!("/v1/apps/services/{cid}/environments/production/variables/values");
        let url = || {
            let (api, path) = (w.api.clone(), values.clone());
            async move { call(&api, "GET", &path, None, "application/json", None).await.1[var].as_str().unwrap_or_default().to_string() }
        };
        let old = url().await;
        let (st, r) = call(&w.api, "POST", &format!("{env}/template/rotate"), None, "application/json", None).await;
        assert_eq!((st, &r["user"], &r["deployments"][0]["status"]), (StatusCode::OK, &json!("app_2"), &json!("active")), "{r}\n{}", logs(env.clone()).await);
        let new = url().await;
        assert!(new.contains("://app_2:") && new != old, "{new}");
        // The old user goes once the worker's old deployment drained.
        for _ in 0..1800 {
            if logs(env.clone()).await.contains("was dropped") {
                break;
            }
            w.apps.revoke_pass(code_sql::now_ms()).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(logs(env.clone()).await.contains("old user app was dropped"), "{}", logs(env.clone()).await);
        // (Its instance: a scan of its image may run beside it, and has its label.)
        let worker = docker(&["ps", "--format", "{{.Names}}", "--filter", &format!("label=sh.roll.apps={cid}")]).await.unwrap();
        let worker = worker.lines().find(|n| n.contains("-production-")).expect("the worker runs").to_string();
        let as_ = |u: String| {
            let worker = worker.clone();
            async move { docker(&["exec", "-e", &format!("U={u}"), &worker, "sh", "-c", read]).await.map(|o| o.contains("read=42")).unwrap_or(false) }
        };
        assert!(as_(new).await, "the new user reads");
        assert!(!as_(old).await, "the old password is refused");
    }
    for s in [&cid, &id] {
        assert_eq!(delete_for_good(&w.api, s).await.0, StatusCode::NO_CONTENT);
    }
    let _ = docker(&["network", "rm", &apps_control::network_name(&w.project, "production")]).await;
    w.apps.shutdown().await;
}

/// A preview of a service that links a MySQL template gets a MySQL of its own on real Docker
/// (README, "Templates in previews"): the preview's worker queries `db.pv-1.internal` with
/// passwords that aren't production's, on a fresh volume. Its insert is idempotent: the database
/// sleeps right after its deploy (nothing used it yet), so a first try can end mid-statement.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_preview_reaches_its_own_mysql_on_docker() {
    use apps_control::runtime::docker::{docker, docker_within};
    let Some(w) = docker_world().await else { return };
    let image = apps_build::templates::MYSQL_IMAGE;
    docker_within(&["pull", "-q", image], Some(Duration::from_secs(900))).await.unwrap();
    let (st, db) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "db", "template": "mysql" })), "application/json", None).await;
    assert_eq!(st, StatusCode::CREATED, "{db}");
    let id = db["id"].as_str().unwrap().to_string();
    let start = r#"until MYSQL_PWD="$MYSQL_PASSWORD" mysql -h "$MYSQL_HOST" -P "$MYSQL_PORT" -u "$MYSQL_USER" -N -e "CREATE TABLE IF NOT EXISTS t (v INT PRIMARY KEY); INSERT IGNORE INTO t VALUES (42); SELECT CONCAT('answer=', SUM(v)) FROM t" "$MYSQL_DATABASE"; do sleep 1; done; echo "host=$MYSQL_HOST"; exec sleep 3600"#;
    let (st, client) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "client", "source": {"kind": "image", "image": image}, "run": {"type": "worker", "start": start, "memory_mb": 256, "cpu": 0.5}, "links": [{"kind": "service", "ref": id}] })), "application/json", None).await;
    assert_eq!(st, StatusCode::CREATED, "{client}");
    let cid = client["id"].as_str().unwrap().to_string();
    // roll previews' two calls: the environment, then a deploy into it.
    let t = Instant::now();
    let pv = format!("/v1/apps/services/{cid}/environments/pv-1");
    let (st, e) = call(&w.api, "PUT", &pv, Some(json!({"ephemeral": true})), "application/json", None).await;
    assert_eq!(st, StatusCode::OK, "{e}");
    let (st, d) = call(&w.api, "POST", &format!("{pv}/deploys"), Some(json!({})), "application/json", None).await;
    assert!(st.is_success(), "{d}");
    let mut out = String::new();
    for _ in 0..3000 {
        out = call(&w.api, "GET", &format!("{pv}/logs?tail=200"), None, "application/json", None).await.1.as_array().into_iter().flatten().map(|l| l["text"].as_str().unwrap_or("").to_string()).collect::<Vec<_>>().join("\n");
        if out.contains("host=") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(out.contains("answer=42") && out.contains("host=db.pv-1.internal"), "the preview's own database: {out}");
    eprintln!("MEASURED a preview's own MySQL: its worker's query answered {} ms after the preview was made", t.elapsed().as_millis());
    let values = |env: &str| {
        let (api, path) = (w.api.clone(), format!("/v1/apps/services/{cid}/environments/{env}/variables/values"));
        async move { call(&api, "GET", &path, None, "application/json", None).await.1["MYSQL_PASSWORD"].clone() }
    };
    assert_ne!(values("pv-1").await, values("production").await, "its own password");
    for s in [&cid, &id] {
        assert_eq!(delete_for_good(&w.api, s).await.0, StatusCode::NO_CONTENT);
    }
    for env in ["production", "pv-1"] {
        let _ = docker(&["network", "rm", &apps_control::network_name(&w.project, env)]).await;
    }
    w.apps.shutdown().await;
}

/// A small busybox site run as a container (a start command keeps it from being served as files): its id and host.
async fn deploy_container(w: &World, name: &str) -> (String, String) {
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": name, "source": {"kind": "upload"}, "build": {"start": "httpd -f -p $PORT -h /site"}, "run": {"memory_mb": 256, "cpu": 0.5} })), "application/json", None).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let tree = tempfile::tempdir().unwrap();
    std::fs::write(tree.path().join("index.html"), "<h1>cold</h1>").unwrap();
    let mut bundle = Vec::new();
    roll_fetch::pack(&mut bundle, &Default::default(), Some(tree.path()), roll_fetch::Limits::default()).unwrap();
    let (_, d) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/deploys"), None, "application/gzip", Some(bundle)).await;
    let dep = d["id"].as_str().unwrap().to_string();
    for _ in 0..1200 {
        let (_, x) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys/{dep}"), None, "application/json", None).await;
        if x["status"] == "active" {
            break;
        }
        assert!(!["failed", "canceled"].contains(&x["status"].as_str().unwrap_or("")), "{x}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let (_, env) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None, "application/json", None).await;
    (id, env["url"].as_str().unwrap().trim_start_matches("http://").split(':').next().unwrap().to_string())
}

/// Service `id`'s production instance container: the one with no `sh.roll.apps.role`. Its
/// sandbox (`network`), waker (`wake`), traffic counter (`flows`) and sidecars (`sidecar`) carry
/// the service's label and share the instance's name as a prefix.
async fn instance_container(id: &str) -> String {
    let listed = apps_control::runtime::docker::docker(&["ps", "-a", "--filter", &format!("label=sh.roll.apps={id}"), "--format", "{{.Names}}\t{{.Label \"sh.roll.apps.role\"}}"]).await.unwrap();
    let prefix = format!("roll-apps-{}-production-", id.trim_start_matches("svc_"));
    listed.lines().filter_map(|l| l.split_once('\t')).find(|(n, role)| n.starts_with(&prefix) && role.is_empty()).map(|(n, _)| n.to_string()).unwrap_or_else(|| panic!("{listed}"))
}

/// `ROLL_APPS_DOCKER_RUNTIME` and the node's checks at start. A runtime the daemon doesn't have
/// refuses the start, naming the variable and what it has. One it has is an instance's runtime
/// (`io.containerd.runc.v2`: runc by the name the daemon lists beside `runc`, so it shows in
/// `HostConfig.Runtime` where the default wouldn't), and
/// `GET /v1/apps` shows it with the metadata probe's answer: on this server nothing answers at
/// 169.254.169.254. The probe's container and network are gone after it, and so are those a
/// process that stopped mid-probe left (#1526).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_configured_runtime_runs_customer_containers_and_the_metadata_probe_cleans_up() {
    use apps_control::runtime::Runtime;
    use apps_control::runtime::docker::docker;
    const RUNTIME: &str = "io.containerd.runc.v2";
    let Some(w) = docker_world_on(|scratch| Docker::new(scratch).with_oci_runtime(Some(RUNTIME.into())), |_| {}, Arc::new(NoSecrets)).await else { return };
    let scratch = tempfile::tempdir().unwrap();
    let missing = Docker::new(scratch.path().join("scratch")).with_oci_runtime(Some("roll-apps-no-such-runtime".into()));
    let e = format!("{:#}", missing.check_node().await.unwrap_err());
    assert!(e.contains("ROLL_APPS_DOCKER_RUNTIME=roll-apps-no-such-runtime") && e.contains("runc"), "{e}");

    // What a rolld stopped mid-probe leaves: its labelled network and container.
    let left = format!("roll-apps-probe-lefttest-{}", std::process::id());
    test_network(&left, "sh.roll.apps=probe").await.unwrap();
    docker(&["create", "--name", &left, "--label", "sh.roll.apps=probe", "--network", &left, "busybox:1.37", "true"]).await.unwrap();
    w.apps.deps.runtime.check_node().await.unwrap();
    let still = |kind: &'static str| {
        let left = left.clone();
        async move { docker(&[kind, "inspect", &left]).await.is_ok() }
    };
    assert!(!still("container").await && !still("network").await, "the last probe's leftovers went first");
    let mut node = Value::Null;
    for _ in 0..600 {
        node = call(&w.api, "GET", "/v1/apps", None, "application/json", None).await.1["node"].clone();
        if node["metadata_endpoint"] != "checking" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert_eq!(node, json!({ "oci_runtime": RUNTIME, "metadata_endpoint": "blocked" }));
    let containers = docker(&["ps", "-a", "--filter", "label=sh.roll.apps=probe", "--format", "{{.Names}}"]).await.unwrap();
    let networks = docker(&["network", "ls", "--filter", "label=sh.roll.apps=probe", "--format", "{{.Name}}"]).await.unwrap();
    assert_eq!((containers.as_str(), networks.as_str()), ("", ""), "the probe's container and network went");

    let run = json!({ "port": 8080, "start": "httpd -f -p 8080 -h /", "memory_mb": 256, "cpu": 0.25 });
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "sandboxed", "source": {"kind": "image", "image": "busybox:1.37"}, "run": run })), "application/json", None).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let mut env = Value::Null;
    for _ in 0..1200 {
        env = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None, "application/json", None).await.1;
        if env["active"].is_object() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(env["active"].is_object(), "{env}");
    let instance = instance_container(&id).await;
    assert_eq!(docker(&["inspect", "-f", "{{.HostConfig.Runtime}}", &instance]).await.unwrap(), RUNTIME, "{instance}");
    assert_eq!(delete_for_good(&w.api, &id).await.0, StatusCode::NO_CONTENT);
}

/// A private network on real Docker: a WireGuard server whose web server answers only inside
/// the tunnel, reached from the service's project network by the route's name through the peer
/// and its forwarder; removed, the peer and forwarder are gone. Then the same for a closed
/// environment: its peer answers on the closed network and gets out through a network of its
/// own, and the closed network still reaches nothing else.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_private_network_reaches_a_host_inside_a_wireguard_tunnel() {
    private_network_on_docker(false).await;
    private_network_on_docker(true).await;
}

async fn private_network_on_docker(closed: bool) {
    use apps_control::runtime::peering_image::WIREGUARD;
    struct Wg(String);
    #[async_trait::async_trait]
    impl apps_control::integrations::SecretSource for Wg {
        fn name(&self) -> &'static str {
            "fake"
        }
        async fn resolve(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Vec<apps_control::integrations::SecretVar>> {
            Ok(vec![])
        }
        async fn bind_ref_runtime(&self, _: apps_control::integrations::Asker<'_>, _: &str, _: &str, _: &str, _: &str) -> anyhow::Result<String> {
            Ok("usr_ada@runtime:production".into())
        }
        async fn resolve_as(&self, _: &str, _: &str, _: &str, _: &str, _: &str) -> anyhow::Result<String> {
            Ok(self.0.clone())
        }
    }
    let docker = |args: &[&str]| {
        let out = std::process::Command::new("docker").args(args).output().unwrap();
        (out.status.success(), String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    if std::env::var("ROLL_APPS_DOCKER").ok().as_deref() != Some("1") {
        return;
    }
    let keys = || docker(&["run", "--rm", "--entrypoint", "sh", WIREGUARD, "-c", "k=$(wg genkey); echo $k $(echo $k | wg pubkey)"]).1.split(' ').map(str::to_string).collect::<Vec<_>>();
    let (server, client) = (keys(), keys());
    let srv = format!("roll-apps-wgtest-{}", std::process::id());
    let conf = format!("[Interface]\nPrivateKey = {}\nAddress = 10.9.0.2/32\n[Peer]\nPublicKey = {}\nEndpoint = {srv}:51820\nAllowedIPs = 10.9.0.1/32\nPersistentKeepalive = 5\n", client[0], server[1]);
    let Some(w) = docker_world_secrets(None, |_| {}, Arc::new(Wg(conf))).await else { return };
    let (id, _) = deploy_container(&w, "vpn").await;
    let env = if closed { "staging" } else { "production" };
    // The customer's side: a WireGuard server where the peer reaches it (an open environment's
    // project network; a closed one's peer's own way out, standing for the internet), its web
    // server only on the tunnel's address.
    let net = if closed {
        let mut req = Request::builder().method("PUT").uri(format!("/v1/apps/services/{id}/environments/staging")).header("content-type", "application/json").body(Body::from(json!({"egress": {"mode": "roll"}}).to_string())).unwrap();
        req.extensions_mut().insert(roll_auth::SignedIn { user: "usr_ada".into(), handle: "ada".into(), admin: true, code_owner: None, fresh_until: 0, session: "ses_1".into() });
        assert!(w.api.clone().oneshot(req).await.unwrap().status().is_success());
        let tree = tempfile::tempdir().unwrap();
        std::fs::write(tree.path().join("index.html"), "<h1>closed</h1>").unwrap();
        let mut bundle = Vec::new();
        roll_fetch::pack(&mut bundle, &Default::default(), Some(tree.path()), roll_fetch::Limits::default()).unwrap();
        let (_, d) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/staging/deploys"), None, "application/gzip", Some(bundle)).await;
        let dep = d["id"].as_str().unwrap().to_string();
        for _ in 0..1200 {
            let (_, x) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/staging/deploys/{dep}"), None, "application/json", None).await;
            if x["status"] == "active" {
                break;
            }
            assert!(!["failed", "canceled"].contains(&x["status"].as_str().unwrap_or("")), "{x}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let out = format!("roll-apps-peer-{}-staging-out", id.trim_start_matches("svc_"));
        test_network(&out, "sh.roll.apps=test").await.unwrap();
        out
    } else {
        apps_control::network_name(&w.project, "production")
    };
    let script = format!("set -e; ip link add wg0 type wireguard; echo {} > /tmp/k; wg set wg0 private-key /tmp/k listen-port 51820 peer {} allowed-ips 10.9.0.2/32; ip addr add 10.9.0.1/24 dev wg0; ip link set wg0 up; exec sleep 600", server[0], client[1]);
    assert!(docker(&["run", "-d", "--name", &srv, "--network", &net, "--cap-drop", "ALL", "--cap-add", "NET_ADMIN", "--entrypoint", "sh", WIREGUARD, "-c", &script]).0);
    std::thread::sleep(Duration::from_millis(500));
    assert!(docker(&["run", "-d", "--name", &format!("{srv}-web"), "--network", &format!("container:{srv}"), "busybox:1.37", "sh", "-c", "mkdir /www; echo private-hello > /www/index.html; exec httpd -f -p 10.9.0.1:8080 -h /www"]).0);
    let url = format!("/v1/apps/services/{id}/environments/{env}/private-network");
    let (st, v) = call(&w.api, "PUT", &url, Some(json!({"secret": format!("roll://{env}/WG"), "routes": [{"name": "db.acme.corp", "target": "10.9.0.1:8080"}]})), "application/json", None).await;
    assert_eq!((st, v["status"].as_str()), (StatusCode::OK, Some("running")), "{v}");
    // From the network the environment's instances are on, by the route's name.
    let instances = if closed { apps_control::closed_network_name(&w.project, "staging") } else { net.clone() };
    let fetch = |url: &str| {
        let out = std::process::Command::new("docker").args(["run", "--rm", "--network", &instances, "busybox:1.37", "wget", "-qO-", "-T", "3", url]).output().unwrap();
        format!("{}{}", String::from_utf8_lossy(&out.stdout).trim(), String::from_utf8_lossy(&out.stderr).trim())
    };
    let mut got = String::new();
    for _ in 0..30 {
        let out = std::process::Command::new("docker").args(["run", "--rm", "--network", &instances, "busybox:1.37", "wget", "-qO-", "-T", "3", "http://db.acme.corp:8080/"]).output().unwrap();
        got = format!("{}{}", String::from_utf8_lossy(&out.stdout).trim(), String::from_utf8_lossy(&out.stderr).trim());
        if got == "private-hello" {
            break;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    let peer = format!("roll-apps-peer-{}-{env}", id.trim_start_matches("svc_"));
    let ok = got == "private-hello";
    // The tunnel reaches the forwarders' ports only, never the network behind it (review 31, finding 5).
    let sysctls = docker(&["inspect", "-f", "{{json .HostConfig.Sysctls}}", &peer]).1;
    // A closed one still reaches nothing else: not the internet past its peer.
    let shut = !closed || fetch("http://1.1.1.1/") != "private-hello" && !fetch("http://1.1.1.1/").contains("<html");
    assert_eq!(call(&w.api, "DELETE", &url, None, "application/json", None).await.0, StatusCode::NO_CONTENT);
    let gone = !docker(&["inspect", &peer]).0 && !docker(&["inspect", &format!("{peer}-8080")]).0;
    let _ = docker(&["rm", "-fv", &format!("{srv}-web"), &srv]);
    delete_for_good(&w.api, &id).await;
    if closed {
        let _ = docker(&["network", "rm", &net]);
    }
    assert!(ok, "through the tunnel: {got:?}");
    assert!(shut, "a closed environment reaches nothing past its routes");
    assert!(gone, "the peer and its forwarder removed");
    assert!(sysctls.contains(r#""net.ipv4.ip_forward":"0""#), "the peer forwards nothing: {sysctls}");
}

/// A Tailscale node as a private network on real Docker: a Headscale control server and a
/// customer's node whose web server answers only on its tailnet address, reached from the
/// project network by the route's name through roll's node (no capabilities, userspace) and its
/// SOCKS5 forwarder.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tailscale_private_network_reaches_a_host_on_the_tailnet() {
    const HEADSCALE: &str = "headscale/headscale@sha256:ea9b5ee06274d757a4d52103de56cd11a9c393acb19d9a35f4b9fe52ada410de";
    use apps_control::runtime::peering_image::TAILSCALE;
    struct Ts(Arc<parking_lot::Mutex<String>>);
    #[async_trait::async_trait]
    impl apps_control::integrations::SecretSource for Ts {
        fn name(&self) -> &'static str {
            "fake"
        }
        async fn resolve(&self, _: &str, _: &str, _: &str) -> anyhow::Result<Vec<apps_control::integrations::SecretVar>> {
            Ok(vec![])
        }
        async fn bind_ref_runtime(&self, _: apps_control::integrations::Asker<'_>, _: &str, _: &str, _: &str, _: &str) -> anyhow::Result<String> {
            Ok("usr_ada@runtime:production".into())
        }
        async fn resolve_as(&self, _: &str, _: &str, _: &str, _: &str, _: &str) -> anyhow::Result<String> {
            Ok(self.0.lock().clone())
        }
    }
    if std::env::var("ROLL_APPS_DOCKER").ok().as_deref() != Some("1") {
        return;
    }
    let docker = |args: &[&str]| {
        let out = std::process::Command::new("docker").args(args).output().unwrap();
        (out.status.success(), String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    // A file into a created container (a tar on stdin, its directory made).
    let put = |container: &str, dir: &str, name: &str, text: &str| {
        let mut tar = tar::Builder::new(Vec::new());
        if let Some((d, _)) = name.rsplit_once('/') {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Directory);
            h.set_mode(0o755);
            h.set_size(0);
            h.set_cksum();
            tar.append_data(&mut h, d, std::io::empty()).unwrap();
        }
        let mut h = tar::Header::new_gnu();
        h.set_size(text.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        tar.append_data(&mut h, name, text.as_bytes()).unwrap();
        let mut child = std::process::Command::new("docker").args(["cp", "-", &format!("{container}:{dir}")]).stdin(std::process::Stdio::piped()).spawn().unwrap();
        std::io::Write::write_all(child.stdin.as_mut().unwrap(), &tar.into_inner().unwrap()).unwrap();
        assert!(child.wait().unwrap().success());
    };
    let key = Arc::new(parking_lot::Mutex::new(String::new()));
    // (Private addresses allowed: the control server is a container here.)
    let Some(w) = docker_world_secrets(None, |c| c.allow_private = true, Arc::new(Ts(key.clone()))).await else { return };
    let (id, _) = deploy_container(&w, "tail").await;
    let net = apps_control::network_name(&w.project, "production");
    let hs = format!("roll-apps-tstest-{}-hs", std::process::id());
    let (cust, web) = (format!("{hs}-cust"), format!("{hs}-web"));
    let cleanup = || {
        for n in [&web, &cust, &hs] {
            let _ = std::process::Command::new("docker").args(["rm", "-fv", n]).output();
        }
    };
    // Headscale: a DERP map it requires (its own relay; the nodes reach each other directly).
    let cfg = format!("server_url: http://{hs}:8080\nlisten_addr: 0.0.0.0:8080\nmetrics_listen_addr: 127.0.0.1:9090\ngrpc_listen_addr: 127.0.0.1:50443\nnoise:\n  private_key_path: /var/lib/headscale/noise_private.key\nprefixes:\n  v4: 100.64.0.0/10\n  allocation: sequential\nderp:\n  server:\n    enabled: true\n    region_id: 999\n    region_code: hs\n    region_name: hs\n    stun_listen_addr: 0.0.0.0:3478\n    private_key_path: /var/lib/headscale/derp_server_private.key\n    automatically_add_embedded_derp_region: false\n  urls: []\n  paths: [/etc/headscale/derp.yaml]\n  auto_update_enabled: false\ndatabase:\n  type: sqlite\n  sqlite:\n    path: /var/lib/headscale/db.sqlite\ndns:\n  magic_dns: false\n  override_local_dns: false\n  nameservers:\n    global: []\nunix_socket: /var/run/headscale/headscale.sock\nunix_socket_permission: \"0770\"\n");
    let derp = format!("regions:\n  999:\n    regionid: 999\n    regioncode: hs\n    regionname: hs\n    nodes:\n      - name: 999a\n        regionid: 999\n        hostname: {hs}\n        stunport: 3478\n        derpport: 8080\n");
    assert!(docker(&["create", "--name", &hs, "--network", &net, HEADSCALE, "serve"]).0);
    put(&hs, "/etc", "headscale/config.yaml", &cfg);
    put(&hs, "/etc/headscale", "derp.yaml", &derp);
    assert!(docker(&["start", &hs]).0);
    let mut users = String::new();
    for _ in 0..50 {
        if docker(&["exec", &hs, "headscale", "users", "create", "acme"]).0 {
            users = docker(&["exec", &hs, "headscale", "users", "list", "-o", "json"]).1;
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let uid = serde_json::from_str::<Value>(&users).ok().and_then(|u| u[0]["id"].as_u64()).unwrap_or_else(|| {
        cleanup();
        panic!("no headscale user: {users}")
    });
    let pre = docker(&["exec", &hs, "headscale", "preauthkeys", "create", "-u", &uid.to_string(), "--reusable", "--ephemeral", "-e", "1h"]).1;
    *key.lock() = pre.lines().last().unwrap_or_default().trim().to_string();
    // The customer's node, its web server on its localhost (answered at its tailnet address).
    let login = format!("--login-server=http://{hs}:8080");
    assert!(docker(&["run", "-d", "--name", &cust, "--network", &net, "-e", &format!("TS_AUTHKEY={}", key.lock()), "-e", &format!("TS_EXTRA_ARGS={login}"), "-e", "TS_USERSPACE=true", "-e", "TS_STATE_DIR=/tmp/ts", "-e", "TS_HOSTNAME=customer", TAILSCALE]).0);
    assert!(docker(&["run", "-d", "--name", &web, "--network", &format!("container:{cust}"), "busybox:1.37", "sh", "-c", "mkdir /www; echo tailnet-hello > /www/index.html; exec httpd -f -p 127.0.0.1:8080 -h /www"]).0);
    let mut cust_ip = String::new();
    for _ in 0..60 {
        cust_ip = docker(&["exec", &cust, "tailscale", "ip", "-4"]).1;
        if !cust_ip.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    let url = format!("/v1/apps/services/{id}/environments/production/private-network");
    let body = json!({"kind": "tailscale", "secret": "roll://production/TS", "login_server": format!("http://{hs}:8080"), "routes": [{"name": "api.acme.corp", "target": format!("{cust_ip}:8080")}]});
    let (st, v) = call(&w.api, "PUT", &url, Some(body), "application/json", None).await;
    let mut got = String::new();
    for _ in 0..60 {
        let out = std::process::Command::new("docker").args(["run", "--rm", "--network", &net, "busybox:1.37", "wget", "-qO-", "-T", "3", "http://api.acme.corp:8080/"]).output().unwrap();
        got = format!("{}{}", String::from_utf8_lossy(&out.stdout).trim(), String::from_utf8_lossy(&out.stderr).trim());
        if got == "tailnet-hello" || st != StatusCode::OK {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    let peer = format!("roll-apps-peer-{}-production", id.trim_start_matches("svc_"));
    let caps = docker(&["inspect", "-f", "{{.HostConfig.CapAdd}} {{.HostConfig.CapDrop}}", &peer]).1;
    let env_vars = docker(&["inspect", "-f", "{{json .Config.Env}}", &peer]).1;
    call(&w.api, "DELETE", &url, None, "application/json", None).await;
    cleanup();
    delete_for_good(&w.api, &id).await;
    assert_eq!((st, v["status"].as_str()), (StatusCode::OK, Some("running")), "{v}");
    assert_eq!(got, "tailnet-hello", "through the tailnet");
    assert!(!caps.contains("NET_ADMIN") && caps.contains("ALL"), "no capability at all: {caps}");
    assert!(env_vars.contains("--shields-up"), "the tailnet can't connect in: {env_vars}");
}

/// A sandbox on real Docker: a command's output and exit code, one killed in the container at
/// its timeout (not left running), a file in and out, and its own network gone with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sandbox_runs_commands_and_files_on_docker() {
    let Some(w) = docker_world().await else { return };
    let (id, _) = deploy_container(&w, "sbx").await;
    let base = format!("/v1/apps/services/{id}/environments/production/sandboxes");
    let (st, sb) = call(&w.api, "POST", &base, Some(json!({"ttl_s": 300})), "application/json", None).await;
    assert_eq!(st, StatusCode::CREATED, "{sb}");
    let sid = sb["id"].as_str().unwrap().to_string();
    let exec = |command: &str, timeout: u64| {
        let (api, path, command) = (w.api.clone(), format!("{base}/{sid}/exec"), command.to_string());
        async move { call(&api, "POST", &path, Some(json!({"command": command, "timeout_s": timeout})), "application/json", None).await.1 }
    };
    let out = exec("echo hi; echo err >&2; exit 4", 30).await;
    assert_eq!((out["stdout"].as_str(), out["stderr"].as_str(), out["exit_code"].as_i64()), (Some("hi\n"), Some("err\n"), Some(4)), "{out}");
    let began = std::time::Instant::now();
    let out = exec("sleep 299", 1).await;
    assert_eq!((out["timed_out"].as_bool(), out["exit_code"].as_i64()), (Some(true), None), "{out}");
    assert!(began.elapsed() < Duration::from_secs(8), "{:?}", began.elapsed());
    assert_eq!(exec("ps | grep -c '[s]leep 299'", 30).await["stdout"].as_str().map(str::trim), Some("0"), "killed in the container, with its shell");
    let file = format!("{base}/{sid}/files?path=%2Ftmp%2Fin%2Fdata.txt");
    assert_eq!(call(&w.api, "PUT", &file, None, "application/octet-stream", Some(b"from here".to_vec())).await.0, StatusCode::OK);
    assert_eq!(exec("cat /tmp/in/data.txt", 30).await["stdout"], "from here");
    let got = w.api.clone().oneshot(Request::get(&file).body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(got.into_body().collect().await.unwrap().to_bytes(), "from here");
    // Its own network, gone with it.
    let name = format!("roll-apps-{}-production-sbx-{}", id.trim_start_matches("svc_"), sid.trim_start_matches("sbx_"));
    let inspect = |what: &str| std::process::Command::new("docker").args([what, "inspect", &format!("{name}{}", if what == "network" { "-n" } else { "" })]).output().unwrap().status.success();
    assert!(inspect("network") && inspect("container"));
    assert_eq!(call(&w.api, "DELETE", &format!("{base}/{sid}"), None, "application/json", None).await.0, StatusCode::NO_CONTENT);
    assert!(!inspect("network") && !inspect("container"));
    delete_for_good(&w.api, &id).await;
}

/// A data copy on real Docker: two Postgres servers on this host's loopback (as roll's own proxy
/// is), the old one's rows copied into the linked one by the official image's tools (the pinned
/// image) on the service's network, each table's rows and the totals in the job's log. It
/// restores as a role of the copy's own, no superuser: the source's extensions (one that isn't
/// trusted, one in a schema of its own) are made first by the product, and what the copy made
/// is left to a role that is no superuser. A second copy finds the target with tables and
/// changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_data_copy_moves_rows_between_two_postgres_servers_on_docker() {
    let Some(w) = docker_world_with(None, |c| c.allow_private = true).await else { return };
    let docker = |args: &[&str]| {
        let o = std::process::Command::new("docker").args(args).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    // Removed by their exact names, a failing run's too.
    struct Gone([String; 2]);
    impl Drop for Gone {
        fn drop(&mut self) {
            for name in &self.0 {
                let _ = std::process::Command::new("docker").args(["rm", "-f", "-v", name]).output();
            }
        }
    }
    let tag = w.project.trim_start_matches("prj_").to_lowercase();
    let servers = Gone([format!("roll-apps-test-copy-src-{tag}"), format!("roll-apps-test-copy-dst-{tag}")]);
    let mut urls = Vec::new();
    for name in &servers.0 {
        assert!(docker(&["run", "-d", "--name", name, "--memory", "512m", "-p", "127.0.0.1::5432", "-e", "POSTGRES_PASSWORD=copy-pw", "postgres:18-alpine"]).0, "{name} didn't start");
        let port = docker(&["port", name, "5432/tcp"]).1.rsplit(':').next().unwrap().to_string();
        urls.push(format!("postgres://postgres:copy-pw@127.0.0.1:{port}/postgres"));
    }
    for name in &servers.0 {
        // Over TCP: the image's first start answers on its socket alone while it sets up.
        let ready = || docker(&["exec", name, "pg_isready", "-q", "-h", "127.0.0.1", "-U", "postgres"]).0;
        let began = Instant::now();
        while !ready() {
            assert!(began.elapsed() < Duration::from_secs(90), "{name} never came up");
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
    let sql = "create extension pgcrypto; create extension pg_stat_statements; create schema ext; create extension citext schema ext; \
               create function whoami() returns text language sql security definer as $f$ select current_user::text $f$; \
               create table mail (address ext.citext primary key, digest text default encode(digest('x', 'sha256'), 'hex')); insert into mail values ('A@roll.test'); \
               create table users (id int primary key, name text); insert into users select g, 'user ' || g from generate_series(1, 300) g; create schema shop; create table shop.orders (id serial primary key, user_id int references users (id)); insert into shop.orders (user_id) select (g % 300) + 1 from generate_series(1, 1200) g";
    assert!(docker(&["exec", &servers.0[0], "psql", "-U", "postgres", "-q", "-v", "ON_ERROR_STOP=1", "-c", sql]).0);
    *COPIED_DB.lock().unwrap() = Some(urls[1].clone());
    *COPIED_SERVER.lock().unwrap() = Some(servers.0[1].clone());

    let (id, _) = deploy_container(&w, "copy").await;
    let env = format!("/v1/apps/services/{id}/environments/production");
    assert_eq!(call(&w.api, "PUT", &format!("/v1/apps/services/{id}/links/postgres/copied"), Some(json!({})), "application/json", None).await.0, StatusCode::OK);
    assert_eq!(call(&w.api, "PATCH", &format!("{env}/variables"), Some(json!({"set": {"OLD_DATABASE_URL": urls[0]}, "seal": ["OLD_DATABASE_URL"]})), "application/json", None).await.0, StatusCode::OK);
    let copy = || async {
        let (st, job) = call(&w.api, "POST", &format!("{env}/data/copy"), Some(json!({"from_var": "OLD_DATABASE_URL"})), "application/json", None).await;
        assert_eq!(st, StatusCode::ACCEPTED, "{job}");
        let job = job["id"].as_str().unwrap().to_string();
        let began = Instant::now();
        loop {
            let (_, j) = call(&w.api, "GET", &format!("{env}/jobs/{job}"), None, "application/json", None).await;
            if j["status"] != "running" {
                let (_, log) = call(&w.api, "GET", &format!("{env}/jobs/{job}/logs"), None, "application/json", None).await;
                return (j, log.as_array().unwrap().iter().map(|l| l["text"].as_str().unwrap_or_default().to_string()).collect::<Vec<_>>().join("\n"));
            }
            assert!(began.elapsed() < Duration::from_secs(240), "the copy never ended");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    let (job, log) = copy().await;
    assert_eq!((job["status"].as_str(), job["exit_code"].as_i64()), (Some("succeeded"), Some(0)), "{job}\n{log}");
    assert!(log.contains("public.users: 300 rows") && log.contains("shop.orders: 1200 rows") && log.contains("copied 3 tables, 1501 rows in "), "{log}");
    assert!(log.contains("the source's extensions, made first: citext, pg_stat_statements, pgcrypto"), "{log}");
    assert!(!log.contains("copy-pw") && !log.contains("copy-role-pw"), "no password in the log: {log}");
    let counts = docker(&["exec", &servers.0[1], "psql", "-U", "postgres", "-At", "-c", "select (select count(*) from users), (select count(*) from shop.orders), (select count(*) from mail where address operator(ext.=) 'a@ROLL.test'::ext.citext)"]).1;
    assert_eq!(counts, "300|1200|1", "the rows are in the linked database, a column of an extension's type too");
    // What the copy made is a role's that is no superuser (a function that runs as its owner
    // too), the extensions are the superuser's own, and the copy's role is gone.
    let owners = copied_sql(&format!(
        "select (select bool_and(r.rolname = '{COPY_OWNER}' and not r.rolsuper) from pg_class c join pg_roles r on r.oid = c.relowner where c.relname in ('users', 'orders', 'mail')), \
                (select r.rolname from pg_proc p join pg_roles r on r.oid = p.proowner where p.proname = 'whoami' and p.prosecdef), \
                (select string_agg(extname, ',' order by extname) from pg_extension where extname <> 'plpgsql'), \
                (select count(*) from pg_roles where rolname = '{COPY_ROLE}')"
    ))
    .unwrap();
    assert_eq!(owners, format!("t|{COPY_OWNER}|citext,pg_stat_statements,pgcrypto|0"));
    // Again: it has tables now.
    let (job, log) = copy().await;
    assert_eq!((job["status"].as_str(), job["exit_code"].as_i64()), (Some("failed"), Some(64)), "{job}\n{log}");
    assert!(log.contains("refused: postgres copied isn't empty (it has 3 tables"), "{log}");
    assert_eq!(copied_sql(&format!("select count(*) from pg_roles where rolname = '{COPY_ROLE}'")).unwrap(), "0", "a refused copy's role is gone too");
    *COPIED_DB.lock().unwrap() = None;
    *COPIED_SERVER.lock().unwrap() = None;
    delete_for_good(&w.api, &id).await;
}

/// A Redis copy on real Docker: two `redis:7` servers on this host's loopback (as roll Redis is),
/// every key of the old one (with its time to live, a large value, a name that isn't text)
/// restored into the linked one by the copy's tool in the pinned image, on the service's network.
/// Again it finds keys there and changes nothing; with into_existing it keeps the target's own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_data_copy_moves_keys_between_two_redis_servers_on_docker() {
    let Some(w) = docker_world_with(None, |c| c.allow_private = true).await else { return };
    let docker = |args: &[&str]| {
        let o = std::process::Command::new("docker").args(args).output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    // Removed by their exact names, a failing run's too.
    struct Gone([String; 2]);
    impl Drop for Gone {
        fn drop(&mut self) {
            for name in &self.0 {
                let _ = std::process::Command::new("docker").args(["rm", "-f", "-v", name]).output();
            }
        }
    }
    let tag = w.project.trim_start_matches("prj_").to_lowercase();
    let servers = Gone([format!("roll-apps-test-rcopy-src-{tag}"), format!("roll-apps-test-rcopy-dst-{tag}")]);
    let mut urls = Vec::new();
    for name in &servers.0 {
        assert!(docker(&["run", "-d", "--name", name, "--memory", "256m", "-p", "127.0.0.1::6379", "redis:7-alpine", "redis-server", "--requirepass", "copy-pw", "--save", ""]).0, "{name} didn't start");
        let port = docker(&["port", name, "6379/tcp"]).1.rsplit(':').next().unwrap().to_string();
        urls.push(format!("redis://default:copy-pw@127.0.0.1:{port}"));
    }
    let cli = |server: &str, args: &[&str]| docker(&[&["exec", "-e", "REDISCLI_AUTH=copy-pw", server, "redis-cli", "--no-raw"][..], args].concat());
    for name in &servers.0 {
        let began = Instant::now();
        while cli(name, &["PING"]).1 != "PONG" {
            assert!(began.elapsed() < Duration::from_secs(60), "{name} never came up");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
    let src = &servers.0[0];
    let seed = "for i = 1, 1500 do redis.call('SET', 'k:' .. i, string.rep('x', 100)) end \
                redis.call('SET', 'ttl', 'soon', 'PX', 600000) redis.call('HSET', 'h', 'a', '1', 'b', '2') \
                redis.call('RPUSH', 'queue:default', 'j1', 'j2', 'j3') redis.call('ZADD', 'retry', 1, 'x') \
                redis.call('SET', 'big', string.rep('y', 2097152)) redis.call('SET', 'line\\nbreak', '\\0\\1\\2') return 1";
    assert_eq!(cli(src, &["EVAL", seed, "0"]), (true, "(integer) 1".to_string()));
    *COPIED_REDIS.lock().unwrap() = Some(urls[1].clone());

    let (id, _) = deploy_container(&w, "rcopy").await;
    let env = format!("/v1/apps/services/{id}/environments/production");
    assert_eq!(call(&w.api, "PUT", &format!("/v1/apps/services/{id}/links/redis/copied"), Some(json!({})), "application/json", None).await.0, StatusCode::OK);
    assert_eq!(call(&w.api, "PATCH", &format!("{env}/variables"), Some(json!({"set": {"OLD_REDIS_URL": urls[0]}, "seal": ["OLD_REDIS_URL"]})), "application/json", None).await.0, StatusCode::OK);
    let (w, env) = (&w, &env);
    let copy = |into_existing: bool| async move {
        let (st, job) = call(&w.api, "POST", &format!("{env}/data/copy"), Some(json!({"from_var": "OLD_REDIS_URL", "into_existing": into_existing})), "application/json", None).await;
        assert_eq!(st, StatusCode::ACCEPTED, "{job}");
        let job = job["id"].as_str().unwrap().to_string();
        let began = Instant::now();
        loop {
            let (_, j) = call(&w.api, "GET", &format!("{env}/jobs/{job}"), None, "application/json", None).await;
            if j["status"] != "running" {
                let (_, log) = call(&w.api, "GET", &format!("{env}/jobs/{job}/logs"), None, "application/json", None).await;
                return (j, log.as_array().unwrap().iter().map(|l| l["text"].as_str().unwrap_or_default().to_string()).collect::<Vec<_>>().join("\n"));
            }
            assert!(began.elapsed() < Duration::from_secs(240), "the copy never ended");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    let (job, log) = copy(false).await;
    assert_eq!((job["status"].as_str(), job["exit_code"].as_i64()), (Some("succeeded"), Some(0)), "{job}\n{log}");
    assert!(log.contains("the source has 1506 keys") && log.contains("1506 of 1506 keys") && log.contains("copied 1506 keys"), "{log}");
    assert!(!log.contains("copy-pw"), "no password in the log: {log}");
    let dst = &servers.0[1];
    assert_eq!(cli(dst, &["DBSIZE"]).1, "(integer) 1506");
    let ttl: i64 = cli(dst, &["PTTL", "ttl"]).1.trim_start_matches("(integer) ").parse().unwrap();
    assert!((1..=600_000).contains(&ttl), "its time to live came with it: {ttl}");
    assert_eq!((cli(dst, &["PTTL", "k:7"]).1, cli(dst, &["HGET", "h", "b"]).1, cli(dst, &["LLEN", "queue:default"]).1, cli(dst, &["STRLEN", "big"]).1), ("(integer) -1".into(), "\"2\"".into(), "(integer) 3".into(), "(integer) 2097152".into()));
    assert_eq!(cli(dst, &["EVAL", "return redis.call('GET', 'line\\nbreak')", "0"]).1, "\"\\x00\\x01\\x02\"", "a name and a value that aren't text");
    // Again: it has keys now.
    let (job, log) = copy(false).await;
    assert_eq!((job["status"].as_str(), job["exit_code"].as_i64()), (Some("failed"), Some(64)), "{job}\n{log}");
    assert!(log.contains("refused: redis copied isn't empty (it has 1506 keys)"), "{log}");
    // Into it anyway: what it has is kept as it is.
    cli(dst, &["SET", "k:7", "changed"]);
    cli(dst, &["DEL", "k:8"]);
    let (job, log) = copy(true).await;
    assert_eq!(job["status"], "succeeded", "{job}\n{log}");
    assert!(log.contains("copied 1 keys") && log.contains("kept 1505 keys redis copied already had"), "{log}");
    assert_eq!((cli(dst, &["GET", "k:7"]).1, cli(dst, &["DBSIZE"]).1), ("\"changed\"".into(), "(integer) 1506".into()));
    *COPIED_REDIS.lock().unwrap() = None;
    delete_for_good(&w.api, &id).await;
}

/// An instant rollback on real Docker (Heroku's, Railway's): back to v1 its image runs again, no
/// build; once v2 is pruned past what's kept, a rollback to it says to deploy its revision again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rollback_runs_the_old_image_and_a_pruned_one_is_refused() {
    let Some(w) = docker_world_with(None, |c| {
        c.keep_deployments = 1;
        c.keep_recent = Duration::ZERO;
    })
    .await
    else {
        return;
    };
    let (id, host) = deploy_container(&w, "rb").await;
    let base = format!("/v1/apps/services/{id}/environments/production");
    let body = |public: axum::Router, host: String| async move {
        let resp = public.oneshot(Request::get("/").header("host", host).body(Body::empty()).unwrap()).await.unwrap();
        String::from_utf8_lossy(&resp.into_body().collect().await.unwrap().to_bytes()).into_owned()
    };
    let settle = |dep: String| {
        let api = w.api.clone();
        let base = base.clone();
        async move {
            for _ in 0..1200 {
                let (_, x) = call(&api, "GET", &format!("{base}/deploys/{dep}"), None, "application/json", None).await;
                if x["status"] == "active" {
                    return x;
                }
                assert!(!["failed", "canceled"].contains(&x["status"].as_str().unwrap_or("")), "{x}");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            panic!("{dep} never went live");
        }
    };
    let (_, env) = call(&w.api, "GET", &base, None, "application/json", None).await;
    let v1 = env["active"]["id"].as_str().unwrap().to_string();
    let (_, d1) = call(&w.api, "GET", &format!("{base}/deploys/{v1}"), None, "application/json", None).await;
    assert!(body(w.public.clone(), host.clone()).await.contains("cold"));
    // v2: another tree, built.
    let tree = tempfile::tempdir().unwrap();
    std::fs::write(tree.path().join("index.html"), "<h1>two</h1>").unwrap();
    let mut bundle = Vec::new();
    roll_fetch::pack(&mut bundle, &Default::default(), Some(tree.path()), roll_fetch::Limits::default()).unwrap();
    let (_, d) = call(&w.api, "POST", &format!("{base}/deploys"), None, "application/gzip", Some(bundle)).await;
    let v2 = d["id"].as_str().unwrap().to_string();
    settle(v2.clone()).await;
    let mut seen = String::new();
    for _ in 0..50 {
        seen = body(w.public.clone(), host.clone()).await;
        if seen.contains("two") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(seen.contains("two"), "{seen}");
    // Back to v1: its image, no build.
    let (st, r) = call(&w.api, "POST", &format!("{base}/deploys/{v1}/rollback"), Some(json!({})), "application/json", None).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{r}");
    let r = settle(r["id"].as_str().unwrap().to_string()).await;
    assert_eq!((&r["image"], &r["trigger"]), (&d1["image"], &json!("rollback")), "{r}");
    for _ in 0..50 {
        seen = body(w.public.clone(), host.clone()).await;
        if seen.contains("cold") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(seen.contains("cold"), "v1 answers again: {seen}");
    // Pruned past what's kept: v2's image is gone, and a rollback to it says what to do.
    w.apps.prune().await;
    let (st, v) = call(&w.api, "POST", &format!("{base}/deploys/{v2}/rollback"), Some(json!({})), "application/json", None).await;
    assert!(st == StatusCode::CONFLICT && v.to_string().contains("deploy its revision again"), "{st} {v}");
    assert_eq!(delete_for_good(&w.api, &id).await.0, StatusCode::NO_CONTENT);
}

/// A deploy under steady traffic answers every request (zero downtime, as Railway's and Render's
/// deploys promise): the new instance takes requests only once its health check passes, and the
/// old one finishes what it has before it goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_deploy_under_traffic_answers_every_request() {
    let Some(w) = docker_world().await else { return };
    let (id, host) = deploy_container(&w, "steady").await;
    assert_eq!(get(&w.public, &host).await.0, StatusCode::OK);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (public, h, s) = (w.public.clone(), host.clone(), stop.clone());
    let traffic = tokio::spawn(async move {
        let mut seen = Vec::new();
        while !s.load(std::sync::atomic::Ordering::SeqCst) {
            seen.push(get(&public, &h).await.0);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        seen
    });
    let base = format!("/v1/apps/services/{id}/environments/production");
    let old: Vec<String> = w.apps.live(&id, "production").instances().iter().map(|i| i.name.clone()).collect();
    let (st, d) = call(&w.api, "POST", &format!("{base}/redeploy"), Some(json!({})), "application/json", None).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    let dep = d["id"].as_str().unwrap().to_string();
    for _ in 0..1200 {
        let (_, x) = call(&w.api, "GET", &format!("{base}/deploys/{dep}"), None, "application/json", None).await;
        if x["status"] == "active" {
            break;
        }
        assert!(!["failed", "canceled"].contains(&x["status"].as_str().unwrap_or("")), "{x}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // Past the switch until the old instance has drained and gone.
    for _ in 0..300 {
        let mut up = String::new();
        for name in &old {
            up += &apps_control::runtime::docker::docker(&["ps", "-q", "--filter", &format!("name=^{name}$")]).await.unwrap_or_default();
        }
        if up.trim().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    let seen = traffic.await.unwrap();
    let bad: Vec<&StatusCode> = seen.iter().filter(|s| **s != StatusCode::OK).collect();
    assert!(seen.len() >= 20 && bad.is_empty(), "{} requests through the deploy, {} not answered 200: {bad:?}", seen.len(), bad.len());
    assert_eq!(delete_for_good(&w.api, &id).await.0, StatusCode::NO_CONTENT);
}

/// Another service of the project reaches a sleeping one by name: stopped, the waker in its
/// sandbox takes the call and hands it to the app once it's up; frozen, it's thawed. A public
/// request still wakes it afterwards (the waker lets go of the port first). A closed
/// environment's too.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_private_caller_wakes_a_sleeping_service() {
    use apps_control::runtime::docker::docker;
    let Some(w) = docker_world_netns(Some(true)).await else { return };
    let (id, host) = deploy_container(&w, "inner").await;
    let (_, svc) = call(&w.api, "GET", &format!("/v1/apps/services/{id}"), None, "application/json", None).await;
    let port = svc["run"]["port"].as_u64().unwrap_or(8080);
    let net = apps_control::network_name(&w.project, "production");
    // A caller on the project's network, as another service is.
    let caller = format!("roll-apps-test-caller-{}", &id[4..]);
    docker(&["run", "-d", "--name", &caller, "--network", &net, "busybox:1.37", "sleep", "600"]).await.unwrap();
    let url = format!("http://inner:{port}/");
    let fetch = || async {
        let t = Instant::now();
        let body = docker(&["exec", &caller, "wget", "-q", "-O-", "-T", "30", &url]).await;
        (body, t.elapsed())
    };
    let live = w.apps.live(&id, "production");
    let state = || async { call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None, "application/json", None).await.1["state"].as_str().unwrap_or("").to_string() };
    // The answer reaches the caller a moment before the environment's state says running.
    let running = || async {
        for _ in 0..50 {
            if state().await == "running" {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        false
    };
    // Awake: the baseline (an exec and a request).
    assert_eq!(get(&w.public, &host).await.0, StatusCode::OK);
    let (body, awake) = fetch().await;
    assert!(body.as_deref().is_ok_and(|b| b.contains("<h1>cold</h1>")), "{body:?}");
    // Stopped.
    live.sleep().await;
    assert_eq!(state().await, "stopped");
    let wakers = docker(&["ps", "-q", "--filter", &format!("label=sh.roll.apps={id}"), "--filter", "label=sh.roll.apps.role=wake"]).await.unwrap();
    assert!(!wakers.is_empty(), "asleep, the waker listens");
    let (body, stopped) = fetch().await;
    assert!(body.as_deref().is_ok_and(|b| b.contains("<h1>cold</h1>")), "the first caller gets the app: {body:?}");
    assert!(running().await, "running again");
    // Frozen.
    live.backdate(Duration::from_secs(31));
    live.tick().await;
    assert_eq!(state().await, "suspended");
    let (body, frozen) = fetch().await;
    assert!(body.is_ok(), "{body:?}");
    let mut now = String::new();
    for _ in 0..100 {
        now = state().await;
        if now == "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(now, "running", "{}", call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None, "application/json", None).await.1);
    // Asleep again, a public request starts it: the waker gives up the port in time.
    live.sleep().await;
    let (st, public) = get(&w.public, &host).await;
    if st != StatusCode::OK {
        let (_, l) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/logs?tail=40"), None, "application/json", None).await;
        for x in l.as_array().into_iter().flatten() {
            eprintln!("LOG {} {}", x["stream"], x["text"]);
        }
        let _ = docker(&["rm", "-fv", &caller]).await;
    }
    assert_eq!(st, StatusCode::OK);
    eprintln!(
        "MEASURED a private caller (docker exec + wget) at a service that's awake {} ms, stopped {} ms, frozen {} ms; a public cold start with the waker armed {} ms",
        awake.as_millis(),
        stopped.as_millis(),
        frozen.as_millis(),
        public.as_millis()
    );
    let _ = docker(&["rm", "-fv", &caller]).await;
    // From inside its network, as roll previews' screenshots reach it: asleep, woken, held.
    live.sleep().await;
    let r = w.apps.reachable(&id, "production").await.unwrap().expect("a container to join");
    let inside = docker(&["run", "--rm", "--network", &format!("container:{}", r.container), "--cap-drop", "ALL", "--read-only", "busybox:1.37", "wget", "-q", "-O-", &format!("http://127.0.0.1:{}/", r.port)]).await;
    assert!(inside.as_deref().is_ok_and(|b| b.contains("<h1>cold</h1>")), "{inside:?}");
    drop(r);
    assert_eq!(delete_for_good(&w.api, &id).await.0, StatusCode::NO_CONTENT);
    let _ = docker(&["network", "rm", &net]).await;
    let left = docker(&["ps", "-aq", "--filter", &format!("label=sh.roll.apps={id}")]).await.unwrap();
    assert!(left.is_empty(), "the instance, its sandbox and its waker are gone: {left}");
    // A closed environment (egress `roll`) keeps its network sandbox: asleep, another service on
    // its network reaches it by name and the waker hands the call to the app, at the sandbox's
    // address; a public request wakes it too.
    {
        let (id, host) = deploy_container(&w, "shut").await;
        let env = format!("/v1/apps/services/{id}/environments/production");
        assert_eq!(call(&w.api, "PUT", &env, Some(json!({"egress": {"mode": "roll"}})), "application/json", None).await.0, StatusCode::OK);
        let (_, r) = call(&w.api, "POST", &format!("{env}/redeploy"), Some(json!({})), "application/json", None).await;
        let dep = r["id"].as_str().unwrap_or_else(|| panic!("{r}")).to_string();
        for _ in 0..1200 {
            let (_, x) = call(&w.api, "GET", &format!("{env}/deploys/{dep}"), None, "application/json", None).await;
            if x["status"] == "active" {
                break;
            }
            assert!(!["failed", "canceled"].contains(&x["status"].as_str().unwrap_or("")), "{x}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let (_, svc) = call(&w.api, "GET", &format!("/v1/apps/services/{id}"), None, "application/json", None).await;
        let port = svc["run"]["port"].as_u64().unwrap_or(8080);
        let net = apps_control::closed_network_name(&w.project, "production");
        assert_eq!(get(&w.public, &host).await.0, StatusCode::OK, "served at its sandbox's address");
        let live = w.apps.live(&id, "production");
        live.sleep().await;
        let caller = format!("roll-apps-test-caller-{}", &id[4..]);
        docker(&["run", "-d", "--name", &caller, "--network", &net, "busybox:1.37", "sleep", "600"]).await.unwrap();
        let body = docker(&["exec", &caller, "wget", "-q", "-O-", "-T", "30", &format!("http://shut:{port}/")]).await;
        let _ = docker(&["rm", "-fv", &caller]).await;
        assert!(body.as_deref().is_ok_and(|b| b.contains("<h1>cold</h1>")), "the waker took the call: {body:?}");
        live.sleep().await;
        assert_eq!(get(&w.public, &host).await.0, StatusCode::OK, "a public request wakes it too");
        delete_for_good(&w.api, &id).await;
        let _ = docker(&["network", "rm", &net]).await;
    }
    w.apps.shutdown().await;
}

/// A TCP service and a tunnel on real Docker: a busybox echo server, asleep each time, answers
/// a raw connection to its own port and a tunnel's bytes. A tunnel to another port of an app (a
/// debugger's, `roll apps proxy --port`) is reached inside the instance's own network namespace
/// by a relay, whatever the app publishes. A UDP service (its port published over UDP from the
/// sandbox), asleep, answers a datagram to its environment's port.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tcp_service_and_a_tunnel_reach_a_sleeping_port() {
    use futures::{SinkExt, StreamExt};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_tungstenite::tungstenite::Message;
    let free = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let Some(w) = docker_world_with(None, |c| c.udp_ports = Some((free, free))).await else { return };
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "echo", "source": {"kind": "image", "image": "busybox:1.37"}, "run": {"port": 9000, "tcp": true, "start": "nc -lk -p 9000 -e cat", "memory_mb": 256, "cpu": 0.25} })), "application/json", None).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production");
    // The loop gives its environment a port and listens there.
    tokio::spawn(w.apps.clone().serve_tcp_ports("127.0.0.1".parse().unwrap()));
    for _ in 0..1200 {
        let (_, e) = call(&w.api, "GET", &base, None, "application/json", None).await;
        if e["active"].is_object() && e["tcp"].is_string() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let (_, e) = call(&w.api, "GET", &base, None, "application/json", None).await;
    let addr = e["tcp"].as_str().unwrap_or_else(|| panic!("{e}")).to_string();
    let live = w.apps.live(&id, "production");
    // Its own port, from asleep.
    live.sleep().await;
    let mut conn = None;
    for _ in 0..100 {
        if let Ok(c) = tokio::net::TcpStream::connect(addr.as_str()).await {
            conn = Some(c);
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let mut conn = conn.expect("its port listens");
    let began = Instant::now();
    conn.write_all(b"over tcp\n").await.unwrap();
    let mut buf = [0u8; 9];
    tokio::time::timeout(Duration::from_secs(30), conn.read_exact(&mut buf)).await.expect("an echo").unwrap();
    assert_eq!(&buf, b"over tcp\n");
    let tcp_cold = began.elapsed();
    drop(conn);
    // A tunnel, from asleep.
    tokio::time::sleep(Duration::from_millis(200)).await;
    live.sleep().await;
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = l.local_addr().unwrap();
    tokio::spawn(axum::serve(l, w.api.clone()).into_future());
    let began = Instant::now();
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{at}{base}/tunnel")).await.unwrap();
    ws.send(Message::Binary(b"tunnelled\n".to_vec().into())).await.unwrap();
    let mut got = Vec::new();
    while got.len() < 10 {
        match tokio::time::timeout(Duration::from_secs(30), ws.next()).await.expect("an echo") {
            Some(Ok(Message::Binary(b))) => got.extend_from_slice(&b),
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(&got, b"tunnelled\n");
    eprintln!("MEASURED a TCP service from asleep: {} ms to its echo; a tunnel from asleep: {} ms", tcp_cold.as_millis(), began.elapsed().as_millis());
    let _ = ws.close(None).await;
    assert_eq!(delete_for_good(&w.api, &id).await.0, StatusCode::NO_CONTENT);
    // Another port of an app, through a tunnel (the app's own port stands in for a debugger's:
    // busybox's httpd answers only one).
    {
        let (id, _) = deploy_container(&w, "dial").await;
        let port = w.apps.live(&id, "production").template().and_then(|t| t.run.port).unwrap_or(8080);
        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{at}/v1/apps/services/{id}/environments/production/tunnel?port={port}")).await.unwrap();
        ws.send(Message::Binary(b"GET / HTTP/1.0\r\n\r\n".to_vec().into())).await.unwrap();
        let mut got = Vec::new();
        while let Ok(Some(Ok(m))) = tokio::time::timeout(Duration::from_secs(10), ws.next()).await {
            match m {
                Message::Binary(b) if b.is_empty() => break,
                Message::Binary(b) => got.extend_from_slice(&b),
                _ => break,
            }
        }
        let text = String::from_utf8_lossy(&got).to_string();
        delete_for_good(&w.api, &id).await;
        assert!(text.contains("200") && text.contains("cold"), "through the relay in its namespace: {text}");
    }
    {
        // socat answers each datagram with "pong", then the datagram back (two datagrams).
        let run = json!({"port": 9000, "udp": true, "start": "socat UDP4-RECVFROM:9000,fork SYSTEM:'printf pong; cat'", "memory_mb": 256, "cpu": 0.25});
        let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "dns", "source": {"kind": "image", "image": apps_control::runtime::links::IMAGE}, "run": run })), "application/json", None).await;
        assert_eq!(st, StatusCode::CREATED, "{svc}");
        let id = svc["id"].as_str().unwrap().to_string();
        let base = format!("/v1/apps/services/{id}/environments/production");
        tokio::spawn(w.apps.clone().serve_udp_ports("127.0.0.1".parse().unwrap()));
        for _ in 0..1200 {
            let (_, e) = call(&w.api, "GET", &base, None, "application/json", None).await;
            if e["active"].is_object() && e["udp"].is_string() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        w.apps.live(&id, "production").sleep().await;
        let client = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        client.connect(("127.0.0.1", free)).await.unwrap();
        let began = std::time::Instant::now();
        let (mut buf, mut got) = ([0u8; 512], None);
        for _ in 0..200 {
            let _ = client.send(b"ping").await;
            if let Ok(Ok(n)) = tokio::time::timeout(Duration::from_millis(100), client.recv(&mut buf)).await {
                got = Some(String::from_utf8_lossy(&buf[..n]).into_owned());
                break;
            }
        }
        if got.is_none() {
            let ps = apps_control::runtime::docker::docker(&["ps", "-a", "--filter", &format!("label=sh.roll.apps={id}"), "--format", "{{.Names}} {{.Status}} {{.Ports}}"]).await.unwrap_or_default();
            let (_, log) = call(&w.api, "GET", &format!("{base}/logs"), None, "application/json", None).await;
            let lines: Vec<&str> = log.as_array().into_iter().flatten().filter_map(|l| l["text"].as_str()).collect();
            eprintln!("DEBUG ps:\n{ps}\nDEBUG log:\n{}", lines.join("\n"));
        }
        assert_eq!(got.as_deref(), Some("pong"), "an answer from its port");
        eprintln!("MEASURED a UDP service's first answer from asleep: {} ms", began.elapsed().as_millis());
        assert_eq!(delete_for_good(&w.api, &id).await.0, StatusCode::NO_CONTENT);
    }
    let _ = apps_control::runtime::docker::docker(&["network", "rm", &apps_control::network_name(&w.project, "production")]).await;
    w.apps.shutdown().await;
}

/// `run.cpu_target` on real cgroups: an instance kept busy (a loop beside its server) is over
/// its target, and a second one starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_busy_instance_brings_another_on_its_cpu() {
    let Some(w) = docker_world_with(None, |c| c.live.cpu_window = Duration::from_secs(1)).await else { return };
    let run = json!({"port": 8080, "min_instances": 1, "max_instances": 2, "cpu": 0.25, "memory_mb": 256, "cpu_target": 50, "start": "while :; do :; done & mkdir -p /w && echo busy > /w/index.html && httpd -f -p 8080 -h /w"});
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "busy", "source": {"kind": "image", "image": "busybox:1.37"}, "run": run })), "application/json", None).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/production");
    let running = || async {
        let (_, e) = call(&w.api, "GET", &base, None, "application/json", None).await;
        e["instances"].as_array().map_or(0, |a| a.iter().filter(|i| i["state"] == "running").count())
    };
    let began = Instant::now();
    let mut two = false;
    while began.elapsed() < Duration::from_secs(90) {
        if running().await >= 2 {
            two = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let (_, log) = call(&w.api, "GET", &format!("{base}/logs?tail=50"), None, "application/json", None).await;
    let said = log.as_array().into_iter().flatten().find_map(|l| l["text"].as_str().filter(|t| t.starts_with("scaled out: CPU")).map(str::to_string));
    assert!(two, "a second instance for its CPU: {log}");
    eprintln!("MEASURED CPU scaling on cgroups: a second instance {} s after the service was made ({})", began.elapsed().as_secs(), said.unwrap_or_default());
    assert_eq!(delete_for_good(&w.api, &id).await.0, StatusCode::NO_CONTENT);
    let _ = apps_control::runtime::docker::docker(&["network", "rm", &apps_control::network_name(&w.project, "production")]).await;
    w.apps.shutdown().await;
}

/// rolld starting again (an upgrade, a crash) keeps the container the last process ran: the
/// next visitor gets the same container, not started again (its start time unchanged), and
/// one that was frozen is thawed. The instance's port is its network sandbox's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_restart_keeps_the_running_container() {
    let Some(mut w) = docker_world().await else { return };
    let (id, host) = deploy_container(&w, "kept").await;
    assert_eq!(get(&w.public, &host).await.0, StatusCode::OK);
    let started = |name: String| async move { apps_control::runtime::docker::docker(&["inspect", "-f", "{{.State.StartedAt}}", &name]).await.unwrap() };
    let name = instance_container(&id).await;
    let before = started(name.clone()).await;
    w.restart().await;
    assert_eq!(get(&w.public, &host).await.0, StatusCode::OK);
    assert_eq!(started(name.clone()).await, before, "{name} kept running, not started again");
    let (_, env) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None, "application/json", None).await;
    assert!(env["instances"].as_array().unwrap().iter().any(|i| i["id"] == name.as_str()), "{env}");
    // Frozen when the process goes: still frozen, then thawed by the next visit.
    let live = w.apps.live(&id, "production");
    live.backdate(Duration::from_secs(31));
    live.tick().await;
    let paused = || async { apps_control::runtime::docker::docker(&["inspect", "-f", "{{.State.Paused}}", &name]).await };
    assert_eq!(paused().await.unwrap(), "true");
    w.restart().await;
    let mut env = Value::Null;
    for _ in 0..100 {
        env = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None, "application/json", None).await.1;
        if env["state"] == "suspended" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(env["state"], "suspended", "{env}");
    assert_eq!(get(&w.public, &host).await.0, StatusCode::OK);
    assert_eq!(paused().await.unwrap(), "false");
    assert_eq!(started(name.clone()).await, before, "thawed, not started again");
    assert_eq!(delete_for_good(&w.api, &id).await.0, StatusCode::NO_CONTENT);
    // Its project's network went with its last service there (one a project made per
    // environment would otherwise pile up until Docker has no address pool left).
    let net = apps_control::network_name(&w.project, "production");
    assert!(apps_control::runtime::docker::docker(&["network", "inspect", &net]).await.is_err(), "{net} is left");
}

/// A sidecar shares its instance's network namespace (the app reaches it on localhost), in a
/// sandbox or in the instance's own, again after the instance sleeps and wakes (a joined
/// container keeps a dead namespace unless it's started again), and goes with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sidecar_answers_the_app_on_localhost_across_a_sleep() {
    use apps_control::runtime::docker::docker;
    for netns in [false, true] {
        let Some(w) = docker_world_netns(Some(netns)).await else { return };
        let (id, host) = deploy_container(&w, "with-sidecar").await;
        let sidecar = json!([{"name": "side", "image": "busybox:1.37", "command": "mkdir -p /s && echo \"sidecar $GREETING\" > /s/index.html && exec httpd -f -p 9000 -h /s", "env": {"GREETING": "here"}, "memory_mb": 64}]);
        let (st, v) = call(&w.api, "PATCH", &format!("/v1/apps/services/{id}"), Some(json!({"run": {"sidecars": sidecar}})), "application/json", None).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        let (_, d) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/redeploy"), Some(json!({})), "application/json", None).await;
        let dep = d["id"].as_str().unwrap().to_string();
        for _ in 0..1200 {
            let (_, x) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys/{dep}"), None, "application/json", None).await;
            if x["status"] == "active" {
                break;
            }
            assert!(!["failed", "canceled"].contains(&x["status"].as_str().unwrap_or("")), "netns {netns}: {x}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let reach = || async {
            assert_eq!(get(&w.public, &host).await.0, StatusCode::OK);
            let live = w.apps.live(&id, "production");
            let inst = live.instances().into_iter().find(|i| i.deployment == dep).map(|i| i.name.clone()).expect("the new deployment's instance");
            let mut got = Err(anyhow::anyhow!("never asked"));
            for _ in 0..50 {
                got = docker(&["exec", &inst, "wget", "-q", "-O-", "-T", "2", "http://127.0.0.1:9000/"]).await;
                if got.is_ok() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            assert_eq!(got.as_deref().ok().map(str::trim), Some("sidecar here"), "netns {netns}: {got:?}");
            inst
        };
        let inst = reach().await;
        // Its sidecars; the sandbox's traffic counter is `.of` it too, and stays up with the
        // sandbox while the app sleeps.
        let of = format!("label=sh.roll.apps.of={inst}");
        let running_sidecars = || async { docker(&["ps", "-q", "--filter", &of, "--filter", "label=sh.roll.apps.role=sidecar"]).await.unwrap() };
        assert!(!running_sidecars().await.is_empty(), "netns {netns}: the sidecar runs");
        // Asleep: the sidecar stops with it; woken, it answers again.
        w.apps.live(&id, "production").sleep().await;
        assert!(running_sidecars().await.is_empty(), "netns {netns}: the sidecar sleeps with it");
        reach().await;
        assert_eq!(delete_for_good(&w.api, &id).await.0, StatusCode::NO_CONTENT);
        assert_eq!(docker(&["ps", "-aq", "--filter", &of]).await.unwrap(), "", "netns {netns}: the sidecar and the counter went with it");
    }
}

/// An app bound to loopback in its container (a framework's dev default) fails its deploy at once
/// saying so, read from its sandbox's sockets, not after the whole health timeout.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_app_on_loopback_fails_its_deploy_saying_so() {
    let Some(w) = docker_world().await else { return };
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "loopback", "source": {"kind": "upload"}, "build": {"start": "httpd -f -p 127.0.0.1:$PORT -h /site"}, "run": {"memory_mb": 256, "cpu": 0.5, "health_timeout_s": 60} })), "application/json", None).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let tree = tempfile::tempdir().unwrap();
    std::fs::write(tree.path().join("index.html"), "<h1>hi</h1>").unwrap();
    let mut bundle = Vec::new();
    roll_fetch::pack(&mut bundle, &Default::default(), Some(tree.path()), roll_fetch::Limits::default()).unwrap();
    let (_, d) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/deploys"), None, "application/gzip", Some(bundle)).await;
    let dep = d["id"].as_str().unwrap().to_string();
    let mut x = Value::Null;
    for _ in 0..2400 {
        x = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys/{dep}"), None, "application/json", None).await.1;
        if ["failed", "active"].contains(&x["status"].as_str().unwrap_or("")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(x["status"], "failed", "{x}");
    assert!(x["error"].as_str().unwrap_or("").contains("only, which nothing outside its container reaches"), "{x}");
    let took = x["finished_at"].as_i64().unwrap() - x["steps"].as_array().unwrap().iter().find(|s| s["step"] == "rollout").and_then(|s| s["at"].as_i64()).unwrap();
    assert!(took < 30_000, "not the whole 60 s health timeout: {took} ms");
    assert_eq!(delete_for_good(&w.api, &id).await.0, StatusCode::NO_CONTENT);
}

/// Detected builds, built and run for real: a Deno app, an ASP.NET app, an Elixir release, a
/// Clojure, a Gleam app and a root start.sh, none with a Dockerfile, each deployed from its tree and answering through roll on `$PORT`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deno_dotnet_and_elixir_trees_build_and_answer() {
    let Some(w) = docker_world().await else { return };
    // An app: its name, its files, and what it answers.
    type App<'a> = (&'a str, &'a [(&'a str, &'a str)], &'a str);
    let apps: [App; 3] = [
        (
            "deno-hi",
            &[
                ("deno.json", r#"{"tasks": {"start": "deno run --allow-net --allow-env main.ts"}}"#),
                ("main.ts", r#"Deno.serve({ port: Number(Deno.env.get("PORT")), hostname: "0.0.0.0" }, () => new Response("deno says hi"));"#),
            ],
            "deno says hi",
        ),
        (
            "dotnet-hi",
            &[
                ("Hi.csproj", r#"<Project Sdk="Microsoft.NET.Sdk.Web"><PropertyGroup><TargetFramework>net9.0</TargetFramework><ImplicitUsings>enable</ImplicitUsings></PropertyGroup></Project>"#),
                ("Program.cs", "var app = WebApplication.CreateBuilder(args).Build();\napp.MapGet(\"/\", () => \"dotnet says hi\");\napp.Run();\n"),
            ],
            "dotnet says hi",
        ),
        (
            "elixir-hi",
            &[
                ("mix.exs", "defmodule Hi.MixProject do\n  use Mix.Project\n  def project, do: [app: :hi, version: \"0.1.0\", elixir: \"~> 1.15\", deps: []]\n  def application, do: [mod: {Hi, []}, extra_applications: [:logger]]\nend\n"),
                (
                    "lib/hi.ex",
                    "defmodule Hi do\n  use Application\n  def start(_, _) do\n    port = String.to_integer(System.get_env(\"PORT\") || \"4000\")\n    {:ok, sock} = :gen_tcp.listen(port, [:binary, active: false, reuseaddr: true, ip: {0, 0, 0, 0}])\n    {:ok, spawn(fn -> loop(sock) end)}\n  end\n  defp loop(sock) do\n    {:ok, c} = :gen_tcp.accept(sock)\n    :gen_tcp.recv(c, 0, 1000)\n    :gen_tcp.send(c, \"HTTP/1.1 200 OK\\r\\ncontent-length: 15\\r\\nconnection: close\\r\\n\\r\\nelixir says hi\\n\")\n    :gen_tcp.close(c)\n    loop(sock)\n  end\nend\n",
                ),
            ],
            "elixir says hi",
        ),
    ];
    for (name, files, want) in apps {
        builds_and_answers(&w, name, files, want, json!({})).await;
    }
    // Clojure (Leiningen), Gleam and a root start.sh.
    let clj = "(ns hi.core (:gen-class) (:import [com.sun.net.httpserver HttpServer HttpHandler] [java.net InetSocketAddress]))\n(defn -main [& _]\n  (let [port (Integer/parseInt (or (System/getenv \"PORT\") \"8080\"))\n        s (HttpServer/create (InetSocketAddress. \"0.0.0.0\" port) 0)]\n    (.createContext s \"/\" (reify HttpHandler (handle [_ x] (let [b (.getBytes \"clojure says hi\")] (.sendResponseHeaders x 200 (count b)) (with-open [o (.getResponseBody x)] (.write o b))))))\n    (.start s)))\n";
    builds_and_answers(&w, "clojure-hi", &[("project.clj", "(defproject hi \"0.1.0\" :dependencies [[org.clojure/clojure \"1.12.0\"]] :main hi.core :aot [hi.core])\n"), ("src/hi/core.clj", clj)], "clojure says hi", json!({})).await;
    let erl = "-module(hi_ffi).\n-export([serve/0]).\nserve() ->\n    Port = list_to_integer(os:getenv(\"PORT\", \"8080\")),\n    {ok, L} = gen_tcp:listen(Port, [binary, {active, false}, {reuseaddr, true}, {ip, {0,0,0,0}}]),\n    loop(L).\nloop(L) ->\n    {ok, C} = gen_tcp:accept(L),\n    _ = gen_tcp:recv(C, 0, 1000),\n    gen_tcp:send(C, <<\"HTTP/1.1 200 OK\\r\\ncontent-length: 14\\r\\nconnection: close\\r\\n\\r\\ngleam says hi\\n\">>),\n    gen_tcp:close(C),\n    loop(L).\n";
    builds_and_answers(&w, "gleam-hi", &[("gleam.toml", "name = \"hi\"\nversion = \"1.0.0\"\n"), ("src/hi.gleam", "@external(erlang, \"hi_ffi\", \"serve\")\nfn serve() -> Nil\n\npub fn main() {\n  serve()\n}\n"), ("src/hi_ffi.erl", erl)], "gleam says hi", json!({})).await;
    // A start.sh and the packages it needs (apt).
    builds_and_answers(&w, "shell-hi", &[("start.sh", "#!/bin/bash\nmkdir -p /tmp/s && echo 'a start script says hi' > /tmp/s/index.html\nexec python3 -m http.server \"$PORT\" --bind 0.0.0.0 --directory /tmp/s\n")], "a start script says hi", json!({"packages": ["python3"]})).await;
}

/// An uploaded tree, built as roll detects it, deployed, and asked for `/`: it says `want`.
async fn builds_and_answers(w: &World, name: &str, files: &[(&str, &str)], want: &str, build: Value) {
    builds_and_answers_in(w, name, files, want, build, Value::Null).await
}

/// [`builds_and_answers`] with the environment's settings put first (`env`, unless null).
async fn builds_and_answers_in(w: &World, name: &str, files: &[(&str, &str)], want: &str, build: Value, env: Value) {
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": name, "source": {"kind": "upload"}, "build": build, "run": {"memory_mb": 1024, "cpu": 1.0, "health_timeout_s": 120} })), "application/json", None).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    if !env.is_null() {
        let (st, e) = call(&w.api, "PUT", &format!("/v1/apps/services/{id}/environments/production"), Some(env), "application/json", None).await;
        assert_eq!(st, StatusCode::OK, "{e}");
    }
    let tree = tempfile::tempdir().unwrap();
    for (f, body) in files {
        let at = tree.path().join(f);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(at, body).unwrap();
    }
    let mut bundle = Vec::new();
    roll_fetch::pack(&mut bundle, &Default::default(), Some(tree.path()), roll_fetch::Limits::default()).unwrap();
    let (_, d) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/deploys"), None, "application/gzip", Some(bundle)).await;
    let dep = d["id"].as_str().unwrap().to_string();
    let mut x = Value::Null;
    // A first build pulls its images and packages: minutes, not seconds.
    for _ in 0..6000 {
        x = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys/{dep}"), None, "application/json", None).await.1;
        if ["failed", "active"].contains(&x["status"].as_str().unwrap_or("")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    if x["status"] != "active" {
        let log = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys/{dep}/logs?tail=80"), None, "application/json", None).await.1;
        let lines: Vec<&str> = log.as_array().into_iter().flatten().filter_map(|l| l["text"].as_str()).collect();
        panic!("{name}: {x}\n{}", lines.join("\n"));
    }
    // Its signed provenance names the image Docker built, by its digest.
    let (st, p) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys/{dep}/provenance"), None, "application/json", None).await;
    use base64::Engine;
    let statement: Value = serde_json::from_slice(&base64::engine::general_purpose::STANDARD.decode(p["payload"].as_str().unwrap_or_default()).unwrap_or_default()).unwrap_or_default();
    assert!(st == StatusCode::OK && statement["subject"][0]["digest"]["sha256"].as_str().is_some_and(|d| d.len() == 64), "{name}: {st} {statement}");
    let (_, env) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production"), None, "application/json", None).await;
    let host = env["url"].as_str().unwrap().trim_start_matches("http://").split(':').next().unwrap().to_string();
    let resp = w.public.clone().oneshot(Request::get("/").header("host", host.as_str()).body(Body::empty()).unwrap()).await.unwrap();
    let body = String::from_utf8(resp.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert!(body.contains(want), "{name}: {body}");
    assert_eq!(delete_for_good(&w.api, &id).await.0, StatusCode::NO_CONTENT);
}

/// A real Next 16 app shares its cache through roll (roll's adapter, `next_cache`): a `"use cache"`
/// value made by one instance is what the next one serves after a sleep, and `revalidateTag` on
/// any instance makes it again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_next_apps_cache_outlives_its_instance() {
    // The apps listener, where instances reach the cache: served for real.
    let listener = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let Some(w) = docker_world_with(None, |c| c.otlp_base = Some(format!("http://127.0.0.1:{port}"))).await else { return };
    let app = w.public.clone();
    tokio::spawn(async move { axum::serve(listener, app.into_make_service()).await });
    let (id, host) = deploy_tree_with(&w, "next-cache", &[
        ("package.json", r#"{"name": "n", "version": "1.0.0", "scripts": {"build": "next build", "start": "next start"}, "dependencies": {"next": "16.4.6", "react": "19.3.1", "react-dom": "19.3.1"}}"#),
        ("next.config.mjs", "export default { cacheComponents: true };\n"),
        ("app/layout.js", "export default function Layout({ children }) { return <html><body>{children}</body></html> }\n"),
        ("app/page.js", "export default function Page() { return <p>home</p> }\n"),
        ("app/built/page.js", "export default async function Page() { 'use cache'; return <p id=\"t\">{String(Date.now())}</p> }\n"),
        ("app/stamp/route.js", "import { cacheTag } from 'next/cache';\nasync function stamp() { 'use cache'; cacheTag('stamp'); return String(Date.now()) + '-' + Math.random() }\nexport async function GET() { return new Response(await stamp()) }\n"),
        ("app/revalidate/route.js", "import { revalidateTag } from 'next/cache';\nexport async function POST() { revalidateTag('stamp', { expire: 0 }); return new Response('ok') }\n"),
    ], json!({})).await;
    let fetch = |method: &'static str, path: &'static str| {
        let req = Request::builder().method(method).uri(path).header("host", host.as_str()).body(Body::empty()).unwrap();
        let public = w.public.clone();
        async move {
            let r = public.oneshot(req).await.unwrap();
            let st = r.status();
            (st, String::from_utf8(r.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap())
        }
    };
    // The page the build prerendered is what the first request after the deploy gets (its time
    // the build's, before the request), and from then roll's cache's, for every instance.
    let asked = code_sql::now_ms();
    let stamp = |p: &str| p.split("<p id=\"t\">").nth(1).and_then(|r| r.split('<').next()).and_then(|t| t.parse::<i64>().ok());
    let (st, page) = fetch("GET", "/built").await;
    let built = stamp(&page).unwrap_or_else(|| panic!("{st} {page}"));
    assert!(st == StatusCode::OK && built < asked, "prerendered by the build, not on this request: {built} vs {asked}");
    let (st, first) = fetch("GET", "/stamp").await;
    assert_eq!(st, StatusCode::OK, "{first}");
    assert_eq!(fetch("GET", "/stamp").await.1, first, "cached");
    // Asleep: the next request starts another instance, which serves what the first one made.
    w.apps.live(&id, "production").sleep().await;
    assert_eq!(fetch("GET", "/stamp").await.1, first, "the cache outlived its instance");
    assert_eq!(stamp(&fetch("GET", "/built").await.1), Some(built), "the prerendered page, from roll's cache");
    assert_eq!(fetch("POST", "/revalidate").await.1, "ok");
    // Next marks the tag once the route has answered: read until it's made again.
    let mut again = String::new();
    for _ in 0..40 {
        again = fetch("GET", "/stamp").await.1;
        if again != first {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(again != first && !again.is_empty(), "made again after revalidateTag: {again}");
    assert_eq!(delete_for_good(&w.api, &id).await.0, StatusCode::NO_CONTENT);
    w.apps.shutdown().await;
}

/// A browser check in real Chromium (roll's checker image: Playwright's with the pinned library):
/// its script finds the page's heading past the environment's password, and one that looks for
/// what isn't there fails saying so.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_browser_check_runs_in_chromium() {
    let listener = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let Some(w) = docker_world_with(None, |c| c.otlp_base = Some(format!("http://127.0.0.1:{port}"))).await else { return };
    let app = w.public.clone();
    tokio::spawn(async move { axum::serve(listener, app.into_make_service()).await });
    let (id, _) = deploy_tree(&w, "browsed", &[
        ("package.json", r#"{"name": "n", "version": "1.0.0", "scripts": {"start": "node server.js"}}"#),
        ("server.js", "require('http').createServer((q, r) => { r.setHeader('content-type', 'text/html'); r.end('<title>t</title><h1>Hello roll</h1><script>document.body.append(Object.assign(document.createElement(\"p\"), {textContent: \"ran\"}))</script>') }).listen(process.env.PORT)"),
    ]).await;
    let base = format!("/v1/apps/services/{id}/environments/production");
    let check = |script: &str| json!({"access": {"password": "correct horse"}, "checks": [{"name": "home", "path": "/", "every_s": 300, "timeout_s": 60, "browser": script}]});
    let (st, e) = call(&w.api, "PUT", &base, Some(check("await page.getByRole('heading', { name: 'Hello roll' }).waitFor(); await page.getByText('ran').waitFor()")), "application/json", None).await;
    assert_eq!(st, StatusCode::OK, "{e}");
    let t0 = code_sql::now_ms() + 3_600_000;
    let pass = |n: i64| {
        let (w, base) = (&w, base.clone());
        async move {
            w.apps.cron_pass(t0 + n * 301_000).await;
            // The first builds roll's checker image: minutes.
            for _ in 0..6000 {
                let st = call(&w.api, "GET", &base, None, "application/json", None).await.1["check_states"][0].clone();
                if st["last_at"].as_i64() == Some(t0 + n * 301_000) {
                    return st;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            panic!("pass {n} never came back");
        }
    };
    let up = pass(0).await;
    assert_eq!((up["up"].as_bool(), up["status"].as_u64()), (Some(true), Some(200)), "{up}");
    // Its lab metrics, as Chromium measured them.
    assert!(up["metrics"]["lcp_ms"].as_u64().is_some_and(|l| l > 0) && up["metrics"]["requests"].as_u64() >= Some(1), "{up}");
    call(&w.api, "PUT", &base, Some(check("await page.getByRole('heading', { name: 'Goodbye' }).waitFor({ timeout: 2000 })")), "application/json", None).await;
    let failed = pass(1).await;
    assert!(failed["failures"].as_u64() == Some(1) && failed["error"].as_str().is_some_and(|e| e.contains("Goodbye")), "{failed}");
    // Its screenshot and trace came out of the stopped container.
    let file = |which: &'static str| {
        let (api, base) = (w.api.clone(), base.clone());
        async move {
            let r = api.oneshot(Request::get(format!("{base}/checks/home/{which}")).body(Body::empty()).unwrap()).await.unwrap();
            (r.status(), r.into_body().collect().await.unwrap().to_bytes().to_vec())
        }
    };
    let (st, png) = file("screenshot").await;
    assert!(st == StatusCode::OK && png.starts_with(b"\x89PNG"), "{st} {} bytes", png.len());
    let (st, zip) = file("trace").await;
    assert!(st == StatusCode::OK && zip.starts_with(b"PK"), "{st} {} bytes", zip.len());
    // A budget the page can't meet is its own verdict, saying which: never down.
    let mut over = check("await page.title()");
    over["checks"][0]["budgets"] = json!({"lcp_ms": 1});
    assert_eq!(call(&w.api, "PUT", &base, Some(over), "application/json", None).await.0, StatusCode::OK);
    let over = pass(2).await;
    assert!(over["up"] == true && over["over_budget"].as_str().is_some_and(|e| e.contains("over its budget: LCP")), "{over}");
    assert_eq!(delete_for_good(&w.api, &id).await.0, StatusCode::NO_CONTENT);
    let _ = std::process::Command::new("docker").args(["rmi", &format!("roll-apps-{id}:browser-check-{}", apps_control::browser::PLAYWRIGHT.replace('.', "-"))]).output();
    w.apps.shutdown().await;
}

/// A link to a database on this host's loopback reaches it from the container, through the
/// network's relay and a unix socket (a loopback listener answers nothing on the bridge, and a
/// host firewall may drop container-to-host traffic): the app fetches the URL it was given at
/// start and serves what came back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_linked_database_on_loopback_is_reached_from_the_container() {
    let Some(w) = docker_world().await else { return };
    let db = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = db.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (mut c, _) = db.accept().await.unwrap();
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = [0u8; 1024];
                let _ = c.read(&mut buf).await;
                let _ = c.write_all(b"HTTP/1.0 200 OK\r\ncontent-length: 13\r\n\r\nfrom-the-host").await;
            });
        }
    });
    *LOOPBACK_DB.lock().unwrap() = Some(format!("http://u:pw@127.0.0.1:{port}/main"));
    let start = "wget -qO /tmp/got \"$DATABASE_URL\" || echo unreachable > /tmp/got; mkdir -p /tmp/w; cp /tmp/got /tmp/w/index.html; httpd -f -p $PORT -h /tmp/w";
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "linked", "source": {"kind": "image", "image": "busybox:1.37"}, "run": {"port": 8080, "start": start, "memory_mb": 256, "cpu": 0.5}, "links": [{"kind": "postgres", "ref": "main"}] })), "application/json", None).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let dep = svc["environments"][0]["latest"]["id"].as_str().unwrap().to_string();
    let mut d = Value::Null;
    for _ in 0..1200 {
        let (_, x) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys/{dep}"), None, "application/json", None).await;
        if !["queued", "building", "deploying"].contains(&x["status"].as_str().unwrap_or("")) {
            d = x;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(d["status"], "active", "{d}");
    let host = svc["environments"][0]["url"].as_str().unwrap().trim_start_matches("http://").split(':').next().unwrap().to_string();
    let resp = w.public.clone().oneshot(Request::get("/").header("host", &host).body(Body::empty()).unwrap()).await.unwrap();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(String::from_utf8_lossy(&body).trim(), "from-the-host");
    use apps_control::runtime::docker::docker;
    let relay = apps_control::runtime::links::relay_name(&apps_control::network_name(&w.project, "production"), port);
    assert!(docker(&["inspect", &relay]).await.is_ok(), "the relay is on the project's network");
    // Deleting the service removes its network, and the relay with it.
    delete_for_good(&w.api, &id).await;
    for _ in 0..100 {
        if docker(&["inspect", &relay]).await.is_err() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(docker(&["inspect", &relay]).await.is_err(), "the relay went with the network");
    *LOOPBACK_DB.lock().unwrap() = None;
}

/// An image built elsewhere deploys from its `docker save` archive, and the names inside the
/// archive are never applied on the host: one can't retag a base image or another service's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_uploaded_image_runs_and_names_nothing_on_the_host() {
    let Some(w) = docker_world().await else { return };
    use apps_control::runtime::docker::docker;
    // A tag only this test makes, saved into the archive, then removed here: if the load
    // applied the archive's names it would exist again afterwards.
    let tag = format!("roll-apps-test-upload-{}:1", w.project[4..].to_ascii_lowercase());
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("Dockerfile"), "FROM busybox:1.37\nRUN mkdir -p /www && echo uploaded > /www/index.html\n").unwrap();
    let out = std::process::Command::new("docker").args(["build", "-q", "-t", &tag, &dir.path().to_string_lossy()]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let saved = std::process::Command::new("docker").args(["save", &tag]).output().unwrap();
    assert!(saved.status.success());
    docker(&["image", "rm", &tag]).await.unwrap();
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "uploaded", "source": {"kind": "upload"}, "run": {"port": 8080, "start": "httpd -f -p $PORT -h /www", "memory_mb": 256, "cpu": 0.5} })), "application/json", None).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let (st, d) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/deploys"), None, "application/x-docker-image", Some(saved.stdout)).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    let dep = d["id"].as_str().unwrap().to_string();
    let mut d = Value::Null;
    for _ in 0..1200 {
        let (_, x) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys/{dep}"), None, "application/json", None).await;
        if !["queued", "building", "deploying"].contains(&x["status"].as_str().unwrap_or("")) {
            d = x;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(d["status"], "active", "{d}");
    let host = svc["environments"][0]["url"].as_str().unwrap().trim_start_matches("http://").split(':').next().unwrap().to_string();
    let resp = w.public.clone().oneshot(Request::get("/").header("host", &host).body(Body::empty()).unwrap()).await.unwrap();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(String::from_utf8_lossy(&body).trim(), "uploaded");
    assert!(docker(&["image", "inspect", &tag]).await.is_err(), "the archive's name was applied on the host");
    delete_for_good(&w.api, &id).await;
}

/// A closed environment on a network that isn't fully closed (made before the server's Docker had
/// isolated gateways): it runs, and its notices say so. After what they and the docs say to do, a
/// deployment makes the network anew, and nothing is said any more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closed_environments_old_network_is_said_and_made_anew() {
    let Some(w) = docker_world().await else { return };
    use apps_control::runtime::docker::docker;
    let network = apps_control::closed_network_name(&w.project, "production");
    docker(&["network", "create", "--internal", "--subnet", "10.252.250.0/26", &network]).await.unwrap();
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "old", "source": {"kind": "image", "image": "busybox:1.37"}, "run": {"port": 8080, "start": "mkdir -p /www && echo up > /www/index.html && exec httpd -f -p 8080 -h /www"} })), "application/json", None).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let env = format!("/v1/apps/services/{}/environments/production", svc["id"].as_str().unwrap());
    let get = async |path: &str| call(&w.api, "GET", path, None, "application/json", None).await.1;
    let settles = async |dep: &Value| {
        for _ in 0..1200 {
            let x = get(&format!("{env}/deploys/{}", dep["id"].as_str().unwrap_or_else(|| panic!("{dep}")))).await;
            if !["queued", "building", "deploying"].contains(&x["status"].as_str().unwrap_or("")) {
                assert_eq!(x["status"], "active", "{x}");
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("it never settled");
    };
    let deploy = async || settles(&call(&w.api, "POST", &format!("{env}/redeploy"), Some(json!({})), "application/json", None).await.1).await;
    let said = async || get(&env).await["notices"].as_array().is_some_and(|n| n.iter().any(|n| n.as_str().unwrap().contains(&format!("isn't fully closed. Once the server has Docker 28 or later, remove the network {network}"))));
    settles(&svc["environments"][0]["latest"]).await;
    let (st, e) = call(&w.api, "PUT", &env, Some(json!({"egress": {"mode": "roll", "hosts": ["api.example.com"]}})), "application/json", None).await;
    assert_eq!(st, StatusCode::OK, "{e}");
    deploy().await;
    // Asked of Docker beside the first look at it.
    let mut heard = false;
    for _ in 0..100 {
        heard = said().await;
        if heard {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(heard, "{}", get(&env).await);
    // Another deployment alone leaves it as it is.
    deploy().await;
    assert!(said().await);

    let on = docker(&["ps", "-aq", "--filter", &format!("network={network}")]).await.unwrap();
    docker(&[&["rm", "-fv"][..], &on.split_whitespace().collect::<Vec<_>>()].concat()).await.unwrap();
    docker(&["network", "rm", &network]).await.unwrap();
    deploy().await;
    assert!(!said().await, "{}", get(&env).await);
    let made = docker(&roll_net::isolated::inspect(&network)).await.unwrap();
    assert_eq!(roll_net::isolated::judge(&docker(&roll_net::isolated::VERSION).await.unwrap(), &made), Ok(()));
    let host = svc["environments"][0]["url"].as_str().unwrap().trim_start_matches("http://").split(':').next().unwrap().to_string();
    let resp = w.public.clone().oneshot(Request::get("/").header("host", &host).body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(String::from_utf8_lossy(&resp.into_body().collect().await.unwrap().to_bytes()).trim(), "up");
    delete_for_good(&w.api, svc["id"].as_str().unwrap()).await;
}

/// Egress `roll` on real Docker: the instance runs on a network with no route out and no address
/// of the host's (an isolated gateway), and is still served (through its sandbox's socket); a
/// direct connection out fails, so does one to a service the host serves on every interface,
/// and its proxy (through the relay on that network) refuses a host the environment doesn't
/// list, which then shows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closed_environment_reaches_nothing_but_its_listed_hosts() {
    let Some(w) = docker_world().await else { return };
    use apps_control::runtime::docker::docker;
    // A service of the host's on every interface: where the network's gateway would be, the
    // host answers it (the network's first address, `.1`).
    let host_service = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
    let hp = host_service.local_addr().unwrap().port();
    let start = format!("(env -u http_proxy -u HTTP_PROXY wget -q -T 3 -O /dev/null http://1.1.1.1/ && echo out:open || echo out:closed; gw=$(ip route | awk '/scope link/{{split($1,a,\"/\"); split(a[1],o,\".\"); print o[1]\".\"o[2]\".\"o[3]\".1\"; exit}}'); nc -z -w 2 $gw {hp} && echo host:open || echo host:closed; wget -T 5 -O /dev/null http://unlisted.example.com/ 2>&1 | grep -o '403' | head -1 | sed 's/^/proxy:/') > /tmp/got; mkdir -p /tmp/w; cp /tmp/got /tmp/w/index.html; httpd -f -p $PORT -h /tmp/w");
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "closed", "source": {"kind": "image", "image": "busybox:1.37"}, "run": {"port": 8080, "start": start, "memory_mb": 256, "cpu": 0.5} })), "application/json", None).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let env = format!("/v1/apps/services/{id}/environments/production");
    let settled = |dep: String| {
        let (api, env) = (w.api.clone(), env.clone());
        async move {
            for _ in 0..1200 {
                let (_, x) = call(&api, "GET", &format!("{env}/deploys/{dep}"), None, "application/json", None).await;
                if !["queued", "building", "deploying"].contains(&x["status"].as_str().unwrap_or("")) {
                    return x;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Value::Null
        }
    };
    let first = settled(svc["environments"][0]["latest"]["id"].as_str().unwrap().to_string()).await;
    assert_eq!(first["status"], "active", "{first}");
    let (st, e) = call(&w.api, "PUT", &env, Some(json!({"egress": {"mode": "roll", "hosts": ["api.example.com"]}})), "application/json", None).await;
    assert_eq!(st, StatusCode::OK, "{e}");
    let (_, r) = call(&w.api, "POST", &format!("{env}/redeploy"), Some(json!({})), "application/json", None).await;
    let d = settled(r["id"].as_str().unwrap_or_else(|| panic!("{r}")).to_string()).await;
    assert_eq!(d["status"], "active", "{d}");
    let host = svc["environments"][0]["url"].as_str().unwrap().trim_start_matches("http://").split(':').next().unwrap().to_string();
    let resp = w.public.clone().oneshot(Request::get("/").header("host", &host).body(Body::empty()).unwrap()).await.unwrap();
    let body = String::from_utf8_lossy(&resp.into_body().collect().await.unwrap().to_bytes()).to_string();
    assert_eq!(body.split_whitespace().collect::<Vec<_>>(), ["out:closed", "host:closed", "proxy:403"], "{body}");
    drop(host_service);
    let (_, e) = call(&w.api, "GET", &env, None, "application/json", None).await;
    assert_eq!(e["egress_refused"], json!([{"host": "unlisted.example.com"}]), "{e}");
    let closed = apps_control::closed_network_name(&w.project, "production");
    assert_eq!(docker(&["network", "inspect", "-f", "{{.Internal}} {{index .Options \"com.docker.network.bridge.gateway_mode_ipv4\"}}", &closed]).await.unwrap(), "true isolated");
    // Another closed environment deleted on its own (a preview's): its network and its proxy's
    // relay go with it, whatever is still on them.
    let staging = format!("/v1/apps/services/{id}/environments/staging");
    let (st, e) = call(&w.api, "PUT", &staging, Some(json!({"egress": {"mode": "roll", "hosts": ["api.example.com"]}})), "application/json", None).await;
    assert_eq!(st, StatusCode::OK, "{e}");
    let (_, r) = call(&w.api, "POST", &format!("{staging}/deploys"), Some(json!({})), "application/json", None).await;
    let mut up = Value::Null;
    for _ in 0..1200 {
        let (_, x) = call(&w.api, "GET", &format!("{staging}/deploys/{}", r["id"].as_str().unwrap_or_else(|| panic!("{r}"))), None, "application/json", None).await;
        if !["queued", "building", "deploying"].contains(&x["status"].as_str().unwrap_or("")) {
            up = x;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(up["status"], "active", "{up}");
    let staging_net = apps_control::closed_network_name(&w.project, "staging");
    let relays = || {
        let n = staging_net.clone();
        async move { docker(&["ps", "-a", "--filter", &format!("network={n}"), "--format", "{{.Names}}"]).await.unwrap_or_default() }
    };
    assert!(relays().await.contains("roll-apps-egress-"), "{}", relays().await);
    // One its live state doesn't know (an earlier process's instance) is still on the network.
    let earlier = format!("roll-apps-{}-staging-earlier", id.strip_prefix("svc_").unwrap_or(&id));
    docker(&["run", "-d", "--name", &earlier, "--label", &format!("sh.roll.apps={id}"), "--label", "sh.roll.apps.env=staging", "--network", &staging_net, "busybox:1.37", "sleep", "600"]).await.unwrap();
    assert_eq!(call(&w.api, "DELETE", &staging, None, "application/json", None).await.0, StatusCode::NO_CONTENT);
    assert!(docker(&["inspect", &earlier]).await.is_err(), "the earlier process's instance went too");
    assert!(docker(&["network", "inspect", &staging_net]).await.is_err(), "the environment's network went: {}", relays().await);
    delete_for_good(&w.api, &id).await;
    for _ in 0..100 {
        if docker(&["network", "inspect", &closed]).await.is_err() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(docker(&["network", "inspect", &closed]).await.is_err(), "the closed network and its proxy's relay went with the service");
}

/// A view (roll previews' flows run on a copy of a preview's data) on real Docker: beside a
/// preview on `egress: roll`, whose live instance sits on the preview's closed network under the
/// service's names, the view's instance is on a closed network of its own, holding nothing of the
/// preview's and answering to none of its names. From inside it (roll previews' browser joins
/// its container, `Apps::reachable_view`) it serves its own values, and the service's name finds
/// nothing. Deleted, its network goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_view_runs_on_a_network_of_its_own() {
    let Some(w) = docker_world().await else { return };
    use apps_control::runtime::docker::docker;
    let operator = |method: &'static str, path: String, body: Option<Value>| {
        let api = w.api.clone();
        async move {
            let mut r = Request::builder().method(method).uri(path).header("content-type", "application/json").body(body.map(|b| Body::from(b.to_string())).unwrap_or_else(Body::empty)).unwrap();
            r.extensions_mut().insert(roll_auth::Operator);
            let resp = api.oneshot(r).await.unwrap();
            let st = resp.status();
            (st, serde_json::from_slice::<Value>(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap_or(Value::Null))
        }
    };
    let start = "mkdir -p /w && echo \"$COPY\" > /w/index.html && httpd -f -p $PORT -h /w";
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "web", "source": {"kind": "image", "image": "busybox:1.37"}, "run": {"port": 8080, "start": start, "memory_mb": 256, "cpu": 0.5} })), "application/json", None).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let base = format!("/v1/apps/services/{id}/environments/pv-1");
    let (st, e) = operator("PUT", base.clone(), Some(json!({"ephemeral": true, "egress": {"mode": "roll"}}))).await;
    assert_eq!(st, StatusCode::OK, "{e}");
    assert!(operator("PATCH", format!("{base}/variables"), Some(json!({"set": {"COPY": "live"}}))).await.0.is_success());
    let (_, d) = operator("POST", format!("{base}/deploys"), Some(json!({}))).await;
    let dep = d["id"].as_str().unwrap_or_else(|| panic!("{d}")).to_string();
    let mut up = Value::Null;
    for _ in 0..1200 {
        let (_, x) = operator("GET", format!("{base}/deploys/{dep}"), None).await;
        if !["queued", "building", "deploying"].contains(&x["status"].as_str().unwrap_or("")) {
            up = x;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(up["status"], "active", "{up}");
    let view = format!("{base}/views/flows-1");
    let (st, made) = operator("PUT", view.clone(), Some(json!({"deployment": dep, "variables": {"COPY": "copy"}}))).await;
    assert_eq!(st, StatusCode::CREATED, "{made}");
    let mut v = Value::Null;
    for _ in 0..1200 {
        v = operator("GET", view.clone(), None).await.1;
        if v["status"] != "starting" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(v["status"], "ready", "{v}");
    let own = w.apps.store.view(&id, "pv-1", "flows-1").unwrap().unwrap().deployment;
    let (net, closed) = (apps_control::view_network_name(&own), apps_control::closed_network_name(&w.project, "pv-1"));
    // Woken as roll previews' browser reaches it: from inside its container, its own page, and the
    // service's name (the live instance's on the preview's network) finds nothing.
    let reach = w.apps.reachable_view(&id, "pv-1", "flows-1").await.unwrap().expect("a container to join");
    let inside = format!("container:{}", reach.container);
    let page = docker(&["run", "--rm", "--network", &inside, "busybox:1.37", "wget", "-q", "-T", "5", "-O", "-", &format!("http://127.0.0.1:{}/", reach.port)]).await.unwrap();
    assert_eq!(page.trim(), "copy");
    assert!(docker(&["run", "--rm", "--network", &inside, "busybox:1.37", "wget", "-q", "-T", "3", "-O", "-", "http://web:8080/"]).await.is_err(), "the service's name answers nothing in a view");
    assert_eq!(docker(&["network", "inspect", "-f", "{{.Internal}}", &net]).await.unwrap().trim(), "true");
    let on = |n: String| async move { docker(&["ps", "-a", "--filter", &format!("network={n}"), "--format", "{{.Names}}"]).await.unwrap_or_default().lines().map(str::to_string).collect::<Vec<_>>() };
    let (mine, preview) = (on(net.clone()).await, on(closed.clone()).await);
    assert!(mine.contains(&reach.container), "{mine:?}");
    assert!(!mine.iter().any(|n| preview.contains(n)), "nothing of the preview's network is on the view's: {mine:?} {preview:?}");
    let aliases = docker(&["inspect", "-f", &format!("{{{{json (index .NetworkSettings.Networks \"{net}\").Aliases}}}}"), &reach.container]).await.unwrap();
    assert!(!aliases.contains("\"web\"") && !aliases.contains("web.pv-1.internal"), "{aliases}");
    drop(reach);
    assert_eq!(operator("DELETE", view.clone(), None).await.0, StatusCode::NO_CONTENT);
    assert!(docker(&["network", "inspect", &net]).await.is_err(), "its network went with it");
    delete_for_good(&w.api, &id).await;
}

/// Every build on real Docker runs on its project's builder, on a network of the builder's own,
/// which has no route out and no address of the host's: a step reaches neither the metadata endpoint, nor the host through
/// Docker's bridge (a listener on every interface), nor a container on that bridge (which the
/// daemon's own builds reached), directly or through the proxy, and BuildKit's own fetch
/// (`ADD <url>`, as a base image's `ONBUILD` runs it) is refused too; a public URL still loads.
/// Another project's builder is on a network of its own, with the same proxy on both, and a step
/// doesn't reach it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_build_reaches_public_hosts_and_nothing_of_the_hosts_or_a_private_networks() {
    if std::env::var("ROLL_APPS_DOCKER").ok().as_deref() != Some("1") || !apps_control::runtime::docker::available().await {
        eprintln!("skipped: set ROLL_APPS_DOCKER=1 with Docker running");
        return;
    }
    use apps_control::runtime::docker::docker;
    use apps_control::runtime::{BuildJob, Builder, Runtime};
    let dir = tempfile::tempdir().unwrap();
    let runtime = Docker::new(dir.path().join("scratch"));
    let id = apps_control::model::random(10).to_lowercase();
    let project = format!("prj_{id}");
    let (target, tag) = (format!("roll-apps-probe-{id}"), format!("roll-apps-probe-{id}:1"));
    let other = format!("prj_{id}b");
    struct Gone(String, String, [String; 2], std::path::PathBuf);
    impl Drop for Gone {
        fn drop(&mut self) {
            let docker = |args: &[&str]| drop(std::process::Command::new("docker").args(args).output());
            docker(&["rm", "-fv", &self.0]);
            docker(&["image", "rm", &self.1]);
            for p in &self.2 {
                docker(&["buildx", "rm", "-f", &apps_control::runtime::docker::open_builder_name(p)]);
            }
            drop_build_relay(&self.3);
        }
    }
    let _gone = Gone(target.clone(), tag.clone(), [project.clone(), other.clone()], dir.path().join("scratch"));
    // A listener on the host's every interface, counting who reached it.
    let host = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
    let port = host.local_addr().unwrap().port();
    let reached = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let r = reached.clone();
    tokio::spawn(async move {
        while host.accept().await.is_ok() {
            r.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    });
    let gateway = docker(&["network", "inspect", "bridge", "-f", "{{range .IPAM.Config}}{{.Gateway}}{{end}}"]).await.unwrap();
    // Labelled as its service's (not `probe`: the metadata probe's test counts those).
    docker(&["run", "-d", "--rm", "--name", &target, "--label", &format!("sh.roll.apps=svc_{id}"), "busybox:1.37", "httpd", "-f", "-p", "8080", "-h", "/etc"]).await.unwrap();
    let neighbour = docker(&["inspect", "-f", "{{.NetworkSettings.Networks.bridge.IPAddress}}", &target]).await.unwrap();
    let egress = runtime.open_build_egress(&project).await.unwrap().expect("egress proxies with this Docker");
    let theirs = runtime.open_build_egress(&other).await.unwrap().expect("egress proxies with this Docker");
    assert_eq!((egress.network.as_str(), theirs.network.as_str()), (egress.builder.as_str(), theirs.builder.as_str()), "each builder on a network of its own");
    for e in [&egress, &theirs] {
        let net = docker(&roll_net::isolated::inspect(&e.network)).await.unwrap();
        assert_eq!(roll_net::isolated::judge(&docker(&roll_net::isolated::VERSION).await.unwrap(), &net), Ok(()), "internal, no host address on it");
        assert!(net.contains("/28\""), "a /28: {net}");
    }
    // The node's one proxy on both, at an address of each.
    let proxy_on = |n: &str| format!("{{{{with index .NetworkSettings.Networks \"{n}\"}}}}{{{{.IPAddress}}}}{{{{end}}}}");
    let relays = docker(&["ps", "--filter", &format!("name={}", apps_control::runtime::docker::open_build_relay_prefix(&dir.path().join("scratch"))), "--format", "{{.Names}}"]).await.unwrap();
    let relay = relays.lines().next().expect("the build proxy's relay").trim().to_string();
    assert_eq!(relays.lines().count(), 1, "{relays}");
    // Never a router between the builders' networks (#2876; review 31, finding 4).
    let sysctls = docker(&["inspect", "-f", "{{json .HostConfig.Sysctls}}", &relay]).await.unwrap();
    assert!(sysctls.contains(r#""net.ipv4.ip_forward":"0""#), "the relay forwards nothing: {sysctls}");
    for e in [&egress, &theirs] {
        assert_eq!(format!("http://{}:3128", docker(&["inspect", "-f", &proxy_on(&e.network), &relay]).await.unwrap().trim()), e.proxy);
    }
    let tree = tempfile::tempdir().unwrap();
    let build_on = |dockerfile: String, egress: &apps_control::runtime::BuildEgress, svc: &str| {
        std::fs::write(tree.path().join("Dockerfile"), dockerfile).unwrap();
        BuildJob {
            service: svc.to_string(),
            deployment: "dep_1".into(),
            context: tree.path().to_path_buf(),
            dockerfile: "Dockerfile".into(),
            tag: tag.clone(),
            cpu: 1.0,
            memory_mb: 512,
            timeout: Duration::from_secs(300),
            env: Vec::new(),
            env_hash: String::new(),
            own_dockerfile: true,
            no_cache: true,
            target: None,
            layers: None,
            egress: Some(egress.clone()),
            priority: true,
            remote_layers: None,
        }
    };
    let build = |dockerfile: String| build_on(dockerfile, &egress, &format!("svc_{id}"));
    let hub = apps_control::logs::LogHub::new(None);
    let builder = DockerBuilder::new(1);
    // The other project's builds first (its base image pulled through the proxy), then where
    // its builder is: on its own network only, as this project's is on its.
    builder.build(&build_on("FROM busybox:1.37\nRUN true\n".into(), &theirs, &format!("svc_{id}b")), &hub.sink("o1", apps_control::logs::Stream::Build), Default::default()).await.unwrap();
    let container_of = |b: &str| format!("buildx_buildkit_{b}0");
    let their_builder = docker(&["inspect", "-f", &proxy_on(&theirs.network), &container_of(&theirs.builder)]).await.unwrap();
    assert!(their_builder.trim().parse::<std::net::IpAddr>().is_ok(), "{their_builder}");
    // Each private address straight out (`-Y off`) and through the proxy, then a public one; the
    // other builder's address answers no ping, where the proxy's does.
    let urls = format!("http://169.254.169.254/ http://{gateway}:{port}/ http://{neighbour}:8080/passwd");
    let proxy_ip = egress.proxy.trim_start_matches("http://").rsplit_once(':').unwrap().0.to_string();
    let probe = format!("FROM busybox:1.37\nRUN for u in {urls}; do wget -Y off -q -T 2 -O /dev/null $u && echo \"direct:open $u\" || echo direct:closed; wget -q -T 2 -O /dev/null $u && echo \"proxied:open $u\" || echo proxied:closed; done; wget -q -T 10 -O /dev/null http://example.com/ && echo public:open || echo public:closed; ping -c 1 -W 2 {proxy_ip} >/dev/null && echo proxy:pinged || echo proxy:silent; ping -c 1 -W 2 {} >/dev/null && echo builder:pinged || echo builder:silent; echo probed\n", their_builder.trim());
    let began = Instant::now();
    let built = builder.build(&build(probe.clone()), &hub.sink("b1", apps_control::logs::Stream::Build), Default::default()).await;
    let first = began.elapsed();
    let log: String = hub.tail("b1", 500, None).await.into_iter().map(|l| l.text + "\n").collect();
    assert_eq!(built.ok().map(|b| b.image).as_deref(), Some(tag.as_str()), "{log}");
    let said = |w: &str| log.lines().filter(|l| l.ends_with(w)).count();
    assert_eq!((said("direct:closed"), said("proxied:closed"), said("public:open")), (3, 3, 1), "{log}");
    assert_eq!((said("proxy:pinged"), said("builder:silent")), (1, 1), "{log}");
    let (mine, others) = (docker(&["inspect", "-f", "{{range $n, $_ := .NetworkSettings.Networks}}{{$n}} {{end}}", &container_of(&egress.builder)]).await.unwrap(), docker(&["inspect", "-f", "{{range $n, $_ := .NetworkSettings.Networks}}{{$n}} {{end}}", &container_of(&theirs.builder)]).await.unwrap());
    assert_eq!((mine.trim(), others.trim()), (egress.network.as_str(), theirs.network.as_str()), "neither builder is on the other's network");
    // (The step's own command is in the log too, with `$u` where its output has a URL.)
    assert!(!log.contains("direct:open http") && !log.contains("proxied:open http"), "{log}");
    assert_eq!(reached.load(std::sync::atomic::Ordering::SeqCst), 0, "nothing reached the host's listener");
    // The same build again on the builder now running (the base image in its cache).
    let began = Instant::now();
    builder.build(&build(probe), &hub.sink("b2", apps_control::logs::Stream::Build), Default::default()).await.unwrap();
    eprintln!("MEASURED a build on its project's builder: {:.1} s with the builder made, {:.1} s once it runs", first.as_secs_f64(), began.elapsed().as_secs_f64());
    // Its cache is bounded: BuildKit's garbage collection keeps it under 5 GB (buildx writes the
    // file again, its strings in single quotes).
    let config = docker(&["exec", &format!("buildx_buildkit_{}0", egress.builder), "cat", "/etc/buildkit/buildkitd.toml"]).await.unwrap();
    assert!(config.replace('\'', "\"").contains("maxUsedSpace = \"5GB\""), "{config}");
    // BuildKit's own fetch goes through the proxy too, which refuses a private address.
    let fetch = format!("FROM busybox:1.37\nADD http://{neighbour}:8080/passwd /fetched\n");
    let fetched = builder.build(&build(fetch), &hub.sink("b3", apps_control::logs::Stream::Build), Default::default()).await;
    let log: String = hub.tail("b3", 500, None).await.into_iter().map(|l| l.text + "\n").collect();
    assert!(fetched.is_err() && log.contains("403"), "{log}");
    runtime.remove_build_egress(&project).await;
    assert!(docker(&["buildx", "inspect", &egress.builder]).await.is_err(), "the project's builder goes with it");
    assert!(docker(&["network", "inspect", &egress.network]).await.is_err(), "and its network");
    assert_eq!(docker(&["inspect", "-f", "{{range $n, $_ := .NetworkSettings.Networks}}{{$n}} {{end}}", &relay]).await.unwrap().trim(), theirs.network, "the proxy stays for the other builder");
    runtime.remove_build_egress(&other).await;
    assert!(docker(&["network", "inspect", &theirs.network]).await.is_err() && docker(&["inspect", &relay]).await.is_err(), "the proxy goes with its last network");
}

/// A closed environment's build on real Docker runs on its project's builder, on a network with
/// no route out and no way to the host: its steps have only the proxy (by address), a direct
/// connection out fails, and the builder and its network go with the project's last service.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_closed_environments_build_has_no_way_out_but_the_proxy() {
    let Some(w) = docker_world().await else { return };
    use apps_control::runtime::docker::docker;
    let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": "cb", "source": {"kind": "upload"}, "run": {"type": "worker", "start": "sleep 3600", "memory_mb": 256, "cpu": 0.25} })), "application/json", None).await;
    assert_eq!(st, StatusCode::CREATED, "{svc}");
    let id = svc["id"].as_str().unwrap().to_string();
    let env = format!("/v1/apps/services/{id}/environments/production");
    let (st, e) = call(&w.api, "PUT", &env, Some(json!({"egress": {"mode": "roll"}})), "application/json", None).await;
    assert_eq!((st, e["build_closed"].as_bool()), (StatusCode::OK, Some(true)), "{e}");
    let tree = tempfile::tempdir().unwrap();
    let probe = "RUN (ip route; echo \"proxy=$HTTPS_PROXY\"; wget -q -T 3 -O /dev/null http://1.1.1.1/ && echo out:open || echo out:closed) > /probe";
    std::fs::write(tree.path().join("Dockerfile"), format!("FROM busybox:1.37\n{probe}\n")).unwrap();
    let mut bundle = Vec::new();
    roll_fetch::pack(&mut bundle, &Default::default(), Some(tree.path()), roll_fetch::Limits::default()).unwrap();
    let (st, d) = call(&w.api, "POST", &format!("{env}/deploys"), None, "application/gzip", Some(bundle)).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{d}");
    let dep = d["id"].as_str().unwrap().to_string();
    let began = Instant::now();
    let mut d = Value::Null;
    for _ in 0..3000 {
        let (_, x) = call(&w.api, "GET", &format!("{env}/deploys/{dep}"), None, "application/json", None).await;
        if !["queued", "building", "deploying"].contains(&x["status"].as_str().unwrap_or("")) {
            d = x;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let (_, log) = call(&w.api, "GET", &format!("{env}/deploys/{dep}/logs"), None, "application/json", None).await;
    assert_eq!(d["status"], "active", "{d} {log}");
    eprintln!("MEASURED a closed build (its builder made, BuildKit's image pulled if missing): {} s", began.elapsed().as_secs());
    let image = d["image"].as_str().unwrap().to_string();
    let probe = docker(&["run", "--rm", "--network", "none", &image, "cat", "/probe"]).await.unwrap();
    assert!(!probe.contains("default"), "no route out: {probe}");
    assert!(probe.contains("proxy=http://") && probe.contains(":3128") && probe.contains("out:closed"), "{probe}");
    let net = apps_control::runtime::docker::build_network_name(&w.project);
    assert_eq!(docker(&["network", "inspect", "-f", "{{.Internal}}", &net]).await.unwrap(), "true");
    delete_for_good(&w.api, &id).await;
    assert!(docker(&["buildx", "inspect", &net]).await.is_err(), "the project's builder went with its last service");
    assert!(docker(&["network", "inspect", &net]).await.is_err(), "and its network, with the proxy's relay");
}


/// Plain SSH on real Docker, with this host's own OpenSSH and rsync: `ssh` runs a command,
/// `rsync -e ssh` copies a tree in (its `rsync --server` in the image), `scp` (SFTP since OpenSSH
/// 9) and `sftp` go through the image's `sftp-server`, and a command whose client is killed
/// doesn't keep running, nor does what it started (`nohup`, `setsid`), in an image that runs as
/// root and in one with a `USER` of its own. Skipped without `ssh`, `rsync`, `scp` and `sftp`
/// here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn plain_ssh_rsync_and_scp_reach_a_real_instance() {
    use async_trait::async_trait;
    let Some(w) = docker_world().await else { return };
    let have = |bin: &str| std::process::Command::new(bin).arg("-V").output().is_ok() || std::process::Command::new(bin).arg("--version").output().is_ok();
    if !["ssh", "rsync", "scp", "sftp"].iter().all(|b| have(b)) {
        eprintln!("skipped: no ssh, rsync, scp or sftp on this host");
        return;
    }
    struct People;
    impl roll_auth::Sessions for People {
        fn cookie(&self) -> &str {
            "roll_session"
        }
        fn resolve<'a>(&'a self, _: &'a str) -> roll_auth::BoxFuture<'a, Result<Option<roll_auth::Session>, String>> {
            Box::pin(async { Ok(None) })
        }
        fn person<'a>(&'a self, user: &'a str) -> roll_auth::BoxFuture<'a, Result<Option<roll_auth::SignedIn>, String>> {
            Box::pin(async move { Ok((user == "usr_ada").then(|| roll_auth::SignedIn { user: user.into(), handle: "ada".into(), admin: true, code_owner: None, fresh_until: 0, session: String::new() })) })
        }
    }
    struct Keys(String);
    #[async_trait]
    impl apps_control::integrations::SshKeys for Keys {
        async fn person(&self, fingerprint: &str, _: bool) -> anyhow::Result<Option<String>> {
            Ok((fingerprint == self.0).then(|| "usr_ada".to_string()))
        }
        async fn failed(&self, _: std::net::IpAddr) -> bool {
            true
        }
        async fn allowed(&self, _: std::net::IpAddr) -> bool {
            true
        }
    }
    // Ada's key, as `ssh-keygen` would have written it.
    let key = russh::keys::PrivateKey::from(russh::keys::ssh_key::private::Ed25519Keypair::from_seed(&[7; 32]));
    let dir = tempfile::tempdir().unwrap();
    let key_path = dir.path().join("id_ed25519");
    std::fs::write(&key_path, key.to_openssh(russh::keys::ssh_key::LineEnding::LF).unwrap().as_bytes()).unwrap();
    std::fs::set_permissions(&key_path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let gate = roll_auth::Gate::with_sessions(Some(roll_auth::AdminToken::new("an-operator-token-of-32-characters").unwrap()), Vec::new(), Arc::new(People), roll_auth::Origins::List(Vec::new()), "http://127.0.0.1:1");
    w.apps.set_gated(w.api.clone().layer(axum::middleware::from_fn_with_state(gate, roll_auth::check)));
    w.apps.set_ssh_keys(Arc::new(Keys(key.public_key().fingerprint(russh::keys::HashAlg::Sha256).to_string())));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    tokio::spawn(w.apps.clone().serve_ssh(listener, Vec::new()));

    // A worker of `dockerfile`, deployed and live: its id.
    let worker = async |name: &str, dockerfile: &str| {
        let (st, svc) = call(&w.api, "POST", "/v1/apps/services", Some(json!({ "project": w.project, "name": name, "source": {"kind": "upload"}, "run": {"type": "worker", "memory_mb": 256, "cpu": 0.5} })), "application/json", None).await;
        assert_eq!(st, StatusCode::CREATED, "{svc}");
        let id = svc["id"].as_str().unwrap().to_string();
        let tree = tempfile::tempdir().unwrap();
        std::fs::write(tree.path().join("Dockerfile"), dockerfile).unwrap();
        let mut bundle = Vec::new();
        roll_fetch::pack(&mut bundle, &Default::default(), Some(tree.path()), roll_fetch::Limits::default()).unwrap();
        let (st, d) = call(&w.api, "POST", &format!("/v1/apps/services/{id}/environments/production/deploys"), None, "application/gzip", Some(bundle)).await;
        assert_eq!(st, StatusCode::ACCEPTED, "{d}");
        let dep = d["id"].as_str().unwrap().to_string();
        for _ in 0..3000 {
            let (_, x) = call(&w.api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys/{dep}"), None, "application/json", None).await;
            if x["status"] == "active" {
                break;
            }
            assert!(!["failed", "canceled"].contains(&x["status"].as_str().unwrap_or("")), "{x}");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        id
    };
    let ssh_opts = format!("-p {port} -i {} -o IdentitiesOnly=yes -o BatchMode=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR", key_path.display());
    let sh = |line: String| {
        let out = std::process::Command::new("sh").arg("-c").arg(&line).output().unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string())
    };
    let ssh_to = |user: &str, cmd: &str| sh(format!("ssh {ssh_opts} {user}@127.0.0.1 '{cmd}'"));
    // A worker's running instance takes a moment after its deploy goes live.
    let reachable = async |user: &str| {
        let mut said = (None, String::new(), String::new());
        for _ in 0..100 {
            said = ssh_to(user, "echo hi from $(hostname); exit 3");
            if said.0 == Some(3) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        assert!(said.0 == Some(3) && said.1.starts_with("hi from "), "{said:?}");
    };
    // How many processes in `user`'s instance run with one of `args` as an argument (each
    // written with a bracket, `30[0]`, so the pattern isn't one).
    let running = |user: &str, args: &str| ssh_to(user, &format!(r#"cat /proc/[0-9]*/cmdline | tr "\000" "\n" | grep -cxE "{args}""#)).1.trim().to_string();
    // `command` over SSH with its client killed once `args` run in it: then none is left.
    let outlives_nothing = async |user: &str, command: &str, args: &str, started: &str| {
        let mut client = std::process::Command::new("sh").arg("-c").arg(format!("exec ssh {ssh_opts} {user}@127.0.0.1 '{command}'")).spawn().unwrap();
        let mut seen = String::new();
        for _ in 0..100 {
            seen = running(user, args);
            if seen == started {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(seen, started, "{command}: started");
        client.kill().unwrap();
        client.wait().unwrap();
        for _ in 0..80 {
            seen = running(user, args);
            if seen == "0" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        assert_eq!(seen, "0", "{command}: nothing it started outlived its session");
    };

    // A worker whose image has rsync and sftp-server (and no SSH server of its own).
    let id = worker("files", "FROM alpine:3.20\nRUN apk add --no-cache rsync openssh-sftp-server\nCMD [\"sleep\", \"86400\"]\n").await;
    let user = format!("{id}.production");
    let ssh = |cmd: &str| ssh_to(&user, cmd);
    reachable(&user).await;

    // rsync in, then read back over ssh.
    let local = dir.path().join("site");
    std::fs::create_dir_all(local.join("a/b")).unwrap();
    std::fs::write(local.join("a/b/deep.txt"), "deep").unwrap();
    std::fs::write(local.join("top.bin"), (0..=255u8).cycle().take(300_000).collect::<Vec<u8>>()).unwrap();
    let synced = sh(format!("rsync -a -e 'ssh {ssh_opts}' {}/ {user}@127.0.0.1:/tmp/site/", local.display()));
    assert_eq!(synced.0, Some(0), "{synced:?}");
    assert_eq!(ssh("cat /tmp/site/a/b/deep.txt").1, "deep");
    let md5 = sh(format!("md5sum {}/top.bin | cut -c1-32", local.display())).1;
    assert!(ssh("md5sum /tmp/site/top.bin").1.starts_with(md5.trim()), "rsync carried the bytes as they are");

    // Lots in and out at once through a real cat: neither side waits on the other.
    let big = dir.path().join("big.bin");
    std::fs::write(&big, (0..24u32 << 20).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect::<Vec<u8>>()).unwrap();
    let piped = sh(format!("ssh {ssh_opts} {user}@127.0.0.1 cat < {} | md5sum | cut -c1-32", big.display()));
    let want = sh(format!("md5sum {} | cut -c1-32", big.display())).1;
    assert_eq!(piped.1, want, "{piped:?}");

    // scp (over SFTP) and sftp, through the image's sftp-server.
    let copied = sh(format!("scp {} {}/a/b/deep.txt {user}@127.0.0.1:/tmp/scp.txt", ssh_opts.replace("-p ", "-P "), local.display()));
    assert_eq!(copied.0, Some(0), "{copied:?}");
    assert_eq!(ssh("cat /tmp/scp.txt").1, "deep");
    std::fs::write(dir.path().join("batch"), "get /tmp/scp.txt fetched.txt\n").unwrap();
    let fetched = sh(format!("cd {} && sftp {} -b batch {user}@127.0.0.1", dir.path().display(), ssh_opts.replace("-p ", "-P ")));
    assert_eq!(fetched.0, Some(0), "{fetched:?}");
    assert_eq!(std::fs::read_to_string(dir.path().join("fetched.txt")).unwrap(), "deep");

    // A command outlives nothing: its client killed, Docker would keep the exec running; the
    // session's end hangs it up. Nor does a child that ignores SIGHUP (`nohup`), or one that left
    // the exec's process group (`setsid`).
    outlives_nothing(&user, "sleep 300", "30[0]", "1").await;
    outlives_nothing(&user, "nohup sleep 999 & sleep 600", "99[9]|60[0]", "2").await;
    outlives_nothing(&user, "setsid sleep 302 & sleep 603", "30[2]|60[3]", "2").await;
    delete_for_good(&w.api, &id).await;

    // The same in an image that runs as a user of its own: the sweep that finds a session's
    // processes runs as that user (root without CAP_SYS_PTRACE can't read their environment).
    // Not this test's own uid, so rolld can't signal them from here and the sweep is what does.
    assert_ne!(unsafe { libc::getuid() }, 54321);
    let id = worker("files-app", "FROM alpine:3.20\nRUN adduser -D -u 54321 app\nUSER app\nCMD [\"sleep\", \"86400\"]\n").await;
    let user = format!("{id}.production");
    reachable(&user).await;
    assert_eq!(ssh_to(&user, "id -u").1.trim(), "54321");
    outlives_nothing(&user, "sleep 301", "30[1]", "1").await;
    outlives_nothing(&user, "nohup sleep 998 & sleep 601", "99[8]|60[1]", "2").await;
    outlives_nothing(&user, "setsid sleep 304 & sleep 604", "30[4]|60[4]", "2").await;
    delete_for_good(&w.api, &id).await;
}

/// Traffic between services on real Docker: a worker calls a web service by name over the
/// project's network, and the counter in the web instance's sandbox (nftables in its network
/// namespace) shows that edge's connections and bytes each way; nothing else is counted. The
/// counter goes with its instance.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn calls_between_two_services_are_counted_on_their_edge() {
    use apps_control::runtime::docker::docker;
    let Some(w) = docker_world_netns(Some(true)).await else { return };
    let make = |name: &str, run: Value| {
        let api = w.api.clone();
        let body = json!({ "project": w.project, "name": name, "source": {"kind": "image", "image": "busybox:1.37"}, "run": run });
        async move {
            let (st, svc) = call(&api, "POST", "/v1/apps/services", Some(body), "application/json", None).await;
            assert_eq!(st, StatusCode::CREATED, "{svc}");
            let id = svc["id"].as_str().unwrap().to_string();
            let dep = svc["environments"][0]["latest"]["id"].as_str().unwrap().to_string();
            for _ in 0..1200 {
                let (_, x) = call(&api, "GET", &format!("/v1/apps/services/{id}/environments/production/deploys/{dep}"), None, "application/json", None).await;
                if x["status"] == "active" {
                    break;
                }
                assert!(!["failed", "canceled"].contains(&x["status"].as_str().unwrap_or("")), "{x}");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            id
        }
    };
    let api = make("api", json!({"port": 8080, "min_instances": 1, "start": "mkdir -p /s && echo hello > /s/index.html && exec httpd -f -p 8080 -h /s", "memory_mb": 256, "cpu": 0.25})).await;
    let web = make("web", json!({"type": "worker", "start": "while :; do wget -q -O /dev/null http://api:8080/ || true; sleep 1; done", "memory_mb": 256, "cpu": 0.25})).await;
    let counters = docker(&["ps", "-q", "--filter", &format!("label=sh.roll.apps={api}"), "--filter", "label=sh.roll.apps.role=flows"]).await.unwrap();
    assert!(!counters.is_empty(), "the web instance's sandbox has its counter");
    let traffic = format!("/v1/apps/projects/{}/traffic", w.project);
    let mut t = Value::Null;
    for _ in 0..60 {
        w.apps.sample_flows().await;
        w.apps.flush_meters(true).await;
        t = call(&w.api, "GET", &traffic, None, "application/json", None).await.1;
        if t["edges"][0]["conns"].as_u64().is_some_and(|n| n >= 3) {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let edges = t["edges"].as_array().cloned().unwrap_or_default();
    assert_eq!(edges.len(), 1, "one edge, web to api, and nothing of rolld's own: {t}");
    let e = &edges[0];
    assert_eq!((e["from"].as_str(), e["to"].as_str(), e["environment"].as_str(), e["resets"].as_u64()), (Some(web.as_str()), Some(api.as_str()), Some("production"), Some(0)), "{t}");
    // Each call: its request (some 80 bytes of HTTP in a few packets' headers) and the answer
    // (a page of six bytes and its headers).
    let (conns, sent, got) = (e["conns"].as_u64().unwrap(), e["bytes_in"].as_u64().unwrap(), e["bytes_out"].as_u64().unwrap());
    assert!(conns >= 3 && sent >= conns * 200 && got >= conns * 200, "{t}");
    eprintln!("MEASURED web → api: {conns} connections, {sent} bytes sent, {got} bytes back");
    let net = apps_control::network_name(&w.project, "production");
    for id in [&web, &api] {
        assert_eq!(delete_for_good(&w.api, id).await.0, StatusCode::NO_CONTENT);
    }
    let left = docker(&["ps", "-aq", "--filter", &format!("label=sh.roll.apps={api}")]).await.unwrap();
    assert!(left.is_empty(), "the instance, its sandbox and its counter are gone: {left}");
    let _ = docker(&["network", "rm", &net]).await;
    w.apps.shutdown().await;
    // Everything it made carried its home's label, so the documented cleanup filter finds it all.
    nothing_left_of_home(w._dir.path()).await;
}

/// No container, volume or network labelled with home `dir` is left on Docker, after a few
/// seconds for what goes in the background (the metadata probe's).
async fn nothing_left_of_home(dir: &std::path::Path) {
    use apps_control::runtime::docker::{HOME_LABEL, docker};
    let home = format!("label={HOME_LABEL}={}", dir.display());
    let mut left = String::new();
    for _ in 0..50 {
        left.clear();
        for (what, format) in [(&["ps", "-a"][..], "{{.Names}}"), (&["volume", "ls"][..], "{{.Name}}"), (&["network", "ls"][..], "{{.Name}}")] {
            left += &docker(&[what, &["--filter", &home, "--format", format]].concat()).await.unwrap();
        }
        if left.trim().is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    panic!("left behind with {home}: {left}");
}

/// A project's layers in roll storage reach a builder that never built it (another node's, or one
/// made again): its first build there reads them from the cache, its steps CACHED, where the same
/// first build without the cache runs them all. Measured, each on a builder made for it:
/// without the cache, writing it (empty), and reading it warm; then once more on the builder
/// that's running (its own layers). The numbers go in docs/apps/README.md, "Measured".
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fresh_builder_reads_the_projects_layers_from_roll_storage() {
    if std::env::var("ROLL_APPS_DOCKER").ok().as_deref() != Some("1") || !apps_control::runtime::docker::available().await {
        eprintln!("skipped: set ROLL_APPS_DOCKER=1 with Docker running");
        return;
    }
    use apps_control::layer_cache::LayerCache;
    use apps_control::runtime::docker::docker;
    use apps_control::runtime::{BuildJob, Builder, RemoteLayers, Runtime};
    let st = storage::start().await;
    let dir = tempfile::tempdir().unwrap();
    let runtime = Docker::new(dir.path().join("scratch")).with_link_ports(ANY_PORT);
    let id = apps_control::model::random(10).to_lowercase();
    let (project, service, tag) = (format!("prj_{id}"), format!("svc_{id}"), format!("roll-apps-{id}:1"));
    struct Gone(String, String, std::path::PathBuf);
    impl Drop for Gone {
        fn drop(&mut self) {
            let docker = |args: &[&str]| drop(std::process::Command::new("docker").args(args).output());
            docker(&["image", "rm", &self.0]);
            docker(&["buildx", "rm", "-f", &apps_control::runtime::docker::open_builder_name(&self.1)]);
            drop_build_relay(&self.2);
        }
    }
    let _gone = Gone(tag.clone(), project.clone(), dir.path().join("scratch"));
    let egress = runtime.open_build_egress(&project).await.unwrap().expect("egress proxies with this Docker");
    let cache = LayerCache::new(st.control(), st.s3.clone());
    let tree = tempfile::tempdir().unwrap();
    // A base image and a package download (through the build's proxy), as a small Python app's.
    std::fs::write(tree.path().join("Dockerfile"), "FROM python:3.13-slim\nRUN pip install --no-cache-dir requests==2.32.3\nRUN python -c 'import requests; print(requests.__version__)' > /version\n").unwrap();
    let builder = DockerBuilder::new(1);
    let hub = apps_control::logs::LogHub::new(None);
    let mut n = 0;
    let mut build = async |remote: bool| -> (Duration, String, Vec<String>) {
        let remote_layers = match remote {
            true => {
                let mut grant = cache.grant(&project, Duration::from_secs(900)).await.unwrap();
                let (endpoint, direct) = runtime.reach_from_build(&egress, &grant.endpoint).await.unwrap();
                grant.endpoint = endpoint;
                let (import, export) = apps_control::deploy::layer_manifests(&service, "production", false);
                Some(RemoteLayers { grant, direct, import, export })
            }
            false => None,
        };
        let secrets = remote_layers.as_ref().map(|r| r.grant.secrets()).unwrap_or_default();
        let job = BuildJob {
            service: service.clone(),
            deployment: "dep_1".into(),
            context: tree.path().to_path_buf(),
            dockerfile: "Dockerfile".into(),
            tag: tag.clone(),
            cpu: 1.0,
            memory_mb: 1024,
            timeout: Duration::from_secs(600),
            env: Vec::new(),
            env_hash: String::new(),
            own_dockerfile: true,
            no_cache: false,
            target: None,
            layers: None,
            egress: Some(egress.clone()),
            priority: true,
            remote_layers,
        };
        n += 1;
        let key = format!("b{n}");
        let began = Instant::now();
        let built = builder.build(&job, &hub.sink(&key, apps_control::logs::Stream::Build), Default::default()).await;
        let took = began.elapsed();
        let log: String = hub.tail(&key, 2000, None).await.into_iter().map(|l| l.text + "\n").collect();
        assert_eq!(built.ok().map(|b| b.image).as_deref(), Some(tag.as_str()), "{log}");
        // The session never shows in what BuildKit printed.
        assert!(secrets.iter().all(|s| !log.contains(s.as_str())), "a credential in the build's log");
        (took, log, secrets)
    };
    // Another node: a builder that never built this project, and no image of it.
    let fresh = async || {
        let _ = docker(&["buildx", "rm", "-f", &egress.builder]).await;
        let _ = docker(&["image", "rm", &tag]).await;
    };
    let cached = |log: &str| log.lines().filter(|l| l.trim_end().ends_with(" CACHED")).count();
    fresh().await;
    let (none, log, _) = build(false).await;
    assert!(cached(&log) == 0 && log.contains("Collecting requests"), "a new builder has nothing cached: {log}");
    fresh().await;
    let (writing, _, _) = build(true).await;
    let held = cache.objects(&project).await.unwrap().0;
    assert!(held.iter().any(|o| o.key == format!("{project}/manifests/{service}.production")) && held.iter().any(|o| o.key.starts_with(&format!("{project}/blobs/"))), "{held:?}");
    // Past any bound, what a build in progress imports stays whole: the layers its manifests
    // name, as BuildKit wrote them, are every layer there.
    let reading = apps_control::layer_cache::Use { reading: apps_control::deploy::layer_manifests(&service, "production", false).0.into_iter().collect(), ..Default::default() };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    LayerCache::new(st.control(), st.s3.clone()).with_max_bytes(1).evict(&project, now, &reading).await.unwrap();
    assert_eq!(cache.objects(&project).await.unwrap().0, held, "a build's manifests and layers stay");
    fresh().await;
    let (warm, log, secrets) = build(true).await;
    // The download step's result comes from roll storage (its last step's layers too, pulled
    // from there rather than run): nothing is fetched from the package index.
    assert!(cached(&log) >= 1 && !log.contains("Collecting requests"), "the steps read from roll storage on a new builder: {log}");
    // Nor in what BuildKit keeps of its builds (its history, which `buildx history` reads).
    let kept = tempfile::tempdir().unwrap();
    let history = kept.path().join("history.db");
    docker(&["cp", &format!("buildx_buildkit_{}0:/var/lib/buildkit/history.db", egress.builder), &history.to_string_lossy()]).await.unwrap();
    let history = std::fs::read(&history).unwrap();
    assert!(!history.is_empty() && secrets.iter().all(|s| !history.windows(s.len()).any(|w| w == s.as_bytes())), "a credential in BuildKit's history");
    // A later build's session is the one BuildKit uses: every earlier one revoked, its manifest
    // is still written.
    let manifest = format!("{project}/manifests/{service}");
    let written = async || cache.objects(&project).await.unwrap().0.into_iter().find(|o| o.key == manifest).map(|o| o.modified).unwrap_or(0);
    let before = written().await;
    let (status, v) = st.control().call("POST", &format!("/v1/storage/roles/{}/revoke", apps_control::layer_cache::ROLE), None).await.unwrap();
    assert_eq!(status, 200, "{v}");
    tokio::time::sleep(Duration::from_millis(20)).await;
    let (local, _, _) = build(true).await;
    assert!(written().await > before, "the last build wrote its manifest with its own session");
    let mb = held.iter().map(|o| o.size).sum::<u64>() as f64 / 1e6;
    eprintln!(
        "MEASURED a first build on a new builder: {:.1} s with no cache, {:.1} s writing the cache ({mb:.0} MB in roll storage), {:.1} s with the cache warm in roll storage; {:.1} s again on that builder",
        none.as_secs_f64(),
        writing.as_secs_f64(),
        warm.as_secs_f64(),
        local.as_secs_f64()
    );
}
