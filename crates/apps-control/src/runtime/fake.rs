//! Instances as HTTP servers in this process, for tests: deterministic, no Docker.
//!
//! A fake instance answers every request with JSON naming its instance, deployment and the
//! path, plus the variables listed in `FAKE_ECHO` (comma-separated). Settings through its
//! variables: `FAKE_UNHEALTHY=1` answers 500 on every path, `FAKE_BOOT_MS` delays its first
//! answer, `FAKE_SLOW_MS` delays every answer (requests pile up; one still waiting when the instance
//! stops answers 502, as a killed process's would; `/sleep/<ms>` is one such request), `FAKE_MISSING=<prefix>` answers
//! 404 for paths under it, `FAKE_CACHE=<value>` answers with it as `Cache-Control` (and `Cache-Tag: <the path's first
//! segment>, all`), logs a pushed record's `ce-id` (`got event <id> (try <n>, <type>)`), with `FAKE_LOG_AUTH` logs a
//! request's bearer (`bearer <path> <token>`), and counts
//! the requests it answers at `/count`, `FAKE_EXIT=<code>` makes it a
//! job that exits with that code (cron runs, workers). The fake builder fails a build whose tree
//! has a file `FAIL_BUILD`, and takes as many milliseconds as a file `SLOW_BUILD` says. An
//! instance of an image built from a stdio MCP server's tree (a Dockerfile with roll's bridge,
//! `apps_build::mcp_stdio`) answers MCP on `/mcp` instead, as the bridge would: one tool, `echo`,
//! and a 401 for a request without the instance's `ROLL_BRIDGE_TOKEN` as its bearer. An npm
//! package's build records what it installed as roll's does (`/roll/packages`): the tree's
//! `package-lock.json` when it has one (`npm ci`), else a lockfile of the named package and
//! [`Fake::mcp_resolves`] (`npm install`), the named package with provenance. One built
//! from a Dockerfile with the line `# fake: mcp-http` is a Streamable-HTTP MCP server of the
//! tenant's own, the same on `/mcp` with its `MCP_TOKEN` variable as the bearer it takes.

use super::{BuildJob, Builder, InstanceSpec, Runtime, Usage};
use crate::logs::LogSink;
use async_trait::async_trait;
use axum::extract::Request;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FakeState {
    Created,
    Running,
    Paused,
    Stopped,
}

struct FakeInstance {
    spec: InstanceSpec,
    state: FakeState,
    server: Option<tokio::task::JoinHandle<()>>,
    exited: watch::Sender<Option<i32>>,
    /// Stopped: its requests in flight fail, as a killed process's do.
    killed: tokio_util::sync::CancellationToken,
    /// Where it answers while running.
    addr: Option<SocketAddr>,
    /// Where its other ports answer ([`InstanceSpec::ports`]), while running.
    extra: HashMap<u16, SocketAddr>,
    /// A UDP service's port (`InstanceSpec::udp`): an echo that answers each datagram with
    /// `<instance> <datagram>`, while running.
    udp: Option<SocketAddr>,
    /// When its process last started (unix ms), as `docker inspect`'s `State.StartedAt` says;
    /// [`Fake::age`] moves it back.
    started_at: Option<i64>,
}

/// A build's layer cache as the fake saw it: its prefix and the manifests it writes.
pub type BuiltLayers = (String, Vec<String>);

#[derive(Default)]
pub struct Counts {
    pub creates: AtomicU64,
    pub starts: AtomicU64,
    pub suspends: AtomicU64,
    pub resumes: AtomicU64,
    pub stops: AtomicU64,
    pub pulls: AtomicU64,
    pub builds: AtomicU64,
}

/// A command run with values in its environment: the container, the command, its environment.
pub type RunWithEnv = (String, String, Vec<(String, String)>);

#[derive(Default)]
pub struct Fake {
    /// One runtime for several nodes (as Fargate is): `shares_instances`.
    pub shared: std::sync::atomic::AtomicBool,
    instances: Mutex<HashMap<String, FakeInstance>>,
    networks: Mutex<Vec<String>>,
    /// Networks made with no route out, and the egress proxies asked for (network, hosts).
    closed: Mutex<Vec<String>>,
    pub proxies: Mutex<Vec<(String, Vec<String>)>>,
    /// What the egress proxies say they refused ([`Fake::refuse`]).
    refused: Mutex<Vec<super::egress::Refused>>,
    /// Tars written into instances (`copy_to`), by instance and directory, read back as they were.
    copied: Mutex<HashMap<(String, String), Vec<u8>>>,
    /// What a volume reports it takes, over its contents' length ([`Fake::set_volume_used`]).
    volume_used: Mutex<HashMap<String, u64>>,
    pub counts: Counts,
    /// Who the last pull logged in as (a private registry).
    pub pulled_as: Mutex<Option<String>>,
    /// Each build's `no_cache` and its Dockerfile, in order.
    pub built: Mutex<Vec<(bool, String)>>,
    /// Each build's variables' names, in order.
    pub build_vars: Mutex<Vec<Vec<String>>>,
    /// Each build's closed network, in order (none: the default one).
    pub build_networks: Mutex<Vec<Option<String>>>,
    /// Each build's CPUs and memory (`build.size`), in order.
    pub build_sizes: Mutex<Vec<(f64, u32)>>,
    /// Each build's layer cache in roll storage, in order.
    pub build_layers: Mutex<Vec<Option<BuiltLayers>>>,
    /// Each build's context's files (paths under it), in order.
    pub build_trees: Mutex<Vec<Vec<String>>>,
    /// Each build's small files' contents by path (at most 4 KiB each), in order.
    pub build_files: Mutex<Vec<std::collections::HashMap<String, String>>>,
    /// Each instance made with its own command (a job, a run): the command, its CPUs and memory.
    pub commands_made: Mutex<Vec<(String, f64, u32)>>,
    /// Each command run in a container without a terminal (`exec_output`): the container, the command.
    pub commands_run: Mutex<Vec<(String, String)>>,
    /// Each command run with values in its environment (`exec_output_env`): the container, the
    /// command, its environment. It answers as `exec_output` does.
    pub commands_env: Mutex<Vec<RunWithEnv>>,
    /// What a command containing the first part answers instead (a template's client's output).
    pub exec_answers: Mutex<Vec<(String, super::ExecOutput)>>,
    /// Streamed commands' exit codes ([`Runtime::exec`]), by exec id, once they've exited.
    exits: Arc<Mutex<HashMap<String, i32>>>,
    /// Signals sent to shells and streamed commands ([`Runtime::exec_signal`]), by exec id.
    pub signals: Mutex<Vec<(String, super::ExecSignal)>>,
    /// Streamed `sleep`s, which end only when signalled: what ends them, by exec id.
    sleepers: Arc<Mutex<HashMap<String, tokio::sync::oneshot::Sender<i32>>>>,
    /// Where a browser check's page is loaded (the apps listener's router; `crate::browser`): its
    /// runner, faked, GETs the check's URL there with the run's token, then fails if the script
    /// says `throw`, saying the rest of that line.
    pub check_pages: Mutex<Option<axum::Router>>,
    /// A data copy's tools, faked (`crate::data_copy`): each container they were run as (the
    /// look, then the copy), how many tables the target has (one that isn't empty is refused
    /// unless the copy says to go on), and the source's extensions as the look says them (name,
    /// schema, the objects of the source's own in that schema).
    pub copies: Mutex<Vec<InstanceSpec>>,
    pub copy_target_tables: AtomicU64,
    pub copy_source_extensions: Mutex<Vec<(String, String, u64)>>,
    /// A followed copy's source: its `wal_level` (empty: `logical`).
    pub copy_source_wal: Mutex<String>,
    /// A followed copy's source moves on after a cutover's drain (something still writes to it).
    pub copy_source_moves: std::sync::atomic::AtomicBool,
    /// A followed copy's source's WAL moves after a cutover's drain with nothing writing (the
    /// server's own records: no transaction id taken).
    pub copy_source_wal_only: std::sync::atomic::AtomicBool,
    /// A followed copy's source can't be reached to drop its slot (it's gone).
    pub copy_source_gone: std::sync::atomic::AtomicBool,
    /// Each closed network's interception: whether its egress proxies have one.
    pub intercepted: Mutex<std::collections::HashMap<String, bool>>,
    /// Each `dial` to another port of an instance: the instance and the port.
    pub dialed: Mutex<Vec<(String, u16)>>,
    /// Images whose cosign signature verifies, by name (without the digest), and with which key.
    pub signatures: Mutex<std::collections::HashMap<String, usize>>,
    /// Private networks' peers as they run now, by name.
    pub peers: Mutex<std::collections::HashMap<String, super::PeerSpec>>,
    /// Each closed network's interception as its proxies have it now (which CA they serve).
    pub interceptions: Mutex<std::collections::HashMap<String, std::sync::Arc<dyn roll_intercept::Interception>>>,
    /// The manifests of the image archives it loaded.
    pub loaded: Mutex<Vec<String>>,
    /// Images removed ([`Builder::remove_image`]).
    pub removed: Mutex<Vec<String>>,
    /// Projects whose builders went ([`Runtime::remove_build_egress`]).
    pub builders_removed: Mutex<Vec<String>>,
    /// Images that answer MCP ([`serve_mcp`]), and the variable their bearer is in: roll's MCP
    /// bridge's (`ROLL_BRIDGE_TOKEN`), or a tenant's own HTTP server's (`MCP_TOKEN`).
    mcp_images: Mutex<HashMap<String, &'static str>>,
    /// Whether each request to such an instance carried its bearer, in order.
    pub mcp_bearers: Arc<Mutex<Vec<bool>>>,
    /// How many reads of what a build recorded (`/roll/packages`) answer 401 next, whatever
    /// bearer they carry: an instance that doesn't hold the gateway's bearers.
    pub mcp_record_refusals: Arc<Mutex<usize>>,
    /// What an npm package's fresh resolve installs besides it, `(name, version)`: what the
    /// registry would answer now.
    pub mcp_resolves: Mutex<Vec<(String, String)>>,
    /// What each such image's build recorded it installed, by tag.
    mcp_records: Mutex<HashMap<String, String>>,
    /// Instances that answer 500 from now on (a running app that broke: [`Fake::sicken`]).
    sick: Arc<Mutex<std::collections::HashSet<String>>>,
    /// Instances the kernel killed for their memory ([`Fake::oom`]).
    oom: Mutex<std::collections::HashSet<String>>,
    /// Instances busy at this share of their CPU ([`Fake::set_busy`]), from when it was set.
    busy: Mutex<HashMap<String, (f64, std::time::Instant)>>,
    /// CPU seconds instances have used beyond that ([`Fake::add_cpu`]).
    cpu_used: Mutex<HashMap<String, f64>>,
    /// Instances whose health command fails from now on ([`Fake::fail_health`]).
    failing: Mutex<std::collections::HashSet<String>>,
    /// Memory an instance says it uses ([`Fake::set_memory`]; else 64 MiB).
    memory: Mutex<HashMap<String, u64>>,
    /// Volumes' contents (what a backup reads and a restore writes).
    volumes: Mutex<HashMap<String, Vec<u8>>>,
    /// Volumes something else holds: removing them fails ([`Fake::hold_volume`]).
    held_volumes: Mutex<std::collections::HashSet<String>>,
    /// What a tag points at in its registry ([`Fake::move_tag`]); zeros when unset.
    tags: Mutex<HashMap<String, String>>,
    /// Connections each instance's network accepted, and how many are open from other services
    /// ([`Fake::connect`], [`Fake::set_private`]).
    accepted: Mutex<HashMap<String, (u64, u32)>>,
    /// Lines a test adds to the fake site's `_redirects` (an origin it serves, say).
    pub site_redirects: Mutex<String>,
    /// What a scan of any image finds; None: this builder doesn't scan. Each scan is counted.
    pub scan_findings: Mutex<Option<Vec<crate::model::Vulnerability>>>,
    pub scans: std::sync::atomic::AtomicUsize,
    /// Links reached as Docker's are ([`Fake::use_links`]); none: URLs as they are.
    links: Mutex<Option<Arc<super::links::Links>>>,
    /// What each instance's network counted from its peers ([`Fake::set_flows`]), and who holds
    /// each address on each network ([`Fake::set_address`]).
    flows: Mutex<HashMap<String, Vec<super::flows::PeerFlow>>>,
    addresses: Mutex<HashMap<String, super::AddressMap>>,
}

impl Fake {
    pub fn new() -> Arc<Fake> {
        Arc::new(Fake::default())
    }

    /// What an npm package's build in `context` records it installed (roll's
    /// `roll-mcp-packages.js`): the tree's lockfile, or a fresh resolve's.
    fn npm_record(&self, context: &std::path::Path) -> Option<String> {
        use serde_json::{Value, json};
        let pkg: Value = serde_json::from_str(&std::fs::read_to_string(context.join("package.json")).ok()?).ok()?;
        let (name, version) = pkg["dependencies"].as_object()?.iter().next().map(|(n, v)| (n.clone(), v.as_str().unwrap_or_default().to_string()))?;
        let lock = match std::fs::read_to_string(context.join("package-lock.json")) {
            Ok(kept) => kept,
            Err(_) => {
                let mut packages = serde_json::Map::new();
                packages.insert(String::new(), json!({ "name": "roll-mcp-server", "dependencies": { &name: &version } }));
                for (n, v) in std::iter::once((name.clone(), version.clone())).chain(self.mcp_resolves.lock().iter().cloned()) {
                    packages.insert(format!("node_modules/{n}"), json!({ "version": v, "integrity": format!("sha512-fake-{n}-{v}") }));
                }
                json!({ "name": "roll-mcp-server", "lockfileVersion": 3, "requires": true, "packages": packages }).to_string()
            }
        };
        Some(json!({ "manager": "npm", "lock": lock, "provenance": { format!("{name}@{version}"): true }, "missing_signatures": [] }).to_string())
    }

    /// URLs reached through `links` from now on, as the Docker runtime reaches them (sockets
    /// served for the ports they name).
    pub fn use_links(&self, links: super::links::Links) {
        *self.links.lock() = Some(Arc::new(links));
    }

    /// `name` uses `share` of its CPU from now on (its usage's CPU time grows at that rate).
    pub fn set_busy(&self, name: &str, share: f64) {
        self.busy.lock().insert(name.to_string(), (share, std::time::Instant::now()));
    }

    /// `name` has used `seconds` more of CPU time: a test's own measure between two ticks it
    /// times itself ([`crate::live::EnvLive::tick_at`]), where `set_busy` follows the clock.
    pub fn add_cpu(&self, name: &str, seconds: f64) {
        *self.cpu_used.lock().entry(name.to_string()).or_default() += seconds;
    }

    /// Instance `name`'s health command fails from now on (a consumer that hung), until it starts
    /// again.
    pub fn fail_health(&self, name: &str) {
        self.failing.lock().insert(name.to_string());
    }

    /// Instance `name` uses this many bytes of memory from now on.
    pub fn set_memory(&self, name: &str, bytes: u64) {
        self.memory.lock().insert(name.to_string(), bytes);
    }

    /// Another service connects to `name`'s port while it sleeps (what Docker counts in its
    /// sandbox).
    pub fn connect(&self, name: &str) {
        self.accepted.lock().entry(name.to_string()).or_default().0 += 1;
    }

    /// `n` connections from other services are open to `name` now.
    pub fn set_private(&self, name: &str, n: u32) {
        self.accepted.lock().entry(name.to_string()).or_default().1 = n;
    }

    /// What `name`'s network has counted from each peer so far (cumulative, as a sandbox's
    /// counter says it).
    pub fn set_flows(&self, name: &str, flows: Vec<super::flows::PeerFlow>) {
        self.flows.lock().insert(name.to_string(), flows);
    }

    /// `ip` on `network` is an instance of `service`'s environment `env`.
    pub fn set_address(&self, network: &str, ip: std::net::IpAddr, service: &str, env: &str) {
        self.addresses.lock().entry(network.to_string()).or_default().insert(ip, (service.to_string(), env.to_string()));
    }

    pub fn state(&self, name: &str) -> Option<FakeState> {
        self.instances.lock().get(name).map(|i| i.state)
    }

    /// What instance `name` was made from.
    pub fn spec(&self, name: &str) -> Option<InstanceSpec> {
        self.instances.lock().get(name).map(|i| i.spec.clone())
    }

    /// Instances (name, deployment, state) of a service, by name.
    pub fn instances(&self, service: &str) -> Vec<(String, String, FakeState)> {
        let mut v: Vec<_> = self.instances.lock().values().filter(|i| i.spec.service == service).map(|i| (i.spec.name.clone(), i.spec.deployment.clone(), i.state)).collect();
        v.sort();
        v
    }

    /// Make `service`'s instances' processes look started `d` earlier than they were (what a
    /// restarted rolld reads when it adopts them).
    pub fn age(&self, service: &str, d: Duration) {
        for i in self.instances.lock().values_mut().filter(|i| i.spec.service == service) {
            if let Some(t) = i.started_at.as_mut() {
                *t -= d.as_millis() as i64;
            }
        }
    }

    /// The app breaks while it runs: every path answers 500 from now on, its port still open.
    pub fn sicken(&self, name: &str) {
        self.sick.lock().insert(name.to_string());
    }

    /// Someone pushed `image`'s tag again: it points at `digest` (`sha256:…`) now.
    pub fn move_tag(&self, image: &str, digest: &str) {
        self.tags.lock().insert(image.to_string(), digest.to_string());
    }

    fn pinned(&self, image: &str) -> String {
        if image.contains('@') {
            return image.to_string();
        }
        let digest = self.tags.lock().get(image).cloned().unwrap_or_else(|| format!("sha256:{}", "0".repeat(64)));
        format!("{image}@{digest}")
    }

    /// Something outside roll apps mounts volume `name` (`on`), so removing it fails; or not.
    pub fn hold_volume(&self, name: &str, on: bool) {
        let mut held = self.held_volumes.lock();
        if on {
            held.insert(name.to_string());
        } else {
            held.remove(name);
        }
    }

    /// What a volume holds, as the app wrote it.
    pub fn put_volume(&self, name: &str, data: &[u8]) {
        self.volumes.lock().insert(name.to_string(), data.to_vec());
    }

    /// `name` reports `bytes` used, whatever it holds (a full disk without writing one).
    pub fn set_volume_used(&self, name: &str, bytes: u64) {
        self.volume_used.lock().insert(name.to_string(), bytes);
    }

    pub fn volume(&self, name: &str) -> Option<Vec<u8>> {
        self.volumes.lock().get(name).cloned()
    }

    /// The kernel kills it for its memory limit: [`Fake::crash`], reported as out of memory.
    pub fn oom(&self, name: &str) {
        self.oom.lock().insert(name.to_string());
        self.crash(name);
    }

    /// The process ends by itself with `code` (0: done with its work). Only `code` is said: a
    /// waiter never reads a crash's 137 first.
    pub fn exit(&self, name: &str, code: i32) {
        self.end(name, code);
    }

    /// The process dies on its own (killed, out of memory): its port stops answering.
    pub fn crash(&self, name: &str) {
        self.end(name, 137);
    }

    fn end(&self, name: &str, code: i32) {
        if let Some(i) = self.instances.lock().get_mut(name) {
            if let Some(s) = i.server.take() {
                s.abort();
            }
            i.killed.cancel();
            i.state = FakeState::Stopped;
            i.exited.send_replace(Some(code));
        }
    }

    /// Its port stops answering and roll isn't told (no exit to wait on, still running to the
    /// runtime's eye): what a request finds before the runtime notices a kill.
    pub fn vanish(&self, name: &str) {
        if let Some(i) = self.instances.lock().get_mut(name) {
            if let Some(s) = i.server.take() {
                s.abort();
            }
            i.killed.cancel();
        }
    }

    pub fn networks(&self) -> Vec<String> {
        self.networks.lock().clone()
    }

    /// The networks made with no route out.
    pub fn closed_networks(&self) -> Vec<String> {
        self.closed.lock().clone()
    }

    /// An egress proxy refused `host` (as one would, an instance having tried it).
    pub fn refuse(&self, host: &str, private: bool) {
        self.refused.lock().push(super::egress::Refused { host: host.to_string(), private });
    }

    pub fn count(c: &AtomicU64) -> u64 {
        c.load(Ordering::SeqCst)
    }
}

/// One pixel, as a PNG.
pub const PICTURE: &[u8] = b"\x89PNG\x0d\x0a\x1a\x0a\x00\x00\x00\x0dIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x02\x00\x00\x00\x90wS\xde\x00\x00\x00\x0cIDATx\x9ccph8\x00\x00\x02\x84\x01\x81&\x97\xa7+\x00\x00\x00\x00IEND\xaeB`\x82";

fn var<'a>(spec: &'a InstanceSpec, k: &str) -> Option<&'a str> {
    spec.vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
}

async fn serve(spec: InstanceSpec, listener: tokio::net::TcpListener, log: LogSink, sick: Arc<Mutex<std::collections::HashSet<String>>>, killed: tokio_util::sync::CancellationToken) {
    let unhealthy = var(&spec, "FAKE_UNHEALTHY") == Some("1");
    let boot = var(&spec, "FAKE_BOOT_MS").and_then(|v| v.parse().ok()).map(Duration::from_millis);
    let slow = var(&spec, "FAKE_SLOW_MS").and_then(|v| v.parse().ok()).map(Duration::from_millis);
    let missing = var(&spec, "FAKE_MISSING").map(str::to_string);
    let cache = var(&spec, "FAKE_CACHE").and_then(|v| axum::http::HeaderValue::from_str(v).ok());
    let log_auth = var(&spec, "FAKE_LOG_AUTH").is_some();
    let guarded = var(&spec, "FAKE_GUARD").is_some();
    let answered = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let asked: Arc<Mutex<HashMap<String, u64>>> = Arc::default();
    let echo: Vec<(String, String)> = var(&spec, "FAKE_ECHO")
        .map(|names| names.split(',').filter_map(|n| var(&spec, n).map(|v| (n.to_string(), v.to_string()))).collect())
        .unwrap_or_default();
    if let Some(b) = boot {
        tokio::time::sleep(b).await;
    }
    log.line(format!("listening on {}", spec.port.unwrap_or(0)));
    let (name, dep, kill, port) = (spec.name.clone(), spec.deployment.clone(), killed.clone(), spec.port);
    let app = axum::Router::new().fallback(move |req: Request| {
        let (name, dep, echo, sick, missing, killed, cache, answered, asked, out) = (name.clone(), dep.clone(), echo.clone(), sick.clone(), missing.clone(), kill.clone(), cache.clone(), answered.clone(), asked.clone(), log.clone());
        async move {
            use axum::response::IntoResponse;
            // `FAKE_LOG_AUTH`: the bearer a request carried, said (`bearer <path> <token>`).
            if let Some(b) = req.headers().get("authorization").and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer ")).filter(|_| log_auth) {
                out.line(format!("bearer {} {b}", req.uri().path()));
            }
            // A pushed record (a CloudEvent): said in its output, as an app would log it.
            if let Some(id) = req.headers().get("ce-id").and_then(|v| v.to_str().ok()) {
                let attempt = req.headers().get("ce-rollattempt").and_then(|v| v.to_str().ok()).unwrap_or("");
                out.line(format!("got event {id} (try {attempt}, {})", req.headers().get("ce-type").and_then(|v| v.to_str().ok()).unwrap_or("")));
            }
            // A Prometheus endpoint, as a client library serves one.
            if req.uri().path() == "/metrics" {
                let n = answered.load(std::sync::atomic::Ordering::SeqCst);
                return format!("# TYPE fake_requests_total counter\nfake_requests_total{{route=\"/\"}} {n}\n# TYPE fake_queue_depth gauge\nfake_queue_depth 3\n").into_response();
            }
            // `/count?of=<path>`: how often that one was asked for.
            if req.uri().path() == "/count"
                && let Some(of) = req.uri().query().and_then(|q| q.strip_prefix("of="))
            {
                return asked.lock().get(of).copied().unwrap_or(0).to_string().into_response();
            }
            *asked.lock().entry(req.uri().path().to_string()).or_default() += 1;
            if req.uri().path() == "/count" {
                return answered.load(std::sync::atomic::Ordering::SeqCst).to_string().into_response();
            }
            // `/echo`: the request as it came (a function's "Send a request").
            if req.uri().path() == "/echo" {
                let (method, query, test) = (req.method().to_string(), req.uri().query().map(str::to_string), req.headers().get("x-test").and_then(|v| v.to_str().ok()).map(str::to_string));
                let body = axum::body::to_bytes(req.into_body(), 1 << 20).await.unwrap_or_default();
                return (axum::http::StatusCode::CREATED, [("x-echo", "1")], axum::Json(serde_json::json!({ "method": method, "query": query, "x_test": test, "body": String::from_utf8_lossy(&body) }))).into_response();
            }
            // `/timed`: an app's own Server-Timing and Timing-Allow-Origin.
            if req.uri().path() == "/timed" {
                return ([("server-timing", "db;dur=3"), ("timing-allow-origin", "https://partner.example")], "timed").into_response();
            }
            // `/oauth/login`: a sign-in's redirect to a provider, with a header and a body of its own.
            if req.uri().path() == "/oauth/login" {
                return (axum::http::StatusCode::FOUND, [(axum::http::header::LOCATION, "https://accounts.google.com/o/oauth2/v2/auth?client_id=c&state=app-1"), (axum::http::header::HeaderName::from_static("x-app"), "kept")], "to the provider").into_response();
            }
            answered.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if missing.as_deref().is_some_and(|m| req.uri().path().starts_with(m)) {
                return (axum::http::StatusCode::NOT_FOUND, axum::Json(serde_json::json!({ "path": req.uri().path() }))).into_response();
            }
            // `/drip/<ms>`: an answer that comes in twenty pieces over that long.
            if let Some(ms) = req.uri().path().strip_prefix("/drip/").and_then(|ms| ms.parse::<u64>().ok()) {
                let pieces = futures::stream::unfold(0u8, move |n| async move {
                    if n == 20 {
                        return None;
                    }
                    tokio::time::sleep(Duration::from_millis(ms / 20)).await;
                    Some((Ok::<_, std::convert::Infallible>(bytes::Bytes::from(format!("{n} "))), n + 1))
                });
                return axum::response::Response::new(axum::body::Body::from_stream(pieces));
            }
            // `/pictures/<n>`: a picture, each of other bytes.
            if let Some(n) = req.uri().path().strip_prefix("/pictures/") {
                return ([(axum::http::header::CONTENT_TYPE, "image/png")], [PICTURE, n.as_bytes()].concat()).into_response();
            }
            // `/portraits/<n>`: a picture of its asker's own (their cookie and credential are in its bytes, as the address is). `?h=<name>: <value>`
            // are its headers. And an edge function's (`/.roll/edge/<name>`) with `FAKE_GUARD`: for who has the cookie `let=in`.
            let guards = guarded && req.uri().path().starts_with("/.roll/edge/");
            if guards || req.uri().path().starts_with("/portraits/") {
                let said = |h: &str| req.headers().get(h).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                let who = said("cookie") + &said("authorization");
                if guards && !who.contains("let=in") {
                    return axum::http::StatusCode::FORBIDDEN.into_response();
                }
                let mut r = ([(axum::http::header::CONTENT_TYPE, "image/png")], [PICTURE, req.uri().to_string().as_bytes(), who.as_bytes()].concat()).into_response();
                let asked = req.uri().query().unwrap_or(if guards { "h=cache-control:public" } else { "" });
                for (k, v) in url::form_urlencoded::parse(asked.as_bytes()).filter(|(k, _)| k == "h").filter_map(|(_, h)| h.split_once(':').map(|(k, v)| (k.to_string(), v.trim().to_string()))) {
                    r.headers_mut().append(axum::http::HeaderName::from_bytes(k.as_bytes()).expect("a name"), axum::http::HeaderValue::from_str(&v).expect("a value"));
                }
                return r;
            }
            // `/breaks`: an answer that breaks off a moment after its first piece.
            if req.uri().path() == "/breaks" {
                let pieces = futures::stream::unfold(0u8, |n| async move {
                    if n == 0 {
                        return Some((Ok(bytes::Bytes::from_static(b"the first piece")), 1));
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    Some((Err(std::io::Error::other("gone")), n + 1))
                });
                return axum::response::Response::new(axum::body::Body::from_stream(pieces));
            }
            // `/ws`: a WebSocket that says everything back.
            if req.uri().path() == "/ws" {
                use axum::extract::{FromRequest, WebSocketUpgrade};
                return match WebSocketUpgrade::from_request(req, &()).await {
                    Ok(up) => up.on_upgrade(|mut s| async move {
                        while let Some(Ok(m)) = s.recv().await {
                            if s.send(m).await.is_err() {
                                return;
                            }
                        }
                    }),
                    Err(e) => e.into_response(),
                };
            }
            // `/says/<status>`: that status, marked as if a node of roll had said it.
            if let Some(status) = req.uri().path().strip_prefix("/says/").and_then(|s| s.parse::<u16>().ok()).and_then(|s| axum::http::StatusCode::from_u16(s).ok()) {
                return (status, [("x-roll-code-unavailable", "10")], "the app's own").into_response();
            }
            if req.uri().path() == "/page" {
                return ([(axum::http::header::CONTENT_TYPE, "text/html")], format!("<html><head><title>{dep}</title></head><body><h1>{dep}</h1></body></html>")).into_response();
            }
            // gRPC's health service (grpc.health.v1): SERVING, or NOT_SERVING while it's unhealthy.
            if req.uri().path() == "/grpc.health.v1.Health/Check" {
                let status = if unhealthy || sick.lock().contains(&name) { 2u8 } else { 1 };
                let mut t = axum::http::HeaderMap::new();
                t.insert("grpc-status", axum::http::HeaderValue::from_static("0"));
                let frame = bytes::Bytes::from(vec![0, 0, 0, 0, 2, 0x08, status]);
                let frames = futures::stream::iter([Ok::<_, std::convert::Infallible>(hyper::body::Frame::data(frame)), Ok(hyper::body::Frame::trailers(t))]);
                let mut r = axum::response::Response::new(axum::body::Body::new(http_body_util::StreamBody::new(frames)));
                r.headers_mut().insert(axum::http::header::CONTENT_TYPE, axum::http::HeaderValue::from_static("application/grpc"));
                return r;
            }
            // As a gRPC server answers: data, then its status in a trailer.
            if req.uri().path() == "/trailers" {
                let mut t = axum::http::HeaderMap::new();
                t.insert("grpc-status", axum::http::HeaderValue::from_static("0"));
                let frames = futures::stream::iter([Ok::<_, std::convert::Infallible>(hyper::body::Frame::data(bytes::Bytes::from_static(b"ok"))), Ok(hyper::body::Frame::trailers(t))]);
                return axum::response::Response::new(axum::body::Body::new(http_body_util::StreamBody::new(frames)));
            }
            // `/sleep/<ms>`: one slow request (a long upload, a report) on a quick app.
            let slow = req.uri().path().strip_prefix("/sleep/").and_then(|ms| ms.parse().ok()).map(Duration::from_millis).or(slow);
            if let Some(s) = slow {
                tokio::select! {
                    _ = tokio::time::sleep(s) => {}
                    _ = killed.cancelled() => return (axum::http::StatusCode::BAD_GATEWAY, "killed mid-request").into_response(),
                }
            }
            let status = if unhealthy || sick.lock().contains(&name) { axum::http::StatusCode::INTERNAL_SERVER_ERROR } else { axum::http::StatusCode::OK };
            let vars: serde_json::Map<String, serde_json::Value> = echo.into_iter().map(|(k, v)| (k, v.into())).collect();
            let host = req.headers().get("x-forwarded-host").and_then(|h| h.to_str().ok()).unwrap_or("").to_string();
            let cookie = req.headers().get("cookie").and_then(|h| h.to_str().ok()).unwrap_or("").to_string();
            let version = format!("{:?}", req.version());
            let te = req.headers().get("te").and_then(|h| h.to_str().ok()).unwrap_or("").to_string();
            let traceparent = req.headers().get("traceparent").and_then(|h| h.to_str().ok()).unwrap_or("").to_string();
            let request_start = req.headers().get("x-request-start").and_then(|h| h.to_str().ok()).unwrap_or("").to_string();
            // What roll hands an edge function (`crate::edge`).
            let edge: serde_json::Map<String, serde_json::Value> = ["x-edge-path", "x-edge-next"].iter().filter_map(|h| Some((h.to_string(), req.headers().get(*h)?.to_str().ok()?.into()))).collect();
            let mut r = (status, axum::Json(serde_json::json!({ "instance": name, "deployment": dep, "port": port, "path": req.uri().path(), "query": req.uri().query(), "vars": vars, "forwarded_host": host, "cookie": cookie, "version": version, "te": te, "traceparent": traceparent, "edge": edge, "request_start": request_start, "visitor": req.headers().get("x-roll-visitor").and_then(|v| v.to_str().ok()), "visitor_jwt": req.headers().get("x-roll-visitor-jwt").and_then(|v| v.to_str().ok()), "saw_oidc": req.headers().contains_key("x-roll-preview-oidc") }))).into_response();
            if let Some(c) = cache {
                r.headers_mut().insert(axum::http::header::CACHE_CONTROL, c);
                let seg = req.uri().path().trim_start_matches('/').split('/').next().unwrap_or("").to_string();
                if let Ok(t) = axum::http::HeaderValue::from_str(&format!("{seg}, all")) {
                    r.headers_mut().insert("cache-tag", t);
                }
            }
            r
        }
    });
    // Served by hand so a kill ends every connection too, kept-alive ones included, as the
    // kernel closes a killed process's sockets (axum::serve's connections outlive its loop).
    // The kill is looked at first (`biased`): a request that arrives after it, before this task
    // ran again, is never answered (the kernel's close is at once; a select's order is random).
    loop {
        let sock = tokio::select! {
            biased;
            _ = killed.cancelled() => return,
            r = listener.accept() => match r {
                Ok((s, _)) => s,
                Err(_) => continue,
            },
        };
        let (app, killed) = (app.clone(), killed.clone());
        tokio::spawn(async move {
            let svc = hyper::service::service_fn(move |req: Request<hyper::body::Incoming>| {
                use tower::ServiceExt;
                app.clone().oneshot(req.map(axum::body::Body::new))
            });
            let builder = hyper_util::server::conn::auto::Builder::new(hyper_util::rt::TokioExecutor::new());
            let conn = builder.serve_connection_with_upgrades(hyper_util::rt::TokioIo::new(sock), svc);
            tokio::select! {
                biased;
                _ = killed.cancelled() => {}
                _ = conn => {}
            }
        });
    }
}

/// A stdio MCP server behind roll's bridge, as its instance answers: `initialize` opens a
/// session, every other request carries it, and `tools/list` has `echo`; `/roll/packages` is
/// what its build recorded.
async fn serve_mcp(listener: tokio::net::TcpListener, killed: tokio_util::sync::CancellationToken, token: Option<String>, record: Option<String>, seen: Arc<Mutex<Vec<bool>>>, refusals: Arc<Mutex<usize>>) {
    use axum::response::IntoResponse;
    use serde_json::{Value, json};
    let bearer_ok = {
        let token = token.clone();
        move |headers: &axum::http::HeaderMap| {
            let bearer = headers.get("authorization").and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
            token.as_deref().is_some_and(|t| t.len() >= 32 && bearer == Some(t))
        }
    };
    let packages = axum::routing::get(move |headers: axum::http::HeaderMap| async move {
        let refused = {
            let mut left = refusals.lock();
            let refused = *left > 0;
            *left = left.saturating_sub(1);
            refused
        };
        match (&record, bearer_ok(&headers) && !refused) {
            (_, false) => axum::http::StatusCode::UNAUTHORIZED.into_response(),
            (Some(r), true) => ([("content-type", "application/json")], r.clone()).into_response(),
            (None, true) => axum::http::StatusCode::NOT_FOUND.into_response(),
        }
    });
    let app = axum::Router::new().route("/roll/packages", packages).route(
        "/mcp",
        axum::routing::post(move |headers: axum::http::HeaderMap, axum::Json(msg): axum::Json<Value>| async move {
            let bearer = headers.get("authorization").and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
            let ok = token.as_deref().is_some_and(|t| t.len() >= 32 && bearer == Some(t));
            seen.lock().push(ok);
            if !ok {
                return axum::http::StatusCode::UNAUTHORIZED.into_response();
            }
            let method = msg["method"].as_str().unwrap_or_default();
            if method == "initialize" {
                let result = json!({ "protocolVersion": msg["params"]["protocolVersion"], "capabilities": { "tools": {} }, "serverInfo": { "name": "fake-stdio", "version": "1" } });
                return ([("mcp-session-id", "fake-session")], axum::Json(json!({ "jsonrpc": "2.0", "id": msg["id"], "result": result }))).into_response();
            }
            if headers.get("mcp-session-id").and_then(|v| v.to_str().ok()) != Some("fake-session") {
                return axum::http::StatusCode::NOT_FOUND.into_response();
            }
            let result = match method {
                _ if msg.get("id").is_none() => return axum::http::StatusCode::ACCEPTED.into_response(),
                "tools/list" => json!({ "tools": [{ "name": "echo", "description": "Say the text back", "inputSchema": { "type": "object", "properties": { "text": { "type": "string" } } }, "annotations": { "readOnlyHint": true } }] }),
                "tools/call" => json!({ "content": [{ "type": "text", "text": msg["params"]["arguments"]["text"].as_str().unwrap_or_default() }] }),
                _ => return axum::Json(json!({ "jsonrpc": "2.0", "id": msg["id"], "error": { "code": -32601, "message": "method not found" } })).into_response(),
            };
            axum::Json(json!({ "jsonrpc": "2.0", "id": msg["id"], "result": result })).into_response()
        }),
    );
    let _ = axum::serve(listener, app).with_graceful_shutdown(killed.cancelled_owned()).await;
}

#[async_trait]
impl Runtime for Fake {
    async fn ensure_peer(&self, spec: &super::PeerSpec) -> anyhow::Result<()> {
        self.peers.lock().insert(spec.name.clone(), spec.clone());
        Ok(())
    }

    async fn remove_peer(&self, name: &str, _service: &str, _env: &str) {
        self.peers.lock().remove(name);
    }

    fn set_interception(&self, network: &str, i: Option<std::sync::Arc<dyn roll_intercept::Interception>>) {
        self.intercepted.lock().insert(network.to_string(), i.is_some());
        match i {
            Some(i) => self.interceptions.lock().insert(network.to_string(), i),
            None => self.interceptions.lock().remove(network),
        };
    }

    fn intercepted(&self, network: &str) -> Option<super::egress::Intercepted> {
        self.intercepted.lock().get(network).filter(|on| **on).map(|_| super::egress::Intercepted { requests: 3, swapped: 2, refused: vec!["api.stripe.com: a placeholder in the query".into()] })
    }

    fn name(&self) -> &'static str {
        "fake"
    }

    async fn take_callers(&self, name: &str) -> bool {
        self.accepted.lock().get_mut(name).is_some_and(|a| std::mem::take(&mut a.0) > 0)
    }

    async fn private_peers(&self, name: &str) -> Option<u32> {
        Some(self.accepted.lock().get(name).map_or(0, |a| a.1))
    }

    fn counts_flows(&self) -> bool {
        true
    }

    async fn flows(&self, name: &str) -> Option<Vec<super::flows::PeerFlow>> {
        self.flows.lock().get(name).cloned()
    }

    async fn addresses(&self, network: &str) -> super::AddressMap {
        self.addresses.lock().get(network).cloned().unwrap_or_default()
    }

    fn can_suspend(&self) -> bool {
        true
    }

    async fn pull(&self, image: &str, log: &LogSink, login: Option<&super::RegistryLogin>) -> anyhow::Result<String> {
        // As on a real one: what roll built is in no registry a pull reaches (Docker), or in roll's
        // own, which a customer's image may not name (the fleet).
        anyhow::ensure!(!image.starts_with(super::PREFIX), "{image} isn't in a registry roll pulls from");
        *self.pulled_as.lock() = login.map(|l| l.username.clone());
        self.counts.pulls.fetch_add(1, Ordering::SeqCst);
        log.line(format!("pulled {image}"));
        Ok(self.pinned(image))
    }

    async fn remote_digest(&self, image: &str, _login: Option<&super::RegistryLogin>) -> anyhow::Result<String> {
        Ok(self.pinned(image))
    }

    /// Another port of a running instance: an echo (what's written comes back), recorded.
    async fn dial(&self, name: &str, port: u16) -> anyhow::Result<Box<dyn super::ShellStream>> {
        anyhow::ensure!(self.instances.lock().get(name).is_some_and(|i| i.state == FakeState::Running), "{name} isn't running");
        self.dialed.lock().push((name.to_string(), port));
        let (ours, theirs) = tokio::io::duplex(64 << 10);
        tokio::spawn(async move {
            let (mut r, mut w) = tokio::io::split(theirs);
            let _ = tokio::io::copy(&mut r, &mut w).await;
        });
        Ok(Box::new(ours))
    }

    /// Its name as the "archive" (a test reads it back).
    async fn export_image(&self, image: &str) -> anyhow::Result<Option<Box<dyn tokio::io::AsyncRead + Send + Unpin>>> {
        Ok(Some(Box::new(std::io::Cursor::new(format!("fake image {image}").into_bytes()))))
    }

    /// A size of its name's (an image named `…:big…` is 2 GB).
    async fn image_bytes(&self, image: &str) -> Option<u64> {
        Some(if image.contains("big") { 2 << 30 } else { 48 << 20 })
    }

    /// A digest of its name: the same image, the same digest.
    async fn image_id(&self, image: &str) -> Option<String> {
        use roll_crypto::sha2::{Digest, Sha256};
        Some(format!("sha256:{}", hex::encode(Sha256::digest(image.as_bytes()))))
    }

    async fn verify_signature(&self, pinned: &str, keys: &[String], _login: Option<&super::RegistryLogin>) -> anyhow::Result<usize> {
        let name = pinned.split_once('@').map_or(pinned, |(n, _)| n);
        self.signatures.lock().get(name).copied().filter(|i| *i < keys.len()).ok_or_else(|| anyhow::anyhow!("{name} has no cosign signature by those keys"))
    }

    async fn create(&self, spec: &InstanceSpec) -> anyhow::Result<()> {
        self.counts.creates.fetch_add(1, Ordering::SeqCst);
        if let Some(c) = &spec.command {
            self.commands_made.lock().push((c.clone(), spec.cpu, spec.memory_mb));
        }
        let mut m = self.instances.lock();
        anyhow::ensure!(!m.contains_key(&spec.name), "{} exists", spec.name);
        m.insert(spec.name.clone(), FakeInstance { spec: spec.clone(), state: FakeState::Created, server: None, addr: None, extra: HashMap::new(), udp: None, exited: watch::channel(None).0, killed: Default::default(), started_at: None });
        Ok(())
    }

    async fn start(&self, name: &str, log: LogSink) -> anyhow::Result<Option<SocketAddr>> {
        self.counts.starts.fetch_add(1, Ordering::SeqCst);
        if let Some(a) = self.accepted.lock().get_mut(name) {
            a.0 = 0;
        }
        // A fresh process isn't the one that hung: its health starts over, as Docker's does.
        self.failing.lock().remove(name);
        let spec = {
            let m = self.instances.lock();
            let i = m.get(name).ok_or_else(|| anyhow::anyhow!("no instance {name}"))?;
            i.spec.clone()
        };
        // Its sidecars, after it, each saying so under its own name (never its variables' values).
        for sc in &spec.sidecars {
            let names: Vec<&str> = sc.vars.iter().map(|(k, _)| k.as_str()).collect();
            log.renamed(&super::sidecar_name(name, &sc.name)).line(format!("sidecar {} running {} with {}", sc.name, sc.image, names.join(",")));
        }
        // A browser check's runner ([`Fake::check_pages`]).
        if let Some(url) = var(&spec, "ROLL_CHECK_URL").and_then(|u| url::Url::parse(u).ok()) {
            let router = self.check_pages.lock().clone();
            let (token, script) = (var(&spec, "ROLL_CHECK_TOKEN").unwrap_or("").to_string(), var(&spec, "ROLL_CHECK_SCRIPT").unwrap_or("").to_string());
            use base64::Engine;
            let script = String::from_utf8(base64::engine::general_purpose::STANDARD.decode(script).unwrap_or_default()).unwrap_or_default();
            let status = match router {
                Some(r) => {
                    use tower::ServiceExt;
                    let req = Request::builder().uri(url.path()).header("host", url.host_str().unwrap_or("")).header("x-roll-check", token).body(axum::body::Body::empty())?;
                    r.oneshot(req).await.map(|r| r.status().as_u16()).ok()
                }
                None => None,
            };
            let line = match (status, script.lines().find_map(|l| l.trim().strip_prefix("throw "))) {
                (Some(s), _) if !(200..400).contains(&s) => format!(r#"ROLL-CHECK {{"ok":false,"status":{s},"error":"answered {s}"}}"#),
                (Some(s), Some(why)) => {
                    // A failure leaves its screenshot and trace, as the runner does.
                    let mut b = tar::Builder::new(Vec::new());
                    for (file, body) in [("roll-check/screenshot.png", &b"\x89PNG fake"[..]), ("roll-check/trace.zip", &b"PK fake"[..])] {
                        let mut h = tar::Header::new_gnu();
                        h.set_size(body.len() as u64);
                        h.set_mode(0o644);
                        h.set_cksum();
                        b.append_data(&mut h, file, body)?;
                    }
                    self.copied.lock().insert((name.to_string(), "/tmp/roll-check".to_string()), b.into_inner()?);
                    format!("ROLL-CHECK {}", serde_json::json!({ "ok": false, "status": s, "error": why }))
                }
                (Some(s), None) => format!(r#"ROLL-CHECK {{"ok":true,"status":{s}}}"#),
                (None, _) => "chromium: no page".to_string(),
            };
            log.line(line);
            let mut m = self.instances.lock();
            let i = m.get_mut(name).expect("exists");
            i.state = FakeState::Stopped;
            i.exited.send_replace(Some(0));
            return Ok(None);
        }
        // A Redis copy's tool: the target's check, a progress line and the totals, as the tool
        // says them (`copy_target_tables` stands for the target's keys).
        if var(&spec, "ROLL_COPY_KIND") == Some("redis") {
            let keys = self.copy_target_tables.load(Ordering::SeqCst);
            let code = if keys > 0 && var(&spec, "ROLL_COPY_INTO_EXISTING") != Some("1") {
                log.line(format!("roll-copy: refused keys={keys}"));
                64
            } else {
                log.line("the source has 3 keys");
                log.line("3 of 3 keys");
                log.line("roll-copy: ok keys=2 kept=1 gone=0 bytes=2097152");
                0
            };
            self.copies.lock().push(spec.clone());
            let mut m = self.instances.lock();
            let i = m.get_mut(name).expect("exists");
            i.state = FakeState::Stopped;
            i.exited.send_replace(Some(code));
            return Ok(None);
        }
        // A data copy's tools: the target's check, then two tables' rows and the totals, as the
        // script says them; a follow's steps on the source alone (a cutover's catching up, with
        // one sequence, and the slot's drop).
        if var(&spec, "ROLL_COPY_SRC_HOST").is_some() {
            let tables = self.copy_target_tables.load(Ordering::SeqCst);
            let hex = |s: &str| s.bytes().map(|b| format!("{b:02x}")).collect::<String>();
            let nonce = var(&spec, "ROLL_COPY_NONCE").unwrap_or_default();
            let step = var(&spec, "ROLL_COPY_STEP").unwrap_or_default();
            let code = if step == "drain" {
                log.line(format!("roll-copy: caught {nonce} 0/16B3F48 1"));
                log.line(format!("roll-copy: xid {nonce} 734"));
                log.line(format!("roll-copy: seq {nonce} {} {} 42", hex("public"), hex("users_id_seq")));
                log.line(format!("roll-copy: drained {nonce}"));
                0
            } else if step == "lsn" {
                let (moved, wal_only) = (self.copy_source_moves.load(Ordering::SeqCst), self.copy_source_wal_only.load(Ordering::SeqCst));
                log.line(format!("roll-copy: lsn {nonce} {} {}", if moved || wal_only { "0/16B4000" } else { "0/16B3F48" }, if moved { 735 } else { 734 }));
                0
            } else if step == "drop" && self.copy_source_gone.load(Ordering::SeqCst) {
                log.line("psql: error: could not translate host name \"old-db\" to address");
                log.line("roll-copy: failed at=source");
                66
            } else if step == "drop" {
                log.line(format!("roll-copy: dropped {nonce} slot"));
                if var(&spec, "ROLL_COPY_MAKE_PUBLICATION") == Some("1") {
                    log.line(format!("roll-copy: dropped {nonce} publication"));
                }
                0
            } else if tables > 0 && var(&spec, "ROLL_COPY_INTO_EXISTING") != Some("1") {
                log.line(format!("roll-copy: refused tables={tables}"));
                64
            } else if var(&spec, "ROLL_COPY_STEP") == Some("look") {
                for (name, schema, shared) in self.copy_source_extensions.lock().iter() {
                    log.line(format!("roll-copy: extension {nonce} {} {} {shared}", hex(name), hex(schema)));
                }
                if var(&spec, "ROLL_COPY_FOLLOW") == Some("1") {
                    let wal = Some(self.copy_source_wal.lock().clone()).filter(|w| !w.is_empty()).unwrap_or_else(|| "logical".into());
                    let made = if var(&spec, "ROLL_COPY_MAKE_PUBLICATION") == Some("1") { "no" } else { "yes" };
                    log.line(format!("roll-copy: follow {nonce} {wal} 180001 {made} 0 -"));
                }
                log.line(format!("roll-copy: looked {nonce}"));
                0
            } else {
                if var(&spec, "ROLL_COPY_FOLLOW") == Some("1") {
                    log.line(format!("roll-copy: slot {nonce} 0/16B3F00"));
                }
                log.line("public.users: 2 rows");
                log.line("public.orders: 5 rows");
                log.line("roll-copy: ok tables=2 rows=7");
                0
            };
            self.copies.lock().push(spec.clone());
            let mut m = self.instances.lock();
            let i = m.get_mut(name).expect("exists");
            i.state = FakeState::Stopped;
            i.exited.send_replace(Some(code));
            return Ok(None);
        }
        // A job: `FAKE_EXIT`, or a command `exit <code>` (a pre-deploy command, a cron run);
        // `exit <code> until try <n>` exits 0 from its `ROLL_TASK_ATTEMPT` n on (a flaky task).
        let exit = spec.command.as_deref().and_then(|c| c.strip_prefix("exit ")).and_then(|c| {
            let (code, until) = c.split_once(" until try ").map_or((c, None), |(a, n)| (a, n.trim().parse::<u32>().ok()));
            let attempt = var(&spec, "ROLL_TASK_ATTEMPT").and_then(|a| a.parse::<u32>().ok()).unwrap_or(1);
            let code = code.trim().parse::<i32>().ok()?;
            Some(if until.is_some_and(|n| attempt >= n) { 0 } else { code })
        });
        // A function on a schedule calls its handler once and exits, as the functions server does.
        let once = (var(&spec, "ROLL_FUNCTION_ONCE") == Some("1")).then_some(0);
        if let Some(code) = exit.or_else(|| var(&spec, "FAKE_EXIT").and_then(|c| c.parse::<i32>().ok())).or(once) {
            // A job's task says which it is.
            log.line(match var(&spec, "ROLL_TASK_INDEX") {
                Some(i) => format!("job ran as task {i} of {}", var(&spec, "ROLL_TASK_COUNT").unwrap_or("?")),
                None => "job ran".to_string(),
            });
            let mut m = self.instances.lock();
            let i = m.get_mut(name).expect("exists");
            i.state = FakeState::Stopped;
            i.exited.send_replace(Some(code));
            return Ok(None);
        }
        let addr = match spec.port {
            // An app that binds elsewhere (`FAKE_LISTEN=127.0.0.1:3000`): nothing on its port. Port 1
            // refuses at once, and no other test's server is ever handed it. (A port that's bound but
            // not listening refuses on Linux only: macOS lets a connection to it time out.)
            Some(_) if var(&spec, "FAKE_LISTEN").is_some() => Some(SocketAddr::from(([127, 0, 0, 1], 1))),
            Some(main) => {
                let l = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
                let addr = l.local_addr()?;
                let killed = tokio_util::sync::CancellationToken::new();
                // Its other ports: the same app, saying which port answered.
                let mut extra = HashMap::new();
                for p in spec.ports.iter().filter(|p| **p != main) {
                    let l2 = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
                    extra.insert(*p, l2.local_addr()?);
                    tokio::spawn(serve(InstanceSpec { port: Some(*p), ..spec.clone() }, l2, log.clone(), self.sick.clone(), killed.clone()));
                }
                let udp = match spec.udp {
                    true => {
                        let sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await?;
                        let at = sock.local_addr()?;
                        let (me, k) = (spec.name.clone(), killed.clone());
                        tokio::spawn(async move {
                            let mut buf = vec![0u8; 2048];
                            loop {
                                tokio::select! {
                                    r = sock.recv_from(&mut buf) => match r {
                                        Ok((n, from)) => {
                                            let mut out = format!("{me} ").into_bytes();
                                            out.extend_from_slice(&buf[..n]);
                                            let _ = sock.send_to(&out, from).await;
                                        }
                                        Err(_) => return,
                                    },
                                    _ = k.cancelled() => return,
                                }
                            }
                        });
                        Some(at)
                    }
                    false => None,
                };
                let mcp = self.mcp_images.lock().get(&spec.image).copied();
                let server = match mcp {
                    Some(var) => {
                        let token = spec.vars.iter().find(|(k, _)| k == var).map(|(_, v)| v.clone());
                        let record = self.mcp_records.lock().get(&spec.image).cloned();
                        tokio::spawn(serve_mcp(l, killed.clone(), token, record, self.mcp_bearers.clone(), self.mcp_record_refusals.clone()))
                    }
                    None => tokio::spawn(serve(spec.clone(), l, log, self.sick.clone(), killed.clone())),
                };
                let mut m = self.instances.lock();
                let i = m.get_mut(name).expect("exists");
                i.server = Some(server);
                i.killed = killed;
                i.extra = extra;
                i.udp = udp;
                Some(addr)
            }
            None => None,
        };
        let mut m = self.instances.lock();
        let i = m.get_mut(name).expect("exists");
        i.state = FakeState::Running;
        i.addr = addr;
        i.started_at = Some(chrono::Utc::now().timestamp_millis());
        i.exited.send_replace(None);
        Ok(addr)
    }

    async fn port_address(&self, name: &str, port: u16) -> Option<SocketAddr> {
        let m = self.instances.lock();
        let i = m.get(name)?;
        (i.state == FakeState::Running).then(|| i.extra.get(&port).copied()).flatten()
    }

    /// A command as a shell would take the two the tests use: `echo <words>` (its stdout) and
    /// `exit <n>`; anything else answers its own text.
    async fn exec_output(&self, name: &str, command: &str, _timeout: std::time::Duration, max: usize) -> anyhow::Result<super::ExecOutput> {
        anyhow::ensure!(self.instances.lock().get(name).is_some_and(|i| i.state == FakeState::Running), "{name} isn't running");
        self.commands_run.lock().push((name.to_string(), command.to_string()));
        if let Some((_, o)) = self.exec_answers.lock().iter().find(|(part, _)| command.contains(part.as_str())) {
            let mut o = o.clone();
            o.truncated |= o.stdout.len() > max;
            o.stdout.truncate(max);
            return Ok(o);
        }
        let (code, mut stdout) = match command.split_once(' ') {
            Some(("echo", words)) => (0, format!("{words}\n").into_bytes()),
            Some(("exit", n)) => (n.trim().parse().unwrap_or(1), Vec::new()),
            _ => (0, command.as_bytes().to_vec()),
        };
        let truncated = stdout.len() > max;
        stdout.truncate(max);
        Ok(super::ExecOutput { code: Some(code), stdout, stderr: Vec::new(), truncated })
    }

    async fn exec_output_env(&self, name: &str, command: &str, env: &[(&str, &str)], timeout: std::time::Duration, max: usize) -> anyhow::Result<super::ExecOutput> {
        let out = self.exec_output(name, command, timeout, max).await?;
        self.commands_env.lock().push((name.to_string(), command.to_string(), env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()));
        Ok(out)
    }

    async fn udp_address(&self, name: &str, _port: u16) -> Option<SocketAddr> {
        let m = self.instances.lock();
        let i = m.get(name)?;
        (i.state == FakeState::Running).then_some(i.udp).flatten()
    }

    async fn suspend(&self, name: &str) -> anyhow::Result<()> {
        self.counts.suspends.fetch_add(1, Ordering::SeqCst);
        if let Some(i) = self.instances.lock().get_mut(name) {
            i.state = FakeState::Paused;
        }
        if let Some(a) = self.accepted.lock().get_mut(name) {
            a.0 = 0;
        }
        Ok(())
    }

    async fn resume(&self, name: &str) -> anyhow::Result<()> {
        self.counts.resumes.fetch_add(1, Ordering::SeqCst);
        if let Some(i) = self.instances.lock().get_mut(name) {
            i.state = FakeState::Running;
        }
        Ok(())
    }

    async fn stop(&self, name: &str, _grace: Duration) -> anyhow::Result<()> {
        self.counts.stops.fetch_add(1, Ordering::SeqCst);
        if let Some(a) = self.accepted.lock().get_mut(name) {
            a.0 = 0;
        }
        if let Some(i) = self.instances.lock().get_mut(name) {
            if let Some(s) = i.server.take() {
                s.abort();
            }
            i.killed.cancel();
            i.state = FakeState::Stopped;
            i.exited.send_replace(Some(137));
        }
        Ok(())
    }

    async fn remove(&self, name: &str) {
        if let Some(mut i) = self.instances.lock().remove(name) {
            i.killed.cancel();
            if let Some(s) = i.server.take() {
                s.abort();
            }
        }
    }

    async fn listeners(&self, name: &str) -> Option<Vec<SocketAddr>> {
        let m = self.instances.lock();
        let at = var(&m.get(name)?.spec, "FAKE_LISTEN")?.to_string();
        Some(at.split(',').filter_map(|a| a.trim().parse().ok()).collect())
    }

    async fn wait(&self, name: &str) -> anyhow::Result<i32> {
        let mut rx = {
            let m = self.instances.lock();
            m.get(name).ok_or_else(|| anyhow::anyhow!("no instance {name}"))?.exited.subscribe()
        };
        loop {
            if let Some(code) = *rx.borrow_and_update() {
                return Ok(code);
            }
            rx.changed().await?;
        }
    }

    /// A static site: an index, a script, and a symlink that must never be served.
    async fn export_files(&self, image: &str, _dir: &str) -> anyhow::Result<super::VolumeStream> {
        let mut b = tar::Builder::new(Vec::new());
        let redirects = format!("{}/old /assets/app.js 308\n/app/* /index.html 200\n/api/* service:api/v1/:splat 200\n", self.site_redirects.lock());
        let big = "console.log('roll');\n".repeat(200);
        // A fingerprinted chunk of this build's own, as Vite names them.
        let h = image.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, c| (h ^ c as u64).wrapping_mul(0x0100_0000_01b3));
        let chunk = format!("./assets/chunk-{:08x}z9.js", h as u32);
        let files: [(&str, &[u8]); 12] = [
            (chunk.as_str(), b"chunk()"),
            // A real image, for image optimization (64×48 PNG).
            ("./assets/hero.png", include_bytes!("fake-hero.png")),
            ("./assets/big.js", big.as_bytes()),
            ("./assets/pre.css", b"body{color:#000}"),
            ("./assets/pre.css.br", b"BROTLI-BYTES"),
            ("./index.html", b"<!doctype html><title>fake site</title>"),
            ("./assets/app.js", b"start()"),
            ("./404.html", b"<h1>not here</h1>"),
            // A Netlify-style form, with its honeypot and its thanks page.
            ("./contact.html", br#"<form name="contact" method="POST" data-netlify="true" netlify-honeypot="bot-field" action="/thanks.html"><input name="email"><textarea name="message"></textarea></form>"#),
            ("./thanks.html", b"<h1>thanks</h1>"),
            ("./_redirects", redirects.as_bytes()),
            ("./_headers", b"/assets/*\n  Cache-Control: public, max-age=31536000, immutable\n"),
        ];
        for (name, body) in files {
            let mut h = tar::Header::new_gnu();
            h.set_size(body.len() as u64);
            h.set_mode(0o644);
            h.set_entry_type(tar::EntryType::Regular);
            h.set_cksum();
            b.append_data(&mut h, name, body)?;
        }
        let mut l = tar::Header::new_gnu();
        l.set_entry_type(tar::EntryType::Symlink);
        l.set_size(0);
        l.set_cksum();
        b.append_link(&mut l, "./passwd", "/etc/passwd")?;
        Ok(Box::new(std::io::Cursor::new(b.into_inner()?)))
    }

    async fn volume_used(&self, name: &str) -> Option<u64> {
        if let Some(b) = self.volume_used.lock().get(name) {
            return Some(*b);
        }
        self.volumes.lock().get(name).map(|v| v.len() as u64)
    }

    async fn copy_from(&self, name: &str, path: &str) -> anyhow::Result<super::VolumeStream> {
        // A stopped one's own files (a browser check's kept failure) can be read too, as Docker's.
        anyhow::ensure!(self.state(name) == Some(FakeState::Running) || self.copied.lock().contains_key(&(name.to_string(), path.to_string())), "{name} isn't running");
        let copied = self.copied.lock();
        // A path copied in itself, or a file in a tar copied into its directory (as `docker cp`
        // reads it back out).
        let (dir, file) = path.rsplit_once('/').map(|(d, f)| (if d.is_empty() { "/" } else { d }, f)).unwrap_or(("", path));
        let within = copied.get(&(name.to_string(), dir.to_string())).filter(|t| tar::Archive::new(&t[..]).entries().is_ok_and(|mut es| es.any(|e| e.is_ok_and(|e| e.path().is_ok_and(|p| p.to_str() == Some(file))))));
        let got = copied.get(&(name.to_string(), path.to_string())).or(within).cloned();
        drop(copied);
        let bytes = got.ok_or_else(|| anyhow::anyhow!("no such file or directory: {path}"))?;
        Ok(Box::new(std::io::Cursor::new(bytes)))
    }

    async fn copy_to(&self, name: &str, dir: &str, mut tar: super::VolumeStream) -> anyhow::Result<()> {
        anyhow::ensure!(self.state(name) == Some(FakeState::Running), "{name} isn't running");
        let mut buf = Vec::new();
        tokio::io::AsyncReadExt::read_to_end(&mut tar, &mut buf).await?;
        self.copied.lock().insert((name.to_string(), dir.to_string()), buf);
        Ok(())
    }

    async fn read_volume(&self, name: &str) -> anyhow::Result<super::VolumeStream> {
        let data = self.volumes.lock().get(name).cloned().unwrap_or_default();
        Ok(Box::new(std::io::Cursor::new(data)))
    }

    async fn write_volume(&self, name: &str, mut tar: super::VolumeStream) -> anyhow::Result<()> {
        let mut data = Vec::new();
        tokio::io::AsyncReadExt::read_to_end(&mut tar, &mut data).await?;
        self.volumes.lock().insert(name.to_string(), data);
        Ok(())
    }

    async fn running(&self, name: &str) -> bool {
        matches!(self.state(name), Some(FakeState::Running | FakeState::Paused))
    }

    async fn unhealthy(&self, name: &str) -> bool {
        self.instances.lock().get(name).is_some_and(|i| i.spec.health.is_some() && i.state == FakeState::Running) && self.failing.lock().contains(name)
    }

    async fn adopt(&self, spec: &InstanceSpec, _log: LogSink) -> Option<super::Adopted> {
        let mut m = self.instances.lock();
        let i = m.get_mut(&spec.name).filter(|i| i.spec.deployment == spec.deployment)?;
        if self.shares_instances() && matches!(i.state, FakeState::Running | FakeState::Paused) {
            i.spec = spec.clone();
        }
        match i.state {
            FakeState::Running => Some(super::Adopted { addr: i.addr, paused: false, started_at: i.started_at }),
            FakeState::Paused => Some(super::Adopted { addr: i.addr, paused: true, started_at: i.started_at }),
            _ => None,
        }
    }

    fn shares_instances(&self) -> bool {
        self.shared.load(Ordering::SeqCst)
    }

    /// Shared, it's as Fargate: each start is from the last spec it was given.
    fn starts_as_made(&self) -> bool {
        !self.shares_instances()
    }

    async fn start_from(&self, spec: &InstanceSpec) {
        if let Some(i) = self.instances.lock().get_mut(&spec.name) {
            i.spec = spec.clone();
        }
    }

    async fn exited(&self, name: &str) -> Option<super::Exit> {
        let m = self.instances.lock();
        let i = m.get(name)?;
        let code = *i.exited.borrow();
        (i.state == FakeState::Stopped).then_some(super::Exit { code, oom: self.oom.lock().contains(name) })
    }

    async fn usage(&self, name: &str) -> Option<Usage> {
        match self.state(name)? {
            FakeState::Running => {
                let cpu = self.instances.lock().get(name).map_or(0.0, |i| i.spec.cpu);
                let grown = self.busy.lock().get(name).map_or(0.0, |(share, since)| share * cpu * since.elapsed().as_secs_f64() * 1e9);
                let used = self.cpu_used.lock().get(name).copied().unwrap_or(0.0) * 1e9;
                Some(Usage { cpu_ns: 1_000_000 + grown as u64 + used as u64, memory_bytes: self.memory.lock().get(name).copied().unwrap_or(64 << 20) })
            }
            _ => None,
        }
    }

    async fn list(&self, service: Option<&str>) -> Vec<String> {
        self.instances.lock().values().filter(|i| service.is_none_or(|s| i.spec.service == s)).map(|i| i.spec.name.clone()).collect()
    }

    async fn list_env(&self, service: &str, env: &str) -> Vec<String> {
        self.instances.lock().values().filter(|i| i.spec.service == service && i.spec.env == env).map(|i| i.spec.name.clone()).collect()
    }

    async fn ensure_network(&self, name: &str, _service: &str, closed: bool) -> anyhow::Result<()> {
        let mut n = self.networks.lock();
        if !n.iter().any(|x| x == name) {
            n.push(name.to_string());
            if closed {
                self.closed.lock().push(name.to_string());
            }
        }
        Ok(())
    }

    fn closes_egress(&self) -> bool {
        true
    }

    async fn egress_proxy(&self, network: &str, _service: &str, hosts: &[String]) -> anyhow::Result<String> {
        self.proxies.lock().push((network.to_string(), hosts.to_vec()));
        Ok(super::egress::proxy_url(network, hosts))
    }

    async fn build_egress(&self, project: &str) -> anyhow::Result<Option<super::BuildEgress>> {
        let network = format!("roll-apps-build-{}", project.strip_prefix("prj_").unwrap_or(project));
        Ok(Some(super::BuildEgress { network: network.clone(), proxy: "http://192.0.2.1:3128".into(), builder: network }))
    }

    async fn open_build_egress(&self, project: &str) -> anyhow::Result<Option<super::BuildEgress>> {
        let builder = format!("roll-apps-buildkit-{}", project.strip_prefix("prj_").unwrap_or(project));
        Ok(Some(super::BuildEgress { network: builder.clone(), proxy: "http://192.0.2.1:3128".into(), builder }))
    }

    async fn remove_build_egress(&self, project: &str) {
        self.builders_removed.lock().push(project.to_string());
    }

    fn egress_refused(&self, _network: &str, _hosts: &[String]) -> Vec<super::egress::Refused> {
        self.refused.lock().clone()
    }

    async fn remove_network(&self, name: &str) {
        self.networks.lock().retain(|x| x != name);
        self.closed.lock().retain(|x| x != name);
    }

    async fn remove_volume(&self, name: &str) -> anyhow::Result<bool> {
        anyhow::ensure!(!self.held_volumes.lock().contains(name), "volume {name} is in use");
        Ok(self.volumes.lock().remove(name).is_some())
    }

    fn reach(&self, url: &str) -> String {
        let links = self.links.lock().clone();
        match links {
            Some(l) => l.reach(url),
            None => url.to_string(),
        }
    }

    /// A shell that says which instance it's in, then echoes what it's sent.
    async fn shell(&self, name: &str, command: Option<&str>, cols: u16, rows: u16) -> anyhow::Result<super::Shell> {
        anyhow::ensure!(self.state(name) == Some(FakeState::Running), "{name} isn't running");
        let (ours, theirs) = tokio::io::duplex(64 << 10);
        let banner = match command {
            Some(c) => format!("fake shell in {name} ({cols}x{rows}) running {c}\r\n"),
            None => format!("fake shell in {name} ({cols}x{rows})\r\n"),
        };
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut r, mut w) = tokio::io::split(theirs);
            if w.write_all(banner.as_bytes()).await.is_err() {
                return;
            }
            let mut buf = [0u8; 1024];
            while let Ok(n) = r.read(&mut buf).await {
                if n == 0 || w.write_all(&buf[..n]).await.is_err() {
                    return;
                }
            }
        });
        Ok(super::Shell { id: format!("exec-{name}"), io: Box::new(ours) })
    }

    /// A command as a shell would take the ones the tests use: `echo <words>` (its stdout),
    /// `cat` (its stdin back, to its end), `exit <n>`, `sleep <n>` (until it's signalled: 128 and
    /// the signal's number); anything else isn't found (127, on stderr).
    async fn exec(&self, name: &str, command: &str) -> anyhow::Result<super::Exec> {
        anyhow::ensure!(self.state(name) == Some(FakeState::Running), "{name} isn't running");
        self.commands_run.lock().push((name.to_string(), command.to_string()));
        let id = format!("exec-{name}-{}", self.commands_run.lock().len());
        let (stdin, mut theirs) = tokio::io::duplex(64 << 10);
        let (tx, output) = tokio::sync::mpsc::channel(16);
        let (exits, eid, command) = (self.exits.clone(), id.clone(), command.to_string());
        let slept = command.starts_with("sleep ").then(|| {
            let (tx, rx) = tokio::sync::oneshot::channel();
            self.sleepers.lock().insert(id.clone(), tx);
            rx
        });
        tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            let code = match command.split_once(' ').unwrap_or((command.as_str(), "")) {
                ("echo", words) => {
                    let _ = tx.send((1, bytes::Bytes::from(format!("{words}\n")))).await;
                    0
                }
                ("cat", "") => {
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = theirs.read(&mut buf).await {
                        if n == 0 || tx.send((1, bytes::Bytes::copy_from_slice(&buf[..n]))).await.is_err() {
                            break;
                        }
                    }
                    0
                }
                ("exit", n) => n.trim().parse().unwrap_or(1),
                ("sleep", _) => match slept {
                    Some(rx) => rx.await.unwrap_or(137),
                    None => 0,
                },
                (other, _) => {
                    let _ = tx.send((2, bytes::Bytes::from(format!("sh: {other}: not found\n")))).await;
                    127
                }
            };
            exits.lock().insert(eid, code);
        });
        Ok(super::Exec { id, stdin: Box::new(stdin), output })
    }

    async fn exec_exit(&self, id: &str) -> Option<i32> {
        self.exits.lock().get(id).copied()
    }

    async fn exec_signal(&self, id: &str, signal: super::ExecSignal) -> anyhow::Result<()> {
        self.signals.lock().push((id.to_string(), signal));
        if let Some(tx) = self.sleepers.lock().remove(id) {
            let _ = tx.send(128 + signal.number());
        }
        Ok(())
    }
}

#[async_trait]
impl Builder for Fake {
    fn name(&self) -> &'static str {
        "fake"
    }

    /// Records the archive's manifest (what it would load).
    async fn load(&self, archive: crate::image_upload::Archive, tag: &str, log: &LogSink) -> anyhow::Result<String> {
        use std::io::Read;
        let mut manifest = String::new();
        for e in tar::Archive::new(std::fs::File::open(archive.path())?).entries()? {
            let mut e = e?;
            if e.path()?.to_string_lossy() == "manifest.json" {
                e.read_to_string(&mut manifest)?;
            }
        }
        self.loaded.lock().push(manifest);
        log.line(format!("loaded as {tag}"));
        Ok(tag.to_string())
    }

    async fn scan(&self, image: &str, _service: &str, log: &LogSink) -> anyhow::Result<Option<super::Scanned>> {
        let Some(found) = self.scan_findings.lock().clone() else { return Ok(None) };
        self.scans.fetch_add(1, Ordering::SeqCst);
        log.line(format!("scanned {image}"));
        let sbom = Some(serde_json::to_vec(&serde_json::json!({ "bomFormat": "CycloneDX", "specVersion": "1.7", "components": [{ "type": "operating-system", "name": "fake" }] })).expect("JSON"));
        Ok(Some(super::Scanned { scanner: "fake".into(), found, sbom }))
    }

    async fn build(&self, job: &BuildJob, log: &LogSink, cancel: tokio_util::sync::CancellationToken) -> anyhow::Result<super::Built> {
        self.counts.builds.fetch_add(1, Ordering::SeqCst);
        log.line(format!("#1 building {}", job.tag));
        if let Some(ms) = std::fs::read_to_string(job.context.join("SLOW_BUILD")).ok().and_then(|t| t.trim().parse().ok()) {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(ms)) => {}
                _ = cancel.cancelled() => anyhow::bail!("canceled"),
            }
        }
        // BuildKit's plain progress, as Docker writes it (its steps are read from these).
        log.line("#3 [1/2] FROM docker.io/library/alpine:3.20@sha256:d9e853e87e55526f6b2917df91a2115c36dd7c696a35be12163d44e6e2a4b6bc");
        log.line("#3 CACHED");
        log.line("#4 [2/2] RUN make");
        if job.context.join("FAIL_BUILD").exists() {
            log.line("#4 ERROR: process \"/bin/sh -c make\" did not complete successfully: exit code: 2");
            log.line("#2 ERROR: the build failed on purpose");
            anyhow::bail!("the build failed");
        }
        let dockerfile = std::fs::read_to_string(job.context.join(&job.dockerfile)).map_err(|_| anyhow::anyhow!("no Dockerfile in the context"))?;
        if dockerfile.contains("/usr/local/bin/roll-mcp-bridge") {
            self.mcp_images.lock().insert(job.tag.clone(), "ROLL_BRIDGE_TOKEN");
            if let Some(record) = self.npm_record(&job.context) {
                self.mcp_records.lock().insert(job.tag.clone(), record);
            }
        } else if dockerfile.lines().any(|l| l.trim() == "# fake: mcp-http") {
            self.mcp_images.lock().insert(job.tag.clone(), "MCP_TOKEN");
        }
        self.built.lock().push((job.no_cache, dockerfile));
        self.build_vars.lock().push(job.env.iter().map(|(k, _)| k.clone()).collect());
        self.build_networks.lock().push(job.egress.as_ref().map(|e| e.network.clone()));
        self.build_sizes.lock().push((job.cpu, job.memory_mb));
        self.build_layers.lock().push(job.remote_layers.as_ref().map(|r| (r.grant.prefix.clone(), r.export.clone())));
        let (mut seen, mut contents) = (Vec::new(), std::collections::HashMap::new());
        let mut stack = vec![job.context.clone()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).into_iter().flatten().flatten().take(1000) {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else if let Ok(rel) = p.strip_prefix(&job.context) {
                    seen.push(rel.to_string_lossy().into_owned());
                    if let Ok(text) = std::fs::read_to_string(&p).map(|t| t.chars().take(4096).collect::<String>()) {
                        contents.insert(rel.to_string_lossy().into_owned(), text);
                    }
                }
            }
        }
        self.build_trees.lock().push(seen);
        self.build_files.lock().push(contents);
        log.line("#4 DONE 1.2s");
        log.line("#2 DONE");
        Ok(super::Built { image: job.tag.clone(), resolved: Vec::new() })
    }

    async fn remove_image(&self, image: &str) {
        self.removed.lock().push(image.to_string());
    }

    fn shares_caches(&self) -> bool {
        true
    }

    fn takes_remote_layers(&self) -> bool {
        true
    }
}
