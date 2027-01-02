//! Services as containers (until roll apps provides [`Apps`]): code-preview's [`Isolation`]
//! (Docker here, a Fargate task on the fleet). A deploy costs nothing; the first request to a
//! service's host starts its container, the request waits until it answers, and after the
//! project's `sleep_after` without requests it stops again.

use crate::engine::Engine;
use crate::ports::{Apps, EnvSource, Target};
use crate::{ServiceState, Store};
use async_trait::async_trait;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderName, HeaderValue, StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures::StreamExt;
use code_preview::isolation::{BROWSE_OUT, Browse, Browser, BuildRef, Cache, ImageBuild, Isolation, Job, Keeps, Kind as JobKind, Unkeepable};
use code_preview::preview::{answers, is_upgrade, strip_hop_by_hop, strip_roll_headers};
use code_preview::leaving::{Leaving, Left, Sending};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioIo};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tracing::{info, warn};

/// Puts a revision's tree into a prepared job's container (roll code's pooled work trees).
#[async_trait]
pub trait Trees: Send + Sync {
    /// `dir`, the service's folder its commands run in (`[[preview.services]]`), is checked to
    /// be a real folder of the tree first ([`code_preview::config::dir_in`]): its error fails the
    /// start.
    async fn prepare(&self, iso: &dyn Isolation, job: &Job, repo: &str, revision: &str, dir: Option<&str>) -> anyhow::Result<()>;
    /// A copy of the service's folder (`dir`; the whole tree without one) at `revision` made in
    /// `into`, as the context its `dockerfile` is built with, and that Dockerfile's text. The
    /// file is checked to be a real one of the tree first
    /// ([`code_preview::config::dockerfile_in`]); the tree is leased only while it's copied.
    /// At most `max_bytes` of files are copied: a larger folder fails the build, saying so.
    async fn context(&self, _repo: &str, _revision: &str, _dir: Option<&str>, _dockerfile: &str, _into: &std::path::Path, _max_bytes: u64) -> anyhow::Result<String> {
        anyhow::bail!("no trees to build a Dockerfile from here")
    }
    /// Run a check-like job on a revision's tree (seeds): a pooled work tree, leased while the
    /// job's container is made.
    /// On `network` (the preview's own) when one is given; its whole output to `watch` as it
    /// comes, when one is given.
    #[allow(clippy::too_many_arguments)]
    async fn run(&self, iso: &Arc<dyn Isolation>, spec: &code_preview::config::CheckSpec, repo: &str, revision: &str, env: &[(String, String)], network: Option<code_preview::isolation::Network>, watch: Option<code_preview::docker::Watch>) -> anyhow::Result<code_preview::runner::RunOutput>;
}

#[derive(Clone, Debug, PartialEq)]
enum Phase {
    Stopped,
    Starting,
    Running { addr: SocketAddr },
    /// Idle past `sleep_after`, its container paused (`docker pause`) since `since`: its memory
    /// stays, it uses no CPU, and a request thaws it in tens of milliseconds where a start takes
    /// seconds. Asleep to everyone else (status, cost); stopped for good after
    /// [`RuntimeConfig::warm_for`].
    Frozen { addr: SocketAddr, since: Instant },
    Failed(String),
}

struct Live {
    phase: watch::Sender<Phase>,
    /// Bumped by every stop: a start that began before it must not leave a container running.
    stops: std::sync::atomic::AtomicU64,
    container: Mutex<Option<String>>,
    /// The preview's head its container was started at: what its output is kept under when the
    /// container goes ([`Runtime::keep_output`]).
    head: Mutex<Option<String>>,
    last_request: Mutex<Instant>,
    started: Mutex<Option<Instant>>,
    sleep_after: Mutex<Duration>,
    /// Held by a start (from making its container to running or failing) and by a stop, so the
    /// two never overlap on the container's name: a start after a sleep waits for its removal,
    /// and a sleep during a start (it bumps `stops` first) waits, then the start gives up.
    lifecycle: tokio::sync::Mutex<()>,
    /// When the cold start under way was asked for: the waking page's elapsed time.
    waking: Mutex<Option<Instant>>,
    /// How long its last [`WAKES_KEPT`] cold starts on this node took, newest last: the waking
    /// page's usual time.
    wakes: Mutex<std::collections::VecDeque<Duration>>,
    /// A worker (`roll.toml` `worker = true`): no request reaches it, so the reaper never counts
    /// it idle. It's started and slept with its preview's web services ([`Runtime::tend_workers`]).
    worker: std::sync::atomic::AtomicBool,
    /// When it was last asked for by itself (a wake, a terminal). What keeps a worker up for
    /// `sleep_after` with none of its preview's web services awake; a web service doesn't read it.
    asked: Mutex<Option<Instant>>,
    /// A worker's exits and failed starts in a row, and when it's started again.
    exits: Mutex<(u32, Option<Instant>)>,
}

impl Live {
    fn is_worker(&self) -> bool {
        self.worker.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// Where a running worker "answers": nowhere. Its phase carries an address like any service's,
/// and nothing ever connects to it (no host names a worker).
const NOWHERE: SocketAddr = SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED), 0);

/// How long a worker's container may live. On Fargate its task ends by itself then (its guard is
/// a deadline: a worker has no port for the proxy guard to watch, and nothing else would stop
/// one whose node went away); it's started again as one that exited is. Docker reads no deadline.
const WORKER_LIFE: Duration = Duration::from_secs(6 * 3600);

/// The build a start runs from ([`Runtime::built`]), and whether this start just built it.
struct Built {
    of: BuildRef,
    new: bool,
}

/// Which build a start of a service with `build` runs from ([`Runtime::build_of`]), and, when
/// it's one its project's previews share, the only variables that build is given. (No `Debug`:
/// they're values.)
struct BuildOf {
    of: BuildRef,
    shared_env: Option<Vec<(String, String)>>,
}

/// How long keeping a finished build may take (its files packed and uploaded, where that's what
/// keeping is), past [`RuntimeConfig::build_timeout`].
const KEEP_TIME: Duration = Duration::from_secs(20 * 60);

/// The cold starts a service's usual time to wake is read from.
const WAKES_KEPT: usize = 5;
/// The most lines of a container's output read to keep when it goes (cut again to
/// [`crate::store::KEPT_OUTPUT_BYTES`]).
const KEEP_LINES: usize = 20_000;

#[derive(Clone, Debug)]
pub struct RuntimeConfig {
    /// Services answer on `<host label>.<domain>`.
    pub domain: String,
    pub scheme: String,
    /// How long a request waits for a starting service before a "starting" page.
    pub wait: Duration,
    /// How long a service may take to answer before it counts as failed.
    pub start_timeout: Duration,
    /// The dashboard (`https://roll.example`): a private preview's 401 page links there, where a
    /// signed-in person is sent on with the preview's link.
    pub dashboard: Option<String>,
    /// A headless browser for screenshots: an image, and a shell command in it that writes a
    /// PNG of `$URL` to `$OUT` (`chrome --headless --screenshot`).
    pub screenshot_image: String,
    pub screenshot_command: String,
    /// How long an idle service stays frozen before it's stopped (zero: stopped at once, as
    /// before). Docker only: Fargate has no pause.
    pub warm_for: Duration,
    /// The most services frozen on this node at once (their memory stays): the oldest are stopped
    /// past it.
    pub warm_max: usize,
    /// How often a signed-in visitor's session (`access: team`) asks again whether its person may
    /// still open the project.
    pub visitor_recheck: Duration,
    /// Where each preview's interception socket is made (`<dir>/<preview>/intercept.sock`, mounted
    /// into its egress container). `None`: nothing is intercepted here.
    pub intercept_dir: Option<std::path::PathBuf>,
    /// Local development only (`ROLL_PREVIEWS_INTERCEPT_ALLOW_PRIVATE`): intercepted connections
    /// may dial a private address and trust this root too (a local TLS echo host for the live
    /// check). Plain egress is never touched by it.
    pub intercept_private: Option<std::path::PathBuf>,
    /// Where each preview's own network takes its /26 (`ROLL_PREVIEWS_NETWORKS`, [`NETWORKS`]).
    pub networks: roll_net::subnets::Pool,
    /// How long a service's `build` may run.
    pub build_timeout: Duration,
    /// The most bytes of kept builds (`ROLL_PREVIEWS_IMAGES_MAX_GB`), wherever the isolation
    /// keeps them (a node's images on Docker, the deployment's bundles on Fargate): the oldest go
    /// past it. Repos' package caches count with them where they're objects too (Fargate).
    pub images_max_bytes: u64,
    /// The largest image a service's own Dockerfile may build (never more than
    /// `images_max_bytes`): a larger one isn't kept, and its start fails saying so.
    pub dockerfile_image_max_bytes: u64,
    /// rolld's directory for image builds (`<home>/previews/builds`: contexts' copies, the
    /// builds' Docker configuration, the node's cache secret; [`crate::image_builder::Config::dir`]).
    /// None: a temporary one.
    pub builds_dir: Option<std::path::PathBuf>,
    /// The most a Dockerfile build's context holds: the service's folder, copied.
    pub context_max_bytes: u64,
    /// An image builder's memory (MiB) and CPUs, its steps' with it
    /// (`ROLL_PREVIEWS_BUILDER_MEMORY_MB`, `ROLL_PREVIEWS_BUILDER_CPUS`).
    pub builder_memory_mb: u32,
    pub builder_cpus: f64,
    /// The least free disk an image build starts with.
    pub build_free_disk_min_bytes: u64,
    /// How long a worker that exited (or didn't start) waits before it's started again, the
    /// first time: doubled at each exit in a row, up to 30 times this (10 s, 20, 40… 5 minutes).
    /// A run that lasted six times this starts the count again.
    pub worker_backoff: Duration,
    /// The most a running service's container may write to its own disk
    /// (`ROLL_PREVIEWS_SERVICE_DISK_GB`; zero: no bound): a quota where Docker's storage driver
    /// has one, else read on the tick, and a service past it is stopped (docs/previews.md, "A
    /// service's disk").
    pub service_disk_max_bytes: u64,
}

/// Previews' range by default ([`code_preview::docker::NETWORKS`]).
pub const NETWORKS: roll_net::subnets::Pool = code_preview::docker::NETWORKS;

/// Playwright's image has a headless Chromium shell (its path names its version).
pub const SCREENSHOT_IMAGE: &str = "mcr.microsoft.com/playwright:v1.64.1-noble";
/// One load of the page that writes the PNG to `$OUT` and its timings to `$OUT.json`
/// (`shot.js`, in `$ROLL_SHOT_JS`). A command of an operator's own only needs to write `$OUT`.
pub const SCREENSHOT_COMMAND: &str = r#"CHROME="$(ls -d /ms-playwright/chromium_headless_shell-*/chrome-headless-shell-linux*/chrome-headless-shell | head -1)" node -e "$ROLL_SHOT_JS""#;
const SHOT_JS: &str = include_str!("shot.js");
/// Session replay's recorder, which a Chromium flows' run puts into its pages (`$ROLL_RECORDER_JS`).
const RECORDER_JS: &str = include_str!("recorder.js");
/// A browser's container's memory (`shot_args`, the other browsers', the stories', `try`'s): what
/// its running time costs, as a preview container's GiB-hours.
pub const BROWSER_GIB: f64 = 1.0;
/// The screenshot image with `playwright-core` added (Firefox and WebKit are in the base image,
/// but only Playwright drives them): built once per node from [`BROWSERS_DOCKERFILE`] when a
/// project asks for other browsers (`checks.browsers`).
pub const BROWSERS_IMAGE: &str = "roll-previews-shot:1.64.1";
/// Built `FROM` the configured screenshot image (an operator's mirror of it too). `playwright-core`
/// pinned to the image's Playwright, with no install scripts run.
const BROWSERS_DOCKERFILE: &str = "FROM {image}\nRUN npm install -g --no-audit --no-fund --ignore-scripts playwright-core@1.64.1 && npm cache clean --force\nENV NODE_PATH=/usr/lib/node_modules\n";
/// How long building [`BROWSERS_IMAGE`] may take (a registry that doesn't answer isn't waited on).
const BROWSERS_BUILD: Duration = Duration::from_secs(180);
const BROWSERS_JS: &str = include_str!("browsers.js");
/// A replay's photos past 1 MiB shrunk by Chromium in [`BROWSERS_IMAGE`] (`shrink.js`).
const SHRINK_JS: &str = include_str!("shrink.js");
/// axe-core's WCAG rules for the screenshot's session (vendored, MPL-2.0): 640 KB, past what one
/// environment variable may hold, so it goes in on the container's stdin.
const AXE_JS: &str = include_str!("../vendor/axe-core/axe.min.js");

/// `docker` with `input` on its stdin, written while its output is read.
async fn docker_with_input(args: &[&str], input: impl Into<Vec<u8>>, max: usize) -> anyhow::Result<String> {
    let input: Vec<u8> = input.into();
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut child = tokio::process::Command::new("docker")
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdin = child.stdin.take().ok_or_else(|| anyhow::anyhow!("docker's stdin"))?;
    let feed = tokio::spawn(async move {
        let _ = stdin.write_all(&input).await;
    });
    // What the container writes is read up to `max` (its page's code runs in there): never more.
    let (mut stdout, mut stderr) = (child.stdout.take().ok_or_else(|| anyhow::anyhow!("docker's stdout"))?, child.stderr.take().ok_or_else(|| anyhow::anyhow!("docker's stderr"))?);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let (mut stdout, mut stderr) = ((&mut stdout).take(max as u64 + 1), (&mut stderr).take(64 << 10));
    let (read, _) = tokio::join!(stdout.read_to_end(&mut out), stderr.read_to_end(&mut err));
    read?;
    if out.len() > max {
        let _ = child.kill().await;
        anyhow::bail!("docker {}: over {max} bytes of output", args.first().unwrap_or(&""));
    }
    let status = child.wait().await?;
    let _ = feed.await;
    anyhow::ensure!(status.success(), "docker {}: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&err).trim());
    Ok(String::from_utf8_lossy(&out).trim().to_string())
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        RuntimeConfig {
            domain: "preview.localhost".into(),
            scheme: "http".into(),
            wait: Duration::from_secs(60),
            start_timeout: Duration::from_secs(600),
            dashboard: None,
            screenshot_image: SCREENSHOT_IMAGE.into(),
            screenshot_command: SCREENSHOT_COMMAND.into(),
            warm_for: Duration::from_secs(8 * 3600),
            warm_max: 32,
            visitor_recheck: Duration::from_secs(300),
            intercept_dir: None,
            intercept_private: None,
            networks: NETWORKS,
            build_timeout: Duration::from_secs(3600),
            images_max_bytes: 20 << 30,
            dockerfile_image_max_bytes: 8 << 30,
            builds_dir: None,
            context_max_bytes: 2 << 30,
            builder_memory_mb: 4096,
            builder_cpus: 2.0,
            build_free_disk_min_bytes: 16 << 30,
            worker_backoff: Duration::from_secs(10),
            service_disk_max_bytes: 10 << 30,
        }
    }
}

/// How often the bases of projects' own preview domains are read.
const DOMAINS_FOR: Duration = Duration::from_secs(10);

pub struct Runtime {
    cfg: RuntimeConfig,
    /// Services swapped for a laptop's process (`roll preview swap`), by preview and service.
    swaps: Mutex<HashMap<(String, String), crate::ports::Laptop>>,
    /// Projects' own preview domains' bases, read every [`DOMAINS_FOR`] by a task of their own: every request is matched against them.
    domains: Mutex<Arc<std::collections::HashSet<String>>>,
    iso: Arc<dyn Isolation>,
    trees: Arc<dyn Trees>,
    store: Arc<Store>,
    engine: OnceLock<Weak<Engine>>,
    /// In a cluster, a preview's services run on the holder of its lease (`preview:<id>`):
    /// requests for their hosts are forwarded there.
    cluster: OnceLock<Arc<roll_cluster::Cluster>>,
    me: Weak<Runtime>,
    live: Mutex<HashMap<(String, String), Arc<Live>>>,
    client: Client<HttpConnector, Body>,
    /// When building [`BROWSERS_IMAGE`] last failed (a node without npm's registry, say): not
    /// tried again for [`BROWSERS_RETRY`], so screenshots don't each wait on a build that fails.
    browsers_failed: Mutex<Option<std::time::Instant>>,
    /// One build of [`BROWSERS_IMAGE`] at a time (screenshots may run side by side).
    browsers_building: tokio::sync::Mutex<()>,
    /// Held while a preview's egress proxy is checked and (re)made: its services start at once,
    /// and two makes under the one name would refuse each other (or one remove the other's).
    egress_making: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Held by the pass over running services' disks ([`Runtime::bound_disks`]).
    disks: Arc<tokio::sync::Mutex<()>>,
    /// What tells a preview's interception (rolld, from roll secrets), set once.
    intercepts: OnceLock<Arc<dyn crate::ports::Intercepts>>,
    /// How `bypass_issuers`' keys are fetched (rolld's guarded client), set once; none: no token
    /// opens anything.
    oidc: OnceLock<Arc<dyn roll_oidc::Fetch + Send + Sync>>,
    /// Their issuers' keys, cached by roll-oidc's rules. A token's verdict is never kept.
    oidc_keys: Arc<roll_oidc::Keys>,
    /// What each preview's activity said here of why a token GitHub signed wasn't let in by a
    /// rule with no subject (the mirror can't say which repository that is): each reason once.
    oidc_told: Mutex<std::collections::HashSet<(String, &'static str)>>,
    /// Each preview's interception socket being served here: what it covers, and its listener.
    intercepting: Mutex<HashMap<String, (String, tokio::task::AbortHandle)>>,
    /// One build of each [`BuildRef`] at a time: a second start of the revision waits for it,
    /// then runs from what it kept.
    builds: Mutex<HashMap<BuildRef, Arc<tokio::sync::Mutex<()>>>>,
    /// What each preview's activity was told about a service's builds running at each start
    /// (preview, service, why): each once, gone with the service.
    told_rebuilds: Mutex<std::collections::HashSet<(String, String, String)>>,
    /// The fleet's egress proxy ([`fleet_egress`]): what it refused of each preview's, for its
    /// activity, and each preview's interception, read again when it's due.
    fleet_refused: Mutex<HashMap<String, Vec<String>>>,
    fleet_interceptors: Mutex<HashMap<String, fleet_egress::Kept>>,
    /// Why this node's egress proxy isn't serving, when it was asked to and couldn't
    /// ([`Runtime::fleet_egress_down`]): a closed job doesn't start here meanwhile.
    fleet_egress_down: Mutex<Option<String>>,
    /// The builders a repo's own Dockerfile is built on ([`crate::image_builder`]).
    image_builders: crate::image_builder::Builders,
    /// Builds that succeeded and couldn't be kept for what they left ([`Unkeepable`]), and why:
    /// their revision builds at each start instead of in a task of its own that keeps nothing.
    /// In memory: a daemon that starts finds out again, once.
    unkeepable: Mutex<HashMap<BuildRef, String>>,
    /// The latest requests to each preview's services through this node (newest last), at most
    /// [`REQUESTS_KEPT`] a preview, gone with its last service. Each with whose it was, where
    /// its visitor has the feedback button ([`OwnVisit`]): never kept anywhere else.
    requests: Mutex<HashMap<String, RequestLog>>,
    /// What each preview here still sends, and the containers of those that went to another node
    /// ([`code_preview::leaving`]).
    sending: Mutex<HashMap<String, Sending>>,
    leaving: Leaving,
}

/// A preview's latest requests, newest last, each with the visit it was of (if any).
type RequestLog = std::collections::VecDeque<(crate::RequestLine, Option<OwnVisit>)>;

/// How many of a preview's latest requests are kept.
pub const REQUESTS_KEPT: usize = 200;

const BROWSERS_RETRY: Duration = Duration::from_secs(3600);

/// The first 16 hex digits of the SHA-256 of `parts`, each ended by a newline: what tells a
/// cache volume's name apart from one whose readable part reads the same.
fn name_digest(parts: &[&str]) -> String {
    use roll_crypto::sha2::Digest as _;
    let mut h = roll_crypto::sha2::Sha256::new();
    for p in parts {
        h.update(p.as_bytes());
        h.update(b"\n");
    }
    hex::encode(&h.finalize()[..8])
}

/// A repo's cache volume: the repo's name as a label, to read, and a digest of its exact name,
/// so two repos whose names read the same as labels (`acme/web`, `acme-web`) never share one.
pub fn cache_name(repo: &str) -> String {
    format!("roll-previews-cache-{}-{}", crate::label_part(repo, 40), name_digest(&[repo]))
}

/// What a repo's cache volume was named before its name held a digest: no job mounts it any
/// more, and it goes when the repo's cache does.
fn old_cache_name(repo: &str) -> String {
    format!("roll-previews-cache-{}", crate::label_part(repo, 40))
}

/// The cache volume of one preview's own, for code from outside its repo: named for the repo and
/// the preview, under a prefix no repo's volume has.
pub fn own_cache_name(repo: &str, preview: &str) -> String {
    format!("roll-previews-own-cache-{}-{}", crate::label_part(repo, 40), name_digest(&[repo, preview]))
}

/// The cache a preview's jobs take. The repo's own code shares the repo's package cache. Code
/// from outside the repo ([`crate::ports::Target::untrusted`]) never touches that one, to read
/// or to write: its preview has a cache of its own, empty at first and gone with the preview.
fn job_cache(repo: &str, preview: &str, untrusted: bool) -> Cache {
    match untrusted {
        true => Cache { name: own_cache_name(repo, preview), repo: None },
        false => Cache { name: cache_name(repo), repo: Some(repo.to_string()) },
    }
}

/// The longest line [`Runtime::timed_lines`] keeps (bytes of its text; a stamp is ~31 more).
const TIMED_LINE_MAX: usize = 16 << 10;
/// The most of a stream's output [`Runtime::timed_lines`] holds (its newest lines), and reads.
const TIMED_KEEP_MAX: usize = 4 << 20;
const TIMED_READ_MAX: u64 = 64 << 20;
/// How long [`Runtime::timed_lines`] reads before it gives up (nothing: no groups).
const TIMED_READ_FOR: Duration = Duration::from_secs(10);

/// One stream of `docker logs --timestamps` (`2026-11-18T10:00:00.123456789Z text`) as `(ms,
/// stderr, text)`, oldest first: read a line at a time, a line's bytes past [`TIMED_LINE_MAX`]
/// dropped as they come (its text then cut on a character), its newest lines up to `keep` bytes
/// held. A line without a stamp takes the one before's.
async fn read_timed<R: tokio::io::AsyncRead + Unpin>(r: R, stderr: bool, keep: usize) -> Vec<(i64, bool, String)> {
    use tokio::io::AsyncBufReadExt;
    let mut r = tokio::io::BufReader::new(tokio::io::AsyncReadExt::take(r, TIMED_READ_MAX));
    let (mut out, mut held, mut last) = (std::collections::VecDeque::new(), 0, 0);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        // Up to the newline, holding at most a stamp and TIMED_LINE_MAX of text.
        let mut ended = false;
        while !ended {
            let Ok(chunk) = r.fill_buf().await else { break };
            if chunk.is_empty() {
                break;
            }
            let (n, nl) = match chunk.iter().position(|b| *b == b'\n') {
                Some(i) => (i + 1, true),
                None => (chunk.len(), false),
            };
            let room = (TIMED_LINE_MAX + 64).saturating_sub(buf.len());
            buf.extend_from_slice(&chunk[..(n - nl as usize).min(room)]);
            r.consume(n);
            ended = nl;
        }
        if buf.is_empty() && !ended {
            break;
        }
        let l = String::from_utf8_lossy(&buf);
        let l: &str = &l;
        let (ts, text) = l.split_once(' ').unwrap_or((l, ""));
        let text = match humantime::parse_rfc3339(ts) {
            Ok(t) => {
                last = t.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
                text
            }
            Err(_) => l,
        };
        let mut end = text.len().min(TIMED_LINE_MAX);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        held += end;
        out.push_back((last, stderr, text[..end].to_string()));
        while held > keep {
            held -= out.pop_front().map(|l| l.2.len()).unwrap_or(held);
        }
    }
    out.into()
}

/// A service's stdout and stderr as one, by their stamps (each stream's lines in their order),
/// its last `lines`.
fn merge_timed(mut out: Vec<(i64, bool, String)>, err: Vec<(i64, bool, String)>, lines: usize) -> Vec<(i64, bool, String)> {
    out.extend(err);
    out.sort_by_key(|l| l.0);
    let skip = out.len().saturating_sub(lines);
    out.drain(..skip);
    out
}

/// The relay a forwarded connection goes through: busybox's `nc`.
const FORWARD_IMAGE: &str = "alpine:3.20";

/// A forwarded connection's relay: its stdio, both ways; its container removed when it's dropped
/// (a killed `docker run` client leaves the container running).
struct Relay {
    _child: tokio::process::Child,
    name: String,
    stdin: tokio::process::ChildStdin,
    stdout: tokio::process::ChildStdout,
}

impl Drop for Relay {
    fn drop(&mut self) {
        let name = std::mem::take(&mut self.name);
        if let Ok(h) = tokio::runtime::Handle::try_current() {
            // Again a moment later: a connection dropped before Docker had made the container
            // removed nothing the first time.
            h.spawn(async move {
                code_preview::docker::remove(&name).await;
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                code_preview::docker::remove(&name).await;
            });
        }
    }
}

impl tokio::io::AsyncRead for Relay {
    fn poll_read(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &mut tokio::io::ReadBuf<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.stdout).poll_read(cx, buf)
    }
}

impl tokio::io::AsyncWrite for Relay {
    fn poll_write(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &[u8]) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.stdin).poll_write(cx, buf)
    }
    fn poll_flush(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.stdin).poll_flush(cx)
    }
    fn poll_shutdown(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.stdin).poll_shutdown(cx)
    }
}

/// A child's stdout that keeps the child (killed when dropped) for as long as it's read.
struct ChildOut {
    _child: tokio::process::Child,
    out: tokio::process::ChildStdout,
}

impl tokio::io::AsyncRead for ChildOut {
    fn poll_read(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &mut tokio::io::ReadBuf<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.out).poll_read(cx, buf)
    }
}

/// The container of a service: every one roll previews makes starts with `roll-previews-`.
pub fn container_name(host: &str) -> String {
    format!("roll-previews-{host}")
}

/// The build a service's `build` is kept as, per preview, service and revision (an earlier push
/// `web@<revision>` and a run on a copy `web@flows` share `web`'s).
pub fn build_ref(preview: &str, service: &str, revision: &str) -> BuildRef {
    let base = service.split('@').next().unwrap_or(service);
    BuildRef::own(preview, base, revision)
}

/// The variables that send a job's requests through its preview's egress proxy, the one way out
/// of a closed network: the same for every preview.
fn egress_proxy_env() -> Vec<(String, String)> {
    let proxy = format!("http://{EGRESS_ALIAS}:3128");
    let mut env: Vec<(String, String)> = ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"].into_iter().map(|k| (k.to_string(), proxy.clone())).collect();
    env.extend(["NO_PROXY", "no_proxy"].into_iter().map(|k| (k.to_string(), "host.docker.internal,localhost,127.0.0.1".to_string())));
    env
}

/// A revision as the activity shows it.
fn short_revision(revision: &str) -> String {
    revision.strip_prefix("cs_").unwrap_or(revision).chars().take(10).collect()
}

/// The end of a job's output: its last `n` lines.
fn last_lines(text: &str, n: usize) -> &str {
    let text = text.trim_end();
    match text.char_indices().filter(|(_, c)| *c == '\n').map(|(i, _)| i).collect::<Vec<_>>().iter().rev().nth(n.saturating_sub(1)) {
        Some(&i) => &text[i + 1..],
        None => text,
    }
}

impl Runtime {
    pub fn new(cfg: RuntimeConfig, iso: Arc<dyn Isolation>, trees: Arc<dyn Trees>, store: Arc<Store>) -> Arc<Runtime> {
        let image_builders = crate::image_builder::Builders::new(crate::image_builder::Config {
            prefix: "roll-previews".into(),
            dir: cfg.builds_dir.clone(),
            networks: cfg.networks,
            proxy_image: cfg.screenshot_image.clone(),
            memory_mb: cfg.builder_memory_mb,
            cpus: cfg.builder_cpus,
            cache_gb: 5,
            free_disk_min: cfg.build_free_disk_min_bytes,
            // A running build is stopped once half of that is gone, or once it has written
            // twice what its image may be (its layers, and as much again in the stages before).
            disk_floor: cfg.build_free_disk_min_bytes / 2,
            build_disk_max: cfg.dockerfile_image_max_bytes.saturating_mul(2),
            usage_every: Duration::from_secs(10),
        });
        Arc::new_cyclic(|me| Runtime {
            domains: Mutex::default(),
            image_builders,
            cfg,
            iso,
            trees,
            store,
            engine: OnceLock::new(),
            cluster: OnceLock::new(),
            me: me.clone(),
            live: Mutex::new(HashMap::new()),
            browsers_failed: Mutex::new(None),
            browsers_building: tokio::sync::Mutex::new(()),
            egress_making: Mutex::new(HashMap::new()),
            disks: Arc::default(),
            intercepts: OnceLock::new(),
            oidc: OnceLock::new(),
            oidc_keys: Arc::default(),
            oidc_told: Mutex::default(),
            intercepting: Mutex::new(HashMap::new()),
            requests: Mutex::new(HashMap::new()),
            sending: Mutex::default(),
            leaving: Leaving::default(),
            builds: Mutex::new(HashMap::new()),
            told_rebuilds: Mutex::default(),
            fleet_refused: Mutex::default(),
            fleet_interceptors: Mutex::default(),
            fleet_egress_down: Mutex::default(),
            unkeepable: Mutex::default(),
            swaps: Mutex::new(HashMap::new()),
            client: Client::builder(TokioExecutor::new()).build_http(),
        })
    }

    /// Connect to the engine (which builds services' environments), read the projects' own domains from here on, and start the idle
    /// reaper.
    pub fn attach(self: &Arc<Self>, engine: &Arc<Engine>) {
        let _ = self.engine.set(Arc::downgrade(engine));
        self.read_domains();
        let this = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(DOMAINS_FOR).await;
                let Some(rt) = this.upgrade() else { return };
                let _ = tokio::task::spawn_blocking(move || rt.read_domains()).await;
            }
        });
        let this = Arc::downgrade(self);
        tokio::spawn(async move {
            // What a previous process left of kept builds (a crash, a preview deleted meanwhile)
            // and of image builders (one that stopped mid-build).
            if let Some(rt) = this.upgrade() {
                if rt.iso.name() == "docker" && rt.iso.can().images {
                    rt.image_builders.remove_leftovers().await;
                }
                rt.prune_builds().await;
            }
            let mut tick = tokio::time::interval(Duration::from_secs(15));
            tick.tick().await;
            loop {
                tick.tick().await;
                let Some(rt) = this.upgrade() else { return };
                rt.reap().await;
                // Apart from the reaper (measuring a layer reads its files), one pass at a time.
                if let Ok(turn) = rt.disks.clone().try_lock_owned() {
                    tokio::spawn(async move {
                        rt.bound_disks().await;
                        drop(turn);
                    });
                }
            }
        });
    }

    /// What tells each preview's interception (docs/previews.md, "Keys a preview never holds").
    pub fn set_intercepts(&self, i: Arc<dyn crate::ports::Intercepts>) {
        let _ = self.intercepts.set(i);
    }

    /// How `bypass_issuers`' keys are fetched: rolld's guarded client (public addresses, no
    /// redirects, bounded reads), as roll secrets' identities fetch theirs.
    pub fn set_oidc_fetch(&self, f: Arc<dyn roll_oidc::Fetch + Send + Sync>) {
        let _ = self.oidc.set(f);
    }

    /// Serve preview hosts on their preview's holder, and stop a preview's containers here when
    /// its lease moves to another node: its workers at once, a web service once it has sent what it
    /// was sending ([`code_preview::leaving`]).
    pub fn set_cluster(self: &Arc<Self>, cluster: Arc<roll_cluster::Cluster>) {
        let mut ownership = cluster.subscribe_ownership();
        let _ = self.cluster.set(cluster);
        let this = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some(o) = ownership.recv().await {
                let roll_cluster::Ownership::Lost { key } = o else { continue };
                let Some(preview) = key.strip_prefix("preview:") else { continue };
                let Some(rt) = this.upgrade() else { return };
                let lives: Vec<((String, String), Arc<Live>)> = rt.live.lock().iter().filter(|((p, _), _)| p == preview).map(|(k, l)| (k.clone(), l.clone())).collect();
                let handoff = rt.cluster.get().map_or(Duration::ZERO, |c| c.config().handoff_timeout);
                let sending = rt.sending.lock().remove(preview).unwrap_or_default();
                let mut left = Vec::new();
                for ((p, s), live) in lives {
                    info!(preview = %p, service = %s, "the preview moved to another node; stopping its service here");
                    let until = tokio::time::Instant::now() + handoff.min(*live.sleep_after.lock());
                    left.extend(rt.halt(&p, &s, &live, None, true).await.map(|l| (l, until)));
                    rt.forget(&(p, s), live);
                }
                // Its request log is the new holder's now, and the builds this node kept of it go
                // (ones kept for every node are the new holder's to start from).
                rt.requests.lock().remove(preview);
                let (key, preview) = (key.clone(), preview.to_string());
                tokio::spawn(async move {
                    futures::future::join_all(left.into_iter().map(|(l, until)| rt.leaving.end(&*rt.iso, l, &sending, until))).await;
                    // Here again: what's left is what it runs with.
                    if rt.cluster.get().is_some_and(|c| c.owns(&key)) {
                        return;
                    }
                    if rt.iso.can().builds == Keeps::Image {
                        rt.drop_builds(&preview, None).await;
                    }
                    // Its network was this node's: its new holder makes its own.
                    rt.drop_network(&preview).await;
                });
            }
        });
    }

    fn engine(&self) -> anyhow::Result<Arc<Engine>> {
        self.engine.get().and_then(Weak::upgrade).ok_or_else(|| anyhow::anyhow!("the preview runtime isn't attached"))
    }

    fn live(&self, preview: &str, service: &str) -> Arc<Live> {
        self.live
            .lock()
            .entry((preview.to_string(), service.to_string()))
            .or_insert_with(|| {
                Arc::new(Live {
                    phase: watch::channel(Phase::Stopped).0,
                    stops: std::sync::atomic::AtomicU64::new(0),
                    container: Mutex::new(None),
                    head: Mutex::new(None),
                    last_request: Mutex::new(Instant::now()),
                    started: Mutex::new(None),
                    sleep_after: Mutex::new(Duration::from_secs(600)),
                    lifecycle: tokio::sync::Mutex::new(()),
                    waking: Mutex::new(None),
                    wakes: Mutex::new(Default::default()),
                    worker: Default::default(),
                    asked: Mutex::new(None),
                    exits: Mutex::new((0, None)),
                })
            })
            .clone()
    }

    /// Drop a stopped service's entry, unless something took it meanwhile (a request whose start
    /// must stay serialised with the stop: a fresh entry would start a second container under
    /// the same name).
    fn forget(&self, key: &(String, String), live: Arc<Live>) {
        let mut map = self.live.lock();
        // Held by the map and by `live`, nothing else.
        if map.get(key).is_some_and(|l| Arc::ptr_eq(l, &live)) && Arc::strong_count(&live) == 2 {
            map.remove(key);
        }
    }

    /// A container's output as it goes, kept by the engine (masked) under the head it started at.
    async fn keep_output(&self, preview: &str, service: &str, live: &Live, ok: bool, output: &str) {
        let head = live.head.lock().take();
        if let (Some(head), Ok(e)) = (head, self.engine()) {
            e.keep_start(preview, service, &head, ok, output).await;
        }
    }

    /// Stop a service. When it was the preview's last web service awake here, its workers stop
    /// with it ([`Runtime::rest_workers`]).
    async fn stop(&self, preview: &str, service: &str, live: &Live, why: Option<String>) {
        self.halt(preview, service, live, why, false).await;
        if !live.is_worker() {
            self.rest_workers(preview).await;
        }
    }

    /// Stop one service's container, and nothing else. `leaves`: the preview goes to another node;
    /// a web service's container is only given back, to be stopped by [`Leaving::end`].
    async fn halt(&self, preview: &str, service: &str, live: &Live, why: Option<String>, leaves: bool) -> Option<Left> {
        // Stopped on purpose: whatever asked for it by itself no longer holds it up (a worker put
        // to sleep by hand stays asleep, however lately it was woken).
        live.asked.lock().take();
        live.stops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let _turn = live.lifecycle.lock().await;
        let name = live.container.lock().take();
        let mut left = None;
        let output = match name {
            Some(name) => {
                // Its output goes with its container: kept first (a sleep, a redeploy).
                let out = self.iso.logs_tail(&name, KEEP_LINES).await;
                if leaves && !live.is_worker() {
                    left = Some(self.leaving.begin(&name));
                } else {
                    self.iso.release(&name).await;
                }
                Some(out)
            }
            None => None,
        };
        if let Some(out) = output {
            self.keep_output(preview, service, live, true, &out).await;
        }
        let ran = live.started.lock().take().map(|t| t.elapsed().as_millis() as i64).unwrap_or(0);
        let was_running = matches!(*live.phase.borrow(), Phase::Running { .. } | Phase::Starting);
        // `Starting` here is a start asked for after this stop (none runs while it holds the
        // lock): it's queued behind it, so its waiters keep waiting for it.
        live.phase.send_if_modified(|p| {
            if matches!(p, Phase::Starting) {
                return false;
            }
            *p = Phase::Stopped;
            true
        });
        if (was_running || ran > 0)
            && let Ok(e) = self.engine()
        {
            e.observed(preview, service, ServiceState::Sleeping, why, ran).await;
        }
        left
    }

    async fn reap(&self) {
        let warm = self.iso.name() == "docker" && !self.cfg.warm_for.is_zero() && self.cfg.warm_max > 0;
        let all: Vec<((String, String), Arc<Live>)> = self.live.lock().iter().map(|(k, l)| (k.clone(), l.clone())).collect();
        let (mut idle, mut frozen) = (Vec::new(), Vec::new());
        for (key, live) in all {
            let phase = live.phase.borrow().clone();
            match phase {
                // A worker has no requests to count: it's never idle by itself (below).
                Phase::Running { .. } if !live.is_worker() && live.last_request.lock().elapsed() > *live.sleep_after.lock() => idle.push((key, live)),
                Phase::Frozen { since, .. } => frozen.push((since, key, live)),
                _ => {}
            }
        }
        // Frozen long enough, or past the node's room (oldest first, leaving room for those
        // about to freeze): stopped for good.
        frozen.sort_by_key(|(since, ..)| *since);
        let over = frozen.len().saturating_sub(self.cfg.warm_max.saturating_sub(if warm { idle.len() } else { 0 }));
        for (i, (since, (p, s), live)) in frozen.into_iter().enumerate() {
            if !warm || i < over || since.elapsed() > self.cfg.warm_for {
                info!(preview = %p, service = %s, "preview service frozen long enough; stopping");
                self.stop(&p, &s, &live, None).await;
            }
        }
        for ((p, s), live) in idle {
            if warm && self.freeze(&p, &s, &live).await {
                continue;
            }
            info!(preview = %p, service = %s, "preview service idle; stopping");
            self.stop(&p, &s, &live, None).await;
        }
        self.tend_workers().await;
    }

    /// What the timer does every 15 s, once: idle services sleep, and workers follow their
    /// preview's web services (a test's way to make that pass now).
    #[doc(hidden)]
    pub async fn tick(&self) {
        self.reap().await;
    }

    /// Count the preview's services here idle after `after` without a request, until their next
    /// start reads the project's `sleep_after` again (a test's: a project's is a minute at least).
    #[doc(hidden)]
    pub fn idle_after(&self, preview: &str, after: Duration) {
        for (_, live) in self.live.lock().iter().filter(|((p, _), _)| p == preview) {
            *live.sleep_after.lock() = after;
        }
    }

    /// Whether one of the preview's web services is awake here (running or starting): what its
    /// workers run beside. Never a worker, and never a run at a tag (`web@<revision>`, an earlier
    /// push or a run on a copy of the data: those aren't the preview's services).
    fn web_awake(&self, preview: &str) -> bool {
        self.live.lock().iter().any(|((p, s), l)| p == preview && !s.contains('@') && !l.is_worker() && matches!(*l.phase.borrow(), Phase::Running { .. } | Phase::Starting))
    }

    /// A worker asked for by itself (a wake, a terminal) within its `sleep_after`: it stays up
    /// that long with no web service awake, as a preview woken by hand does.
    fn held(live: &Live) -> bool {
        live.asked.lock().is_some_and(|at| at.elapsed() <= *live.sleep_after.lock())
    }

    /// Start the preview's workers beside `by`, a service of its that is waking. A worker wakes
    /// none, and neither does a run at a tag.
    fn wake_workers(self: &Arc<Self>, preview: &str, by: &str) {
        if by.contains('@') {
            return;
        }
        let Ok(services) = self.store.services(preview) else { return };
        if services.iter().any(|s| s.name == by && s.worker) {
            return;
        }
        for w in services.iter().filter(|s| s.worker) {
            self.start_beside(preview, &w.name);
        }
    }

    /// Start a worker that isn't up, unless it exited lately and its wait isn't over. Nothing
    /// asked for it: neither its own clock nor its preview's is touched, so a worker that keeps
    /// exiting never reads as someone using the preview.
    fn start_beside(self: &Arc<Self>, preview: &str, service: &str) {
        let live = self.live(preview, service);
        live.worker.store(true, std::sync::atomic::Ordering::Relaxed);
        if live.exits.lock().1.is_some_and(|at| at > Instant::now()) {
            return;
        }
        let begins = live.phase.send_if_modified(|p| {
            let down = matches!(p, Phase::Stopped | Phase::Failed(_));
            if down {
                *p = Phase::Starting;
            }
            down
        });
        if begins {
            let (this, p, s) = (self.clone(), preview.to_string(), service.to_string());
            tokio::spawn(async move { this.start(&p, &s, &live).await });
        }
    }

    /// The preview's workers stop once none of its web services is awake here: they sleep with
    /// them. One asked for by itself lately stays for its `sleep_after` ([`Runtime::held`]).
    /// Stopped, never frozen: a paused worker would hold its queue's connection and its jobs'
    /// locks for as long as its preview slept.
    async fn rest_workers(&self, preview: &str) {
        if self.web_awake(preview) {
            return;
        }
        let workers: Vec<(String, Arc<Live>)> = self.live.lock().iter().filter(|((p, _), l)| p == preview && l.is_worker()).map(|((_, s), l)| (s.clone(), l.clone())).collect();
        for (s, live) in workers {
            let up = matches!(*live.phase.borrow(), Phase::Running { .. } | Phase::Starting);
            if up && !Self::held(&live) {
                info!(%preview, service = %s, "the preview's web services sleep; stopping its worker");
                self.halt(preview, &s, &live, None, false).await;
            }
        }
    }

    /// Each worker here against its preview's web services: one that runs with none awake (and
    /// wasn't asked for by itself lately) stops; one whose command exited is noted, and started
    /// again after its wait ([`RuntimeConfig::worker_backoff`]); one that's down while a web
    /// service is awake (a redeploy, an exit whose wait is over) starts.
    async fn tend_workers(&self) {
        let Some(me) = self.me.upgrade() else { return };
        let workers: Vec<((String, String), Arc<Live>)> = self.live.lock().iter().filter(|(_, l)| l.is_worker()).map(|(k, l)| (k.clone(), l.clone())).collect();
        for ((p, s), live) in workers {
            let phase = live.phase.borrow().clone();
            let wanted = self.web_awake(&p) || Self::held(&live);
            match phase {
                Phase::Running { .. } if !wanted => {
                    info!(preview = %p, service = %s, "nothing of the preview is awake; stopping its worker");
                    self.halt(&p, &s, &live, None, false).await;
                }
                Phase::Running { .. } => {
                    let name = live.container.lock().clone();
                    if let Some(name) = name
                        && !self.iso.running(&name).await
                    {
                        self.worker_exited(&p, &s, &live).await;
                    }
                }
                Phase::Stopped | Phase::Failed(_) if wanted => {
                    // Still one of the preview's workers (a push may have dropped it, or made it
                    // a web service): one that isn't is forgotten, never started.
                    match self.store.services(&p).map(|v| v.iter().any(|x| x.name == s && x.worker)) {
                        Ok(true) => me.start_beside(&p, &s),
                        Ok(false) => {
                            live.worker.store(false, std::sync::atomic::Ordering::Relaxed);
                            self.forget(&(p, s), live);
                        }
                        Err(_) => {}
                    }
                }
                _ => {}
            }
        }
    }

    /// How long a worker that just exited (after running `ran`) or didn't start waits before
    /// its next start, counted from now.
    fn again_in(&self, live: &Live, ran: Duration) -> Duration {
        let base = self.cfg.worker_backoff;
        let mut exits = live.exits.lock();
        // A run that lasted is a new start, not the same crash again.
        if ran >= base * 6 {
            exits.0 = 0;
        }
        exits.0 += 1;
        let wait = (base * 2u32.pow(exits.0.min(6) - 1)).min(base * 30);
        exits.1 = Some(Instant::now() + wait);
        wait
    }

    /// A running worker's command exited: its output is kept as a failed start's is, its running
    /// time counted, and the preview's activity says so and when it's started again.
    async fn worker_exited(&self, preview: &str, service: &str, live: &Live) {
        let turn = live.lifecycle.lock().await;
        if !matches!(*live.phase.borrow(), Phase::Running { .. }) {
            return;
        }
        // Looked at again in its turn: a stop and a start may have gone by since.
        let Some(name) = live.container.lock().clone() else { return };
        if self.iso.running(&name).await {
            return;
        }
        live.container.lock().take();
        let (output, tail) = (self.iso.logs_tail(&name, KEEP_LINES).await, self.iso.logs_tail(&name, 30).await);
        self.iso.release(&name).await;
        self.keep_output(preview, service, live, false, &output).await;
        let ran = live.started.lock().take().map(|t| t.elapsed()).unwrap_or_default();
        let wait = self.again_in(live, ran);
        let e = format!("its command exited; starting it again in {} s", wait.as_secs().max(1));
        let error = if tail.trim().is_empty() { e.clone() } else { format!("{e}\n\n{}", tail.trim_end()) };
        // Its output's tail is its code's words: masked as its logs are, or left out.
        let error = match self.engine() {
            Ok(en) => en.mask_text(preview, &error).await.unwrap_or(e),
            Err(_) => e,
        };
        warn!(%preview, %service, "the preview's worker exited");
        live.phase.send_replace(Phase::Failed(error.clone()));
        drop(turn);
        if let Ok(en) = self.engine() {
            en.observed(preview, service, ServiceState::Failed, Some(error.chars().take(4000).collect()), ran.as_millis() as i64).await;
        }
    }

    /// Freeze an idle service (`docker pause`) instead of stopping it: reported asleep, as a stop
    /// is. `false`: it couldn't be (the caller stops it). A request that raced the pause (it saw
    /// `Running` and went to the container) thaws it again at once.
    async fn freeze(&self, preview: &str, service: &str, live: &Live) -> bool {
        let turn = live.lifecycle.lock().await;
        let phase = live.phase.borrow().clone();
        let Phase::Running { addr } = phase else { return true };
        let checked = Instant::now();
        // A request since the reaper looked: not idle after all.
        if live.last_request.lock().elapsed() <= *live.sleep_after.lock() {
            return true;
        }
        let Some(name) = live.container.lock().clone() else { return false };
        if code_preview::docker::docker(&["pause", &name]).await.is_err() {
            return false;
        }
        live.phase.send_replace(Phase::Frozen { addr, since: Instant::now() });
        let raced = *live.last_request.lock() >= checked;
        if raced {
            if code_preview::docker::docker(&["unpause", &name]).await.is_ok() {
                live.phase.send_replace(Phase::Running { addr });
                return true;
            }
            return false;
        }
        let ran = live.started.lock().take().map(|t| t.elapsed().as_millis() as i64).unwrap_or(0);
        drop(turn);
        info!(%preview, %service, "preview service idle; frozen");
        if let Ok(e) = self.engine() {
            e.observed(preview, service, ServiceState::Sleeping, None, ran).await;
        }
        // Frozen is asleep: its workers sleep with it (stopped; `rest_workers` says why).
        self.rest_workers(preview).await;
        true
    }

    /// Thaw a frozen service (`docker unpause`): where it answers, or `None` when it isn't frozen
    /// any more or won't thaw (its container removed; the caller starts it as usual).
    async fn thaw(&self, preview: &str, service: &str, live: &Live) -> Option<SocketAddr> {
        let turn = live.lifecycle.lock().await;
        let phase = live.phase.borrow().clone();
        let Phase::Frozen { addr, .. } = phase else { return None };
        let name = live.container.lock().clone();
        let thawed = match &name {
            Some(name) => code_preview::docker::docker(&["unpause", name]).await.is_ok(),
            None => false,
        };
        if !thawed {
            let name = live.container.lock().take();
            if let Some(name) = name {
                self.iso.release(&name).await;
            }
            live.phase.send_replace(Phase::Stopped);
            return None;
        }
        *live.started.lock() = Some(Instant::now());
        live.phase.send_replace(Phase::Running { addr });
        drop(turn);
        if let Ok(e) = self.engine() {
            e.observed(preview, service, ServiceState::Running, None, 0).await;
        }
        // Its workers were stopped when it froze: they start again beside it.
        if let Some(me) = self.me.upgrade() {
            me.wake_workers(preview, service);
        }
        Some(addr)
    }

    /// The container a terminal in the service goes into: started (or thawed) if it isn't
    /// running, waited for up to 60 s, and used from then on (as a request would).
    pub async fn shell_container(self: &Arc<Self>, preview: &str, service: &str) -> anyhow::Result<String> {
        match self.ready(preview, service, Duration::from_secs(60)).await {
            Ok(_) => {}
            Err(Unavailable::Starting) => anyhow::bail!("{service} is still starting: try again in a moment"),
            Err(Unavailable::NotFound) => anyhow::bail!("{service} isn't running on this node"),
            Err(Unavailable::Failed(e)) => anyhow::bail!("{service} didn't start: {e}"),
        }
        let live = self.live(preview, service);
        let name = live.container.lock().clone();
        name.ok_or_else(|| anyhow::anyhow!("{service} isn't running on this node"))
    }

    /// The service is in use through a terminal: its idle clock starts again.
    pub fn hold(&self, preview: &str, service: &str) {
        if let Some(live) = self.live.lock().get(&(preview.to_string(), service.to_string())) {
            *live.last_request.lock() = Instant::now();
            *live.asked.lock() = Some(Instant::now());
        }
        if let Ok(e) = self.engine() {
            e.touched(preview);
        }
    }

    /// Where a service answers, starting it if needed; waits up to `wait`.
    async fn ready(self: &Arc<Self>, preview: &str, service: &str, wait: Duration) -> Result<SocketAddr, Unavailable> {
        let live = self.live(preview, service);
        *live.last_request.lock() = Instant::now();
        *live.asked.lock() = Some(Instant::now());
        if let Ok(e) = self.engine() {
            e.touched(preview);
        }
        let mut rx = live.phase.subscribe();
        // Clone first: a borrow held through the match would deadlock `send_replace`.
        let mut phase = rx.borrow_and_update().clone();
        if matches!(phase, Phase::Frozen { .. }) {
            if let Some(addr) = self.thaw(preview, service, &live).await {
                return Ok(addr);
            }
            phase = rx.borrow_and_update().clone();
        }
        let start = match phase {
            Phase::Running { addr } | Phase::Frozen { addr, .. } => return Ok(addr),
            Phase::Starting => false,
            Phase::Stopped | Phase::Failed(_) => {
                *live.waking.lock() = Some(Instant::now());
                live.phase.send_replace(Phase::Starting);
                true
            }
        };
        if start {
            let (this, p, s, l) = (self.clone(), preview.to_string(), service.to_string(), live.clone());
            tokio::spawn(async move { this.start(&p, &s, &l).await });
            // A visit that wakes the preview wakes its workers too, beside the service it asked
            // for, not after it.
            self.wake_workers(preview, service);
        }
        let waited = tokio::time::timeout(wait, async {
            loop {
                if rx.changed().await.is_err() {
                    return Err(Unavailable::NotFound);
                }
                match rx.borrow_and_update().clone() {
                    Phase::Running { addr } => return Ok(addr),
                    Phase::Failed(e) => return Err(Unavailable::Failed(e)),
                    Phase::Stopped => return Err(Unavailable::NotFound),
                    Phase::Starting | Phase::Frozen { .. } => {}
                }
            }
        });
        waited.await.unwrap_or(Err(Unavailable::Starting))
    }

    async fn start(&self, preview: &str, service: &str, live: &Live) {
        let _turn = live.lifecycle.lock().await;
        // Another start (queued behind the same stop) got there first.
        if matches!(*live.phase.borrow(), Phase::Running { .. }) {
            live.waking.lock().take();
            return;
        }
        live.phase.send_replace(Phase::Starting);
        let asked = *live.waking.lock().get_or_insert_with(Instant::now);
        let started = self.start_inner(preview, service, live).await;
        live.waking.lock().take();
        match started {
            Ok(addr) => {
                {
                    let mut wakes = live.wakes.lock();
                    wakes.push_back(asked.elapsed());
                    if wakes.len() > WAKES_KEPT {
                        wakes.pop_front();
                    }
                }
                *live.started.lock() = Some(Instant::now());
                live.phase.send_replace(Phase::Running { addr });
                if let Ok(e) = self.engine() {
                    e.observed(preview, service, ServiceState::Running, None, 0).await;
                }
            }
            // A worker's start a stop overtook (its web services slept, a redeploy): it's down,
            // which isn't a failure to say or to wait out.
            Err(e) if live.is_worker() && superseded(&format!("{e:#}")) => {
                let name = live.container.lock().take();
                if let Some(name) = name {
                    self.iso.release(&name).await;
                }
                live.started.lock().take();
                live.head.lock().take();
                live.phase.send_replace(Phase::Stopped);
            }
            Err(e) => {
                let e = format!("{e:#}");
                // A worker that didn't start is started again, after a wait that grows.
                let e = match live.is_worker() {
                    true => format!("{e}; starting it again in {} s", self.again_in(live, Duration::ZERO).as_secs().max(1)),
                    false => e,
                };
                let name = live.container.lock().take();
                // Its whole output (kept, below) and its last 30 lines (the error).
                let (output, tail) = match name {
                    Some(name) => {
                        let out = (self.iso.logs_tail(&name, KEEP_LINES).await, self.iso.logs_tail(&name, 30).await);
                        self.iso.release(&name).await;
                        out
                    }
                    None => Default::default(),
                };
                self.keep_output(preview, service, live, false, &output).await;
                live.started.lock().take();
                let error = if tail.trim().is_empty() { e.clone() } else { format!("{e}\n\n{}", tail.trim_end()) };
                // Its output's tail is its code's words: masked as its logs are before it's kept
                // (the preview's view, the pull request's comment), or left out when the masks
                // can't be read.
                let error = match self.engine() {
                    Ok(en) => en.mask_text(preview, &error).await.unwrap_or(e),
                    Err(_) => e,
                };
                warn!(%preview, %service, error = %error.lines().next().unwrap_or(""), "preview service failed to start");
                live.phase.send_replace(Phase::Failed(error.clone()));
                if let Ok(en) = self.engine() {
                    en.observed(preview, service, ServiceState::Failed, Some(error.chars().take(4000).collect()), 0).await;
                }
            }
        }
    }

    /// A service's start, within [`RuntimeConfig::start_timeout`]; a `build` that runs first
    /// has [`RuntimeConfig::build_timeout`] of its own, and the start its whole time after it.
    async fn start_inner(&self, preview: &str, service: &str, live: &Live) -> anyhow::Result<SocketAddr> {
        let stops = live.stops.load(std::sync::atomic::Ordering::SeqCst);
        let late = || anyhow::anyhow!("didn't answer within {}s", self.cfg.start_timeout.as_secs());
        let mut by = tokio::time::Instant::now() + self.cfg.start_timeout;
        let (t, mut job) = tokio::time::timeout_at(by, self.start_job(preview, service, live)).await.map_err(|_| late())??;
        let image = match (t.spec.dockerfile.clone(), t.spec.build.clone()) {
            (Some(file), _) => {
                let image = self.built_image(preview, service, live, &t, &file, stops).await?;
                by = tokio::time::Instant::now() + self.cfg.start_timeout;
                Some(image)
            }
            (None, Some(build)) => {
                let image = self.built(preview, service, live, &t, &mut job, &build, stops).await?;
                by = tokio::time::Instant::now() + self.cfg.start_timeout;
                image
            }
            (None, None) => None,
        };
        tokio::time::timeout_at(by, self.run_container(preview, service, live, &t, job, image, stops)).await.map_err(|_| late())?
    }

    /// The network of `preview`'s own its code runs on ([`Runtime::network`]), with no route out
    /// when it's held to roll's products (`egress`: `roll`). Where this runtime closes no network
    /// ([`code_preview::Can::closed_egress`]) such code is refused, said once in the preview's
    /// activity (`what`: the service, or a command of its project's): it never runs open
    /// instead. The engine refuses the same rules before it gets here (`Engine::refuse_unkept`);
    /// this is what holds whoever asks. A shut-in job's (`shut_in`: a run on a copy that acts,
    /// [`crate::shut_in`]) on the fleet is a network of its own
    /// ([`fleet_egress::shut_in_network`]), the name its task is tagged with, so the nodes' proxy
    /// gives it no host and no key of its preview's.
    async fn closed_network(&self, preview: &str, what: &str, egress: crate::settings::EgressRule, shut_in: bool) -> anyhow::Result<Option<code_preview::isolation::Network>> {
        let closed = egress == crate::settings::EgressRule::Roll;
        let down = self.fleet_egress_down.lock().clone().filter(|_| closed && self.iso.name() != "docker");
        if let Some(down) = down {
            let why = format!("its code is held to roll's products (egress: \"roll\"), and this node's egress proxy, its one way out, isn't serving ({down})");
            if self.told_rebuilds.lock().insert((preview.to_string(), what.to_string(), why.clone())) {
                let _ = self.store.log(preview, &format!("{what} doesn't start: {why}"));
            }
            anyhow::bail!("{why}");
        }
        if closed && !self.iso.can().closed_egress {
            let why = format!("its code is held to roll's products (egress: \"roll\"), and this server's runtime ({}) can't close a preview's network", self.iso.name());
            if self.told_rebuilds.lock().insert((preview.to_string(), what.to_string(), why.clone())) {
                let _ = self.store.log(preview, &format!("{what} doesn't start: {why}"));
            }
            anyhow::bail!("{why}");
        }
        if shut_in && self.iso.name() != "docker" {
            return self.network(&fleet_egress::shut_in_network(preview), closed).await;
        }
        self.network(preview, closed).await
    }

    /// The service's environment, and the job its container is made from (its preview's network
    /// and egress proxy made ready).
    async fn start_job(&self, preview: &str, service: &str, live: &Live) -> anyhow::Result<(Target, Job)> {
        let engine = self.engine()?;
        let (t, env) = engine.env(preview, service).await?;
        // A run on a copy that acts (a replay's, a flows run's): held to roll's products with no
        // host of its preview's ([`crate::engine`]'s env), on the fleet a network of its own.
        let shut_in = service.split_once('@').is_some_and(|(_, tag)| crate::shut_in(tag));
        *live.sleep_after.lock() = t.sleep_after;
        live.worker.store(t.spec.worker, std::sync::atomic::Ordering::Relaxed);
        let name = container_name(&t.host);
        // A worker has no answers to end, and two of them would do its work twice: another node's goes before this one is made.
        let moves = self.cluster.get().filter(|_| !t.spec.worker).map(|c| c.config().handoff_timeout);
        self.leaving.free(&self.iso, &name, moves).await;
        *live.container.lock() = Some(name.clone());
        *live.head.lock() = self.store.row(preview).ok().map(|r| r.build().to_string());
        let reach = |v: &str| reach_local(&self.iso.reach(v), self.iso.name() == "docker");
        let job = Job {
            kind: JobKind::Preview,
            name: name.clone(),
            image: t.spec.image.clone(),
            // An image built from the repo's own Dockerfile runs where the image says (`dir` is
            // where its build's context was), with its own command unless the service has `run`.
            run: match t.spec.dockerfile {
                Some(_) => t.spec.run.clone(),
                None => code_preview::config::in_dir(t.spec.dir.as_deref(), &t.spec.run),
            },
            env: env.into_iter().map(|(k, v)| (k, reach(&v))).collect(),
            memory_mb: t.spec.memory_mb,
            cpus: t.spec.cpus,
            // A worker listens nowhere: nothing is published or proxied.
            port: (!t.spec.worker).then_some(t.spec.port),
            change: Some(preview.to_string()),
            // A service lives while it's visited: on Fargate it stops by itself a little after
            // `sleep_after` without a byte, if this node is gone and can't stop it. A worker has
            // no bytes to count: its task has [`WORKER_LIFE`].
            deadline: if t.spec.worker { WORKER_LIFE } else { t.sleep_after + Duration::from_secs(120) },
            // Package caches shared by every preview of the repo's own code: a second preview
            // installs from what the first downloaded. A fork's preview has one of its own.
            cache: Some(job_cache(&t.repo, preview, t.untrusted)),
            // The preview's own network, whatever its project's egress: with no route out when
            // the project limits what its previews' code reaches, or no start at all where this
            // runtime closes none.
            network: self.closed_network(preview, service, t.egress, shut_in).await?,
            hardened: false,
            disk_bytes: Some(self.cfg.service_disk_max_bytes).filter(|b| *b > 0),
            keep: false,
            own_image: t.spec.dockerfile.is_some(),
            watch: None,
        };
        // Hosts outside roll it may still reach: through the preview's egress proxy, the one way
        // out of its network (code that ignores the variables still can't get out).
        let mut job = job;
        self.egress_way_out(preview, shut_in, &t.egress_hosts, &mut job).await?;
        Ok((t, job))
    }

    /// A service's job's way out of its closed network ([`Self::start_job`]): its preview's
    /// egress proxy for the listed `hosts`, and the interception's CA to trust. A shut-in job
    /// has none listed (the engine's env) and leaves its preview's proxy as it is: on Docker it
    /// shares its preview's network, whose own services still reach their hosts through it.
    async fn egress_way_out(&self, preview: &str, shut_in: bool, hosts: &[String], job: &mut code_preview::isolation::Job) -> anyhow::Result<()> {
        // No hosts listed (any more): no proxy left on the network with an old list.
        let closed = job.network.clone().filter(|n| n.closed);
        let closed = closed.as_ref();
        let docker = self.iso.name() == "docker";
        if docker && closed.is_some() && hosts.is_empty() && !shut_in {
            self.drop_egress_proxy(preview).await;
        }
        // On the fleet the proxy is the nodes' own ([`fleet_egress`]) and the isolation tells
        // the job of it: only the interception's certificate is the preview's to trust.
        if !docker && closed.is_some() && !hosts.is_empty() {
            self.fleet_trust_intercept_ca(preview, job).await;
        }
        if let Some(n) = closed.cloned().filter(|_| docker && !hosts.is_empty()) {
            self.egress_proxy(preview, &n.name, hosts).await?;
            self.trust_intercept_ca(preview, job);
            job.env.extend(egress_proxy_env());
        }
        Ok(())
    }

    /// The build a start of `service` runs from: the preview's own, or, for a service whose repo
    /// says its build reads only the project's variables (`build_env = "project"`), the one
    /// every preview of the project's own code shares at this revision, keyed by those
    /// variables ([`Store::shared_build_key`]: a variable changed is another build).
    ///
    /// Code from outside the repo (a fork's) never shares, either way: it builds its preview's
    /// own, as without the key, so nothing it built is what the repo's own previews start from,
    /// and nothing they built is what it starts from.
    fn build_of(&self, preview: &str, service: &str, t: &Target) -> anyhow::Result<BuildOf> {
        let own = build_ref(preview, service, &t.revision);
        if !t.spec.build_for_project || t.untrusted {
            return Ok(BuildOf { of: own, shared_env: None });
        }
        let env = crate::engine::shared_build_env(&t.spec, &self.store.settings(&t.project)?, &t.repo, &t.revision);
        let key = self.store.shared_build_key(&t.project, &t.repo, &own.service, t.spec.dir.as_deref(), &env)?;
        Ok(BuildOf { of: BuildRef { change: t.project.clone(), shared: Some(key), ..own }, shared_env: Some(env) })
    }

    /// Make the service's container (from its kept build when there's one, else with the tree
    /// copied in) and start it: where it answers once it does.
    #[allow(clippy::too_many_arguments)]
    async fn run_container(&self, preview: &str, service: &str, live: &Live, t: &Target, job: Job, built: Option<Built>, stops: u64) -> anyhow::Result<SocketAddr> {
        let name = job.name.clone();
        match built {
            Some(b) => {
                self.iso.create(&job, &b.of).await?;
                // A new build, now in use (an image is never removed under its container): the
                // rest are weighed.
                if b.new {
                    self.prune_builds().await;
                }
            }
            None => self.trees.prepare(&*self.iso, &job, &t.repo, &t.revision, t.spec.dir.as_deref()).await?,
        }
        // A worker answers nowhere: it's up once its container runs, and it counts as up while
        // its command does (`tend_workers` looks).
        if t.spec.worker {
            self.iso.start_worker(&name).await?;
            if live.stops.load(std::sync::atomic::Ordering::SeqCst) != stops {
                self.iso.release(&name).await;
                anyhow::bail!("stopped while starting");
            }
            info!(%preview, %service, "preview worker running");
            return Ok(NOWHERE);
        }
        let addr = self.iso.start(&name, t.spec.port).await?;
        // Stopped (slept, redeployed, removed) while it was starting: don't leave it running.
        if live.stops.load(std::sync::atomic::Ordering::SeqCst) != stops {
            self.iso.release(&name).await;
            anyhow::bail!("stopped while starting");
        }
        loop {
            // A stop (a sleep, a new deploy) while it installs and boots: give up now, not once
            // it answers, so the stop isn't held behind a whole install.
            if live.stops.load(std::sync::atomic::Ordering::SeqCst) != stops {
                self.iso.release(&name).await;
                anyhow::bail!("stopped while starting");
            }
            if !self.iso.running(&name).await {
                anyhow::bail!("the service's command exited");
            }
            if answers(addr).await {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        info!(%preview, %service, %addr, "preview service running");
        // A preview waiting on this start (its health check) goes on now, not at its next poll.
        if let Some(e) = self.engine.get().and_then(Weak::upgrade) {
            e.service_up(preview);
        }
        Ok(addr)
    }

    /// The build a start of a service with `build` runs from, built first when it isn't kept
    /// yet, one build at a time per [`BuildRef`] (a second start of the revision waits for it,
    /// then runs from it). None when the start's own command builds first instead (`job.run`),
    /// said once in the preview's activity with why: the isolation keeps no build, it keeps only
    /// the tree and the service doesn't say its build stays there, or this build can't be kept.
    #[allow(clippy::too_many_arguments)]
    async fn built(&self, preview: &str, service: &str, live: &Live, t: &Target, job: &mut Job, build: &str, stops: u64) -> anyhow::Result<Option<Built>> {
        let BuildOf { of, shared_env } = self.build_of(preview, service, t)?;
        let never = match self.iso.can().builds {
            Keeps::Nothing => Some("this runtime keeps no build"),
            // Only the tree is kept here: what a build installed anywhere else would be missing
            // at the start, so the repo has to say there's nothing of the kind.
            Keeps::Tree if !t.spec.build_in_tree => Some("only a build that writes nothing outside the repo's folder is kept on this runtime (roll.toml: build_keeps = \"tree\" once it does)"),
            Keeps::Tree | Keeps::Image => None,
        };
        if let Some(why) = never {
            self.builds_each_start(preview, &of, t, job, build, why);
            return Ok(None);
        }
        let one = self.builds.lock().entry(of.clone()).or_default().clone();
        let made = {
            let _turn = one.lock().await;
            let refused = self.unkeepable.lock().get(&of).cloned();
            match refused {
                Some(why) => Ok(Err(why)),
                None => match self.iso.has_build(&of).await {
                    true => Ok(Ok(false)),
                    false => self.build(preview, live, t, job, build, &of, shared_env, stops).await.map(|kept| kept.map(|()| true)),
                },
            }
        };
        drop(one);
        self.builds.lock().retain(|_, l| Arc::strong_count(l) > 1);
        // Another preview's build (or an earlier start's): said once, so a preview with no
        // `build:<service>` job of its own at this revision says where its build is from.
        if of.shared.is_some() && matches!(made, Ok(Ok(false))) && self.told_rebuilds.lock().insert((preview.to_string(), of.service.clone(), format!("shared:{}", of.revision))) {
            let _ = self.store.log(preview, &format!("{} runs from the build of {} its project's previews share (roll.toml: build_env = \"project\")", of.service, short_revision(&of.revision)));
        }
        match made? {
            Ok(new) => Ok(Some(Built { of, new })),
            Err(why) => {
                self.builds_each_start(preview, &of, t, job, build, &why);
                Ok(None)
            }
        }
    }

    /// Make the start's own command build first, and say why in the preview's activity (once a
    /// service and reason).
    fn builds_each_start(&self, preview: &str, of: &BuildRef, t: &Target, job: &mut Job, build: &str, why: &str) {
        job.run = code_preview::config::in_dir(t.spec.dir.as_deref(), &code_preview::config::build_then_run(Some(build), &t.spec.run));
        if self.told_rebuilds.lock().insert((preview.to_string(), of.service.clone(), why.to_string())) {
            let _ = self.store.log(preview, &format!("{} builds each start: {why}", of.service));
        }
    }

    /// Run `build` in a container of its own (the start's job: its image, tree, cache, network
    /// and environment) and keep what it left as `of`. Its output is kept as the preview's
    /// `build:<service>` job at the head the start was at, its time counted as a job's.
    ///
    /// A build its project's previews share gets `shared_env` in place of the start's
    /// environment, and with it only what the runtime itself adds alike for every preview (the
    /// way out of a closed network): no value of this preview's is there for it to keep.
    ///
    /// A build that fails fails the start. One that succeeds and isn't kept doesn't: `Ok(Err(why))`,
    /// and the start builds in its own task as a runtime that keeps nothing would. When it's what
    /// the build left that can't be kept ([`Unkeepable`]), its revision is remembered, so the next
    /// wake doesn't pay for a build task that keeps nothing again.
    #[allow(clippy::too_many_arguments)]
    async fn build(&self, preview: &str, live: &Live, t: &Target, job: &Job, build: &str, of: &BuildRef, shared_env: Option<Vec<(String, String)>>, stops: u64) -> anyhow::Result<Result<(), String>> {
        let engine = self.engine()?;
        let base = of.service.as_str();
        let shared = shared_env.is_some();
        let mut b = Job {
            name: format!("{}-build", job.name),
            run: code_preview::config::in_dir(t.spec.dir.as_deref(), build),
            port: None,
            keep: true,
            // What it runs in lasts for the build and for keeping it, not for a service's idle
            // time: where it ends by itself (Fargate), that's past both.
            deadline: self.cfg.build_timeout + KEEP_TIME,
            ..job.clone()
        };
        if let Some(env) = shared_env {
            let reach = |v: &str| reach_local(&self.iso.reach(v), self.iso.name() == "docker");
            b.env = env.into_iter().map(|(k, v)| (k, reach(&v))).collect();
            if b.network.as_ref().is_some_and(|n| n.closed) && !t.egress_hosts.is_empty() {
                b.env.extend(egress_proxy_env());
            }
        }
        self.iso.remove(&b.name).await;
        let head = live.head.lock().clone().unwrap_or_else(|| t.revision.clone());
        let short = short_revision(&t.revision);
        let _ = self.store.log(preview, &format!("building {base} at {short}{}: {}", if shared { " for the project's previews" } else { "" }, build.lines().next().unwrap_or("")));
        let (kept, watch) = engine.build_started(preview, base);
        let started = Instant::now();
        let (ran, out) = self.build_in(&b, t, watch, live, stops).await;
        if let Err(e) = self.store.add_run_usage(preview, b.memory_mb as f64 / 1024.0, started.elapsed().as_millis() as i64) {
            warn!(%preview, error = %e, "previews: a build's cost");
        }
        // None: stopped (a sleep, a new deploy) while it was being kept, which isn't waited out.
        let kept_as = match &ran {
            Ok(0) => {
                let keep = self.iso.keep_build(&b.name, of);
                tokio::pin!(keep);
                loop {
                    tokio::select! {
                        r = &mut keep => break Some(r),
                        _ = tokio::time::sleep(Duration::from_millis(250)) => {
                            if live.stops.load(std::sync::atomic::Ordering::SeqCst) != stops {
                                break None;
                            }
                        }
                    }
                }
            }
            _ => Some(Ok(())),
        };
        self.iso.remove(&b.name).await;
        engine.build_ended(preview, base, &head, &kept, matches!(ran, Ok(0)), &out).await;
        let tail = last_lines(&out, 30);
        match (ran, kept_as) {
            (Ok(0), Some(Ok(()))) => Ok(Ok(())),
            (Ok(0), None) => anyhow::bail!("stopped while keeping the build"),
            (Ok(0), Some(Err(e))) => {
                let why = format!("{e:#}");
                let lasting = e.downcast_ref::<Unkeepable>().is_some();
                warn!(%preview, service = %base, lasting, error = %why, "a preview's build wasn't kept");
                if lasting {
                    self.unkeepable.lock().insert(of.clone(), format!("its build can't be kept ({why})"));
                    Ok(Err(format!("its build can't be kept ({why})")))
                } else {
                    Ok(Err(format!("its build wasn't kept this time ({why})")))
                }
            }
            (Ok(code), _) => anyhow::bail!("the build failed with exit code {code}\n\n{tail}"),
            (Err(e), _) if tail.is_empty() => Err(e.context("the build")),
            (Err(e), _) => Err(anyhow::anyhow!("the build: {e:#}\n\n{tail}")),
        }
    }

    /// A build's container prepared and run to its end (stopped, and given up, when its start is
    /// stopped or it runs past [`RuntimeConfig::build_timeout`]): its exit code and output.
    async fn build_in(&self, b: &Job, t: &Target, watch: code_preview::docker::Watch, live: &Live, stops: u64) -> (anyhow::Result<i32>, String) {
        if let Err(e) = self.trees.prepare(&*self.iso, b, &t.repo, &t.revision, t.spec.dir.as_deref()).await {
            return (Err(e), String::new());
        }
        let tail = Arc::new(Mutex::new(code_preview::docker::Tail::new(64 << 10).watching(Some(watch))));
        let attach = self.iso.attach(&b.name, tail.clone());
        tokio::pin!(attach);
        let until = tokio::time::sleep(self.cfg.build_timeout);
        tokio::pin!(until);
        let ran = loop {
            tokio::select! {
                code = &mut attach => break code,
                _ = &mut until => {
                    self.iso.stop(&b.name).await;
                    break Err(anyhow::anyhow!("it didn't finish within {}s", self.cfg.build_timeout.as_secs()));
                }
                _ = tokio::time::sleep(Duration::from_millis(250)) => {
                    // A stop (a sleep, a new deploy) isn't held behind a whole build.
                    if live.stops.load(std::sync::atomic::Ordering::SeqCst) != stops {
                        self.iso.stop(&b.name).await;
                        break Err(anyhow::anyhow!("stopped while building"));
                    }
                }
            }
        };
        let out = tail.lock().text();
        (ran, out)
    }

    /// The image a start of a service with `dockerfile` runs from, built first when it isn't kept
    /// yet, one build at a time per [`BuildRef`] as [`Runtime::built`]'s are. There's nothing to
    /// fall back to: where no image can be built (Fargate) or this one can't, the start fails
    /// with the reason, the first said once in the preview's activity.
    async fn built_image(&self, preview: &str, service: &str, live: &Live, t: &Target, file: &str, stops: u64) -> anyhow::Result<Built> {
        let of = build_ref(preview, service, &t.revision);
        if !self.iso.can().images {
            let why = "this runtime runs images and can't build one from a Dockerfile (roll.toml: image, build and run instead, or a roll apps service)";
            if self.told_rebuilds.lock().insert((preview.to_string(), of.service.clone(), why.to_string())) {
                let _ = self.store.log(preview, &format!("{} doesn't start: {why}", of.service));
            }
            anyhow::bail!("{why}");
        }
        let one = self.builds.lock().entry(of.clone()).or_default().clone();
        let made = {
            let _turn = one.lock().await;
            match self.iso.has_build(&of).await {
                true => Ok(false),
                false => self.build_dockerfile(preview, live, t, file, &of, stops).await.map(|()| true),
            }
        };
        drop(one);
        self.builds.lock().retain(|_, l| Arc::strong_count(l) > 1);
        Ok(Built { of, new: made? })
    }

    /// Build the service's own Dockerfile into the build `of`, under a build's rules: its output
    /// is the preview's `build:<service>` job at the head the start was at (kept and masked as a
    /// build's), its time counted as a job's from when its project's build slot was its, within
    /// [`RuntimeConfig::build_timeout`]. A build that fails, runs out of time or leaves too
    /// large an image fails the start.
    async fn build_dockerfile(&self, preview: &str, live: &Live, t: &Target, file: &str, of: &BuildRef, stops: u64) -> anyhow::Result<()> {
        let engine = self.engine()?;
        let base = of.service.as_str();
        let head = live.head.lock().clone().unwrap_or_else(|| t.revision.clone());
        let short: String = t.revision.strip_prefix("cs_").unwrap_or(&t.revision).chars().take(10).collect();
        let _ = self.store.log(preview, &format!("building {base} at {short}: {file}"));
        let (kept, watch) = engine.build_started(preview, base);
        let tail = Arc::new(Mutex::new(code_preview::docker::Tail::new(64 << 10).watching(Some(watch))));
        let (ran, billed) = self.dockerfile_built(preview, t, file, of, tail.clone(), live, stops).await;
        if let Err(e) = self.store.add_run_usage(preview, t.spec.memory_mb as f64 / 1024.0, billed.as_millis() as i64) {
            warn!(%preview, error = %e, "previews: a build's cost");
        }
        let out = tail.lock().text();
        engine.build_ended(preview, base, &head, &kept, matches!(ran, Ok(0)), &out).await;
        let tail = last_lines(&out, 30);
        match ran {
            Ok(0) => Ok(()),
            Ok(code) => anyhow::bail!("the build failed with exit code {code}\n\n{tail}"),
            Err(e) if tail.is_empty() => Err(e.context("the build")),
            Err(e) => Err(anyhow::anyhow!("the build: {e:#}\n\n{tail}")),
        }
    }

    /// The Dockerfile built once its project's build slot is this build's (one image build a
    /// project at a time, waited for before anything is copied): the build tool's exit code,
    /// and how long the build held the slot (what's billed: never the wait).
    #[allow(clippy::too_many_arguments)]
    async fn dockerfile_built(&self, preview: &str, t: &Target, file: &str, of: &BuildRef, tail: Arc<Mutex<code_preview::docker::Tail>>, live: &Live, stops: u64) -> (anyhow::Result<i32>, Duration) {
        let slot = self.image_builders.slot(&t.project);
        let _turn = match slot.clone().try_lock_owned() {
            Ok(turn) => turn,
            Err(_) => {
                tail.lock().push(b"waiting for another image build of this project to finish\n");
                loop {
                    tokio::select! {
                        turn = slot.clone().lock_owned() => break turn,
                        _ = tokio::time::sleep(Duration::from_millis(250)) => {
                            if live.stops.load(std::sync::atomic::Ordering::SeqCst) != stops {
                                return (Err(anyhow::anyhow!("stopped while waiting to build")), Duration::ZERO);
                            }
                        }
                    }
                }
            }
        };
        let started = Instant::now();
        let ran = self.dockerfile_built_in_turn(preview, t, file, of, tail, live, stops).await;
        (ran, started.elapsed())
    }

    /// The Dockerfile checked ([`crate::image_builder::dockerfile_ok`]), then built from a copy
    /// of its folder on its project's builder ([`crate::image_builder`]), its cache mounts and
    /// layers kept its repo's own within it ([`apps_build::isolate_caches`], under a name no
    /// Dockerfile can make): a fork's are its preview's alone, on a builder the project's own
    /// code never uses.
    #[allow(clippy::too_many_arguments)]
    async fn dockerfile_built_in_turn(&self, preview: &str, t: &Target, file: &str, of: &BuildRef, tail: Arc<Mutex<code_preview::docker::Tail>>, live: &Live, stops: u64) -> anyhow::Result<i32> {
        use anyhow::Context as _;
        // Where the builds are this host's Docker: a BuildKit of their own, never the daemon's.
        let docker = self.iso.name() == "docker";
        if docker {
            self.image_builders.room().await?;
        }
        let scratch = self.image_builders.scratch()?;
        let context = scratch.path().join("context");
        let text = self.trees.context(&t.repo, &t.revision, t.spec.dir.as_deref(), file, &context, self.cfg.context_max_bytes).await?;
        crate::image_builder::dockerfile_ok(file, &text).map_err(anyhow::Error::msg)?;
        let ns = self.image_builders.cache_ns(&t.project, &t.repo, t.untrusted.then_some(preview))?;
        let dockerfile = scratch.path().join("Dockerfile");
        std::fs::write(&dockerfile, apps_build::isolate_caches(text.as_bytes(), &ns)).context("writing the build's Dockerfile")?;
        // The Dockerfile's own ignore file (`<file>.dockerignore`) is read beside the Dockerfile
        // BuildKit is given: copied there, when it's a real file of the folder.
        let ignore = context.join(format!("{file}.dockerignore"));
        if std::fs::symlink_metadata(&ignore).is_ok_and(|m| m.is_file()) {
            std::fs::copy(&ignore, scratch.path().join("Dockerfile.dockerignore")).context("the Dockerfile's ignore file")?;
        }
        let builder = match docker {
            true => Some(tokio::time::timeout(Duration::from_secs(600), self.image_builders.start(&t.project, t.untrusted)).await.map_err(|_| anyhow::anyhow!("its image builder didn't start within 600s"))??),
            false => None,
        };
        let args = [(apps_build::LAYERS_ARG.to_string(), ns)];
        let b = ImageBuild {
            of,
            builder: builder.as_ref(),
            context: &context,
            dockerfile: &dockerfile,
            args: &args,
            closed: t.egress == crate::settings::EgressRule::Roll,
            timeout: self.cfg.build_timeout,
            max_bytes: self.cfg.dockerfile_image_max_bytes.min(self.cfg.images_max_bytes),
        };
        // Stopped by a stop (a sleep, a new deploy), or by what it writes ([`Builders::guard`]).
        let ran = self.image_builders.guard(builder.as_ref(), self.iso.build_image(&b, tail), || live.stops.load(std::sync::atomic::Ordering::SeqCst) != stops).await;
        // The builder goes with its build, whatever happened; its cache stays.
        if let Some(builder) = &builder {
            self.image_builders.stop(builder).await;
        }
        ran
    }

    /// A preview's kept builds, all of them or one service's (it went, or the preview moved
    /// away from the node that keeps them). Its own only: one its project's previews share isn't
    /// a preview's to drop ([`Runtime::drop_shared_builds`], the sweep).
    async fn drop_builds(&self, preview: &str, service: Option<&str>) {
        for b in self.iso.builds(Some(preview)).await {
            if service.is_none_or(|s| b.of.service == s) {
                self.iso.remove_build(&b.id).await;
            }
        }
    }

    /// `preview`'s `service` goes: the builds of it its project's previews share go too, each
    /// one only when no other preview of the project still runs its revision or keeps it as an
    /// earlier push (a store that can't be read keeps it; the sweep looks again).
    async fn drop_shared_builds(&self, preview: &str, service: &str) {
        let Ok(project) = self.store.row(preview).map(|r| r.project_id) else { return };
        for b in self.iso.builds(None).await {
            if b.of.shared.is_some() && b.of.change == project && b.of.service == service && matches!(self.store.project_runs(&project, service, &b.of.revision, Some(preview)), Ok(false)) {
                self.iso.remove_build(&b.id).await;
                self.unkeepable.lock().remove(&b.of);
            }
        }
    }

    /// Kept builds past their pushes, then past the cap: a build no push of its service runs any
    /// more (the service's revision, its kept earlier pushes: they go with the earlier pushes
    /// they belong to), every one of a preview that's gone or that a newer build of its ref
    /// replaced (a crash's leftovers), then, past [`RuntimeConfig::images_max_bytes`], the oldest
    /// of whichever project holds the most.
    /// Only what the store says nothing runs from goes (a store that can't be read keeps it), and
    /// an image a container still uses stays (it's never forced).
    ///
    /// A build a project's previews share ([`BuildRef::shared`]) stays while a preview of the
    /// project's own code runs its revision or keeps it as an earlier push, and only the newest
    /// of its service and revision: one made for other variables (they changed since) is what no
    /// start asks for any more. It counts once, to its project.
    ///
    /// Repos' package caches the isolation keeps as objects (Fargate) are weighed with them: one
    /// goes when no preview has a service of its repo any more, or a newer save replaced it, and
    /// what's left counts toward the cap as a build of its repo's project would.
    async fn prune_builds(&self) {
        // (project, when it was kept, bytes, id, a cache's).
        let mut left: Vec<(String, u128, u64, String, bool)> = Vec::new();
        let all = self.iso.builds(None).await;
        // The newest shared build of each project's service and revision: what starts use.
        let mut newest: HashMap<(String, String, String), (u128, String)> = HashMap::new();
        for b in all.iter().filter(|b| b.current && b.of.shared.is_some()) {
            let at = newest.entry((b.of.change.clone(), b.of.service.clone(), b.of.revision.clone())).or_default();
            *at = (b.made_ms, b.id.clone()).max(std::mem::take(at));
        }
        for b in all {
            if b.of.shared.is_some() {
                let (project, service, revision) = (&b.of.change, &b.of.service, &b.of.revision);
                let kept = b.current && newest.get(&(project.clone(), service.clone(), revision.clone())).is_some_and(|(_, id)| *id == b.id) && !matches!(self.store.project_runs(project, service, revision, None), Ok(false));
                if !kept && self.iso.remove_build(&b.id).await {
                    continue;
                }
                left.push((project.clone(), b.made_ms, b.bytes, b.id, false));
                continue;
            }
            let (preview, service, revision) = (&b.of.change, &b.of.service, &b.of.revision);
            let kept = b.current
                && match self.store.row(preview) {
                    Err(crate::Error::NotFound(_)) => false,
                    Err(_) => true,
                    Ok(_) => match (self.store.services(preview), self.store.pinned(preview)) {
                        (Ok(services), Ok(pinned)) => {
                            let runs = services.into_iter().find(|x| x.name == *service).and_then(|x| x.revision);
                            runs.as_deref() == Some(revision.as_str()) || pinned.iter().any(|p| p.service == *service && p.revision == *revision)
                        }
                        _ => true,
                    },
                };
            if !kept && self.iso.remove_build(&b.id).await {
                continue;
            }
            let project = self.store.row(preview).map(|r| r.project_id).unwrap_or_default();
            left.push((project, b.made_ms, b.bytes, b.id, false));
        }
        for c in self.iso.caches().await {
            // Its repo's project, while a preview has a service of the repo.
            let project = self.store.repo_project(&c.repo);
            let kept = c.current && !matches!(project, Ok(None));
            if !kept && self.iso.remove_cache(&c.id).await {
                continue;
            }
            left.push((project.ok().flatten().unwrap_or_default(), c.made_ms, c.bytes, c.id, true));
        }
        // Past the cap, the project holding the most goes first, its oldest build first: one
        // project's big pushes never push another's builds out while it holds more itself.
        let mut total: u64 = left.iter().map(|(_, _, b, ..)| b).sum();
        while total > self.cfg.images_max_bytes {
            let mut held: HashMap<&str, u64> = HashMap::new();
            for (project, _, bytes, ..) in &left {
                *held.entry(project.as_str()).or_default() += bytes;
            }
            let Some(most) = held.into_iter().max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0))).map(|(p, _)| p.to_string()) else { break };
            let Some(at) = left.iter().enumerate().filter(|(_, (p, ..))| *p == most).min_by_key(|(_, (_, made, _, id, _))| (*made, id.clone())).map(|(i, _)| i) else { break };
            let (_, _, bytes, id, cache) = left.swap_remove(at);
            // One that can't go now (an image a container uses) isn't counted against the rest.
            match cache {
                true => self.iso.remove_cache(&id).await,
                false => self.iso.remove_build(&id).await,
            };
            total -= bytes;
        }
        // And the image builders' caches of projects with no preview left.
        if self.iso.name() == "docker"
            && self.iso.can().images
            && let Ok(rows) = self.store.rows(None)
        {
            self.image_builders.sweep(&rows.into_iter().map(|r| r.project_id).collect()).await;
        }
    }

    /// An earlier push its preview no longer keeps, by the host it had (under roll's preview
    /// domain): who it was and the current service's URL, for a page saying so.
    pub fn gone_for_host(&self, host: &str) -> Option<crate::store::GonePush> {
        let host = host.rsplit_once(':').filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit())).map_or(host, |(h, _)| h);
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        if let Some(label) = host.strip_suffix(&self.cfg.domain).and_then(|h| h.strip_suffix('.')) {
            return self.store.gone_push(label).ok().flatten().filter(|_| !label.is_empty() && !label.contains('.'));
        }
        // Under a project's own preview domain: only that project's previews' pushes.
        let (label, base) = host.split_once('.')?;
        if label.is_empty() || !self.domain_bases().contains(base) {
            return None;
        }
        self.store.gone_domain_push(label, base).ok().flatten()
    }

    /// The preview and service a request's host names, if it's a preview host.
    pub fn service_for_host(&self, host: &str) -> crate::Result<Option<(String, String)>> {
        let host = host.rsplit_once(':').filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit())).map_or(host, |(h, _)| h);
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        if let Some(label) = host.strip_suffix(&self.cfg.domain).and_then(|h| h.strip_suffix('.')) {
            if label.contains('.') || label.is_empty() {
                return Ok(None);
            }
            return self.store.service_for_host(label);
        }
        // Under a project's own preview domain (`<label>.preview.acme.dev`): only that
        // project's previews.
        let Some((label, base)) = host.split_once('.') else { return Ok(None) };
        if label.is_empty() || !self.domain_bases().contains(base) {
            return Ok(None);
        }
        self.store.service_for_domain_host(label, base)
    }

    /// The bases of projects' own preview domains as they were read last. No request reads them itself, or waits for whoever does.
    fn domain_bases(&self) -> Arc<std::collections::HashSet<String>> {
        self.domains.lock().clone()
    }

    /// Read them. What was known before stays if that fails. A domain that is new meanwhile isn't served yet; one that is gone, or
    /// another project's now, serves nothing: which preview a host names is asked for each request.
    fn read_domains(&self) {
        match self.store.domain_bases() {
            Ok(bases) => {
                let bases = Arc::new(bases.into_iter().collect());
                *self.domains.lock() = bases;
            }
            Err(e) => warn!(error = %e, "previews: reading the projects' own domains"),
        }
    }

    /// The notes left on `path` of the preview's pages, as JSON (the latest 50; for whoever has
    /// the button: link access or a team session, through roll).
    /// The same page on main's preview, for the toolbar's Main (404 when there's none).
    async fn main_page(&self, preview: &str, service: &str, path: &str) -> Response {
        let url = match self.engine() {
            Ok(e) => e.main_page_url(preview, service, path).await.ok().flatten(),
            Err(_) => None,
        };
        let headers = [(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, "private, no-store")];
        match url {
            Some(url) => (headers, axum::Json(serde_json::json!({ "url": url }))).into_response(),
            None => (StatusCode::NOT_FOUND, headers, axum::Json(serde_json::json!({ "error": "no main preview of this page" }))).into_response(),
        }
    }

    /// The toolbar's Review of `path` ([`Engine::page_review`]).
    async fn page_review(&self, preview: &str, service: &str, path: &str) -> Response {
        let headers = [(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, "private, no-store")];
        match self.engine() {
            Ok(e) => match e.page_review(preview, service, path).await {
                Ok(v) => (headers, axum::Json(v)).into_response(),
                Err(err) => err.into_response(),
            },
            Err(_) => (StatusCode::SERVICE_UNAVAILABLE, "try again").into_response(),
        }
    }

    /// One of its pictures ([`Engine::page_review_picture`]), 404 when there's none.
    async fn page_review_picture(&self, preview: &str, page: &str, pic: &str) -> Response {
        let png = match self.engine() {
            Ok(e) => e.page_review_picture(preview, page, pic).await.ok().flatten(),
            Err(_) => return (StatusCode::SERVICE_UNAVAILABLE, "try again").into_response(),
        };
        match png {
            Some(png) => ([(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "private, no-store"), (header::X_CONTENT_TYPE_OPTIONS, "nosniff")], png).into_response(),
            None => (StatusCode::NOT_FOUND, "no such picture").into_response(),
        }
    }

    async fn feedback_notes(&self, preview: &str, path: &str) -> Response {
        let here = match self.engine() {
            Ok(e) => e.notes_of(preview, path).await.unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        ([(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, "private, no-store")], axum::Json(here)).into_response()
    }

    /// A link's way in: its token becomes a cookie (`cookie`, for `max_age` seconds) and the
    /// visitor is sent to the same URL without `param`.
    fn enter(&self, req: &Request, param: &str, cookie: &str, value: &str, max_age: i64) -> Response {
        let mut r = self.without(req, param);
        let secure = if self.cfg.scheme == "https" { "; Secure" } else { "" };
        let set = format!("{cookie}={value}; Path=/; Max-Age={max_age}; HttpOnly; SameSite=Lax{secure}");
        if let Ok(c) = HeaderValue::from_str(&set) {
            r.headers_mut().insert(header::SET_COOKIE, c);
        }
        r
    }

    /// A redirect to the URL `req` asked for without the query parameter `param`.
    fn without(&self, req: &Request, param: &str) -> Response {
        let query = req.uri().query().unwrap_or("");
        let prefix = format!("{param}=");
        let rest: Vec<&str> = query.split('&').filter(|kv| !kv.starts_with(&prefix) && !kv.is_empty()).collect();
        // Only a path on this host: `//evil.example/` would be another site.
        let path = format!("/{}", req.uri().path().trim_start_matches(['/', '\\']));
        let location = if rest.is_empty() { path } else { format!("{path}?{}", rest.join("&")) };
        let mut r = (StatusCode::FOUND, "").into_response();
        if let Ok(l) = HeaderValue::from_str(&location) {
            r.headers_mut().insert(header::LOCATION, l);
            r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        }
        r
    }

    /// The project's flags a reviewer may set (`flags`).
    fn flags_of(&self, preview: &str) -> Vec<crate::settings::FlagRule> {
        self.store.row(preview).ok().and_then(|r| self.store.settings(&r.project_id).ok()).map(|s| s.flags).unwrap_or_default()
    }

    /// A reviewer's cookie as the services' header, by the project's rule.
    fn flags_header(&self, preview: &str, cookie: &str) -> Option<String> {
        crate::settings::flags_header(&self.flags_of(preview), cookie)
    }

    /// Where a visitor's feedback goes (the preview in roll's dashboard), when they get the button:
    /// they came in through roll ([`ThroughRoll`]: the link's cookie, or a team session), the
    /// rules have `feedback` on and roll's dashboard is known. The note is posted there, by
    /// whoever is signed in to roll, as them: on the change, or kept by a preview of no change
    /// (a branch's, main's, a Git URL service's) itself.
    fn feedback_target(&self, preview: &str, req: &Request) -> Option<Feedback> {
        let row = self.store.row(preview).ok()?;
        if !self.store.settings(&row.project_id).ok()?.feedback {
            return None;
        }
        // A share link's visitor, when its maker let them leave notes: posted from the page.
        if let Some(ShareVisit(live)) = req.extensions().get::<ShareVisit>() {
            return live.notes.then(|| Feedback::Guest(live.clone()));
        }
        let web = self.cfg.dashboard.as_deref()?;
        req.extensions().get::<ThroughRoll>()?;
        Some(Feedback::Team(format!("{}/dashboard/projects/{}/previews?preview={preview}", web.trim_end_matches('/'), row.project_id)))
    }

    /// A guest's note from the page's button (`POST /__roll/notes`): a JSON body from this page
    /// (its own origin), bounded, posted on the change as them.
    async fn guest_note(&self, preview: &str, share: &crate::store::LiveShare, req: Request) -> Response {
        let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("").to_string();
        let origin = req.headers().get(header::ORIGIN).and_then(|h| h.to_str().ok()).unwrap_or("");
        let json = req.headers().get(header::CONTENT_TYPE).and_then(|h| h.to_str().ok()).is_some_and(|t| t.starts_with("application/json"));
        if !json || origin.split_once("://").map(|(_, h)| h) != Some(host.as_str()) {
            return (StatusCode::FORBIDDEN, "notes come from the preview's own pages").into_response();
        }
        let Ok(bytes) = axum::body::to_bytes(req.into_body(), 64 << 10).await else { return (StatusCode::PAYLOAD_TOO_LARGE, "a note is 64 KiB at most").into_response() };
        let Ok(note) = serde_json::from_slice::<crate::notes::GuestNote>(&bytes) else { return (StatusCode::BAD_REQUEST, "expected {name, path, selector?, note, …}").into_response() };
        let Ok(engine) = self.engine() else { return StatusCode::SERVICE_UNAVAILABLE.into_response() };
        match engine.guest_note(preview, share, &note).await {
            Ok(id) => (StatusCode::CREATED, axum::Json(serde_json::json!({ "id": id }))).into_response(),
            Err(e) => {
                let status = match &e {
                    crate::Error::BadRequest(_) => StatusCode::BAD_REQUEST,
                    crate::Error::Forbidden(_) => StatusCode::FORBIDDEN,
                    crate::Error::Conflict(_) => StatusCode::TOO_MANY_REQUESTS,
                    _ => StatusCode::BAD_GATEWAY,
                };
                (status, e.to_string()).into_response()
            }
        }
    }

    /// A reviewer's picture of their own tab (`POST /__roll/screen`): from this page (its own
    /// origin, a visit of its own), at most [`crate::notes::SCREEN_MAX`], checked, kept for their
    /// note. 403 on a fork's preview ([`crate::Engine::keep_screen`]).
    async fn own_screen(&self, preview: &str, guest: Option<&crate::store::LiveShare>, visitor: Option<&OwnVisit>, req: Request) -> Response {
        let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("").to_string();
        let origin = req.headers().get(header::ORIGIN).and_then(|h| h.to_str().ok()).unwrap_or("");
        if origin.split_once("://").map(|(_, h)| h) != Some(host.as_str()) {
            return (StatusCode::FORBIDDEN, "pictures come from the preview's own pages").into_response();
        }
        let Some(OwnVisit(visitor)) = visitor else { return no_visit() };
        let Ok(image) = axum::body::to_bytes(req.into_body(), crate::notes::SCREEN_MAX).await else { return (StatusCode::PAYLOAD_TOO_LARGE, "a picture is 1 MiB at most").into_response() };
        let Ok(engine) = self.engine() else { return StatusCode::SERVICE_UNAVAILABLE.into_response() };
        match engine.keep_screen(preview, guest, visitor, image.to_vec()).await {
            Ok(token) => (StatusCode::CREATED, [(header::CACHE_CONTROL, "no-store")], axum::Json(serde_json::json!({ "screen": token }))).into_response(),
            Err(crate::Error::Conflict(m)) => (StatusCode::TOO_MANY_REQUESTS, m).into_response(),
            Err(e) => e.into_response(),
        }
    }

    /// A team reviewer's note on its way to roll's window (`DRAFT_PATH`). `POST`: from this page
    /// (its own origin), JSON, read only as far as [`crate::notes::DRAFT_MAX`], bounded and kept
    /// sealed ([`crate::Engine::keep_draft`]); the token it answers, or `{}` where nothing is
    /// kept. `GET ?draft=`: `{posted}` while the draft is known, 404 after. Never its words.
    async fn note_draft(&self, preview: &str, visitor: Option<&OwnVisit>, req: Request) -> Response {
        let headers = [(header::CACHE_CONTROL, "no-store")];
        let Ok(engine) = self.engine() else { return StatusCode::SERVICE_UNAVAILABLE.into_response() };
        if req.method() == axum::http::Method::GET {
            let token = req.uri().query().unwrap_or("").split('&').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == "draft").map(|(_, v)| v.to_string()).unwrap_or_default();
            return match engine.store.draft_posted(preview, &token) {
                Ok(Some(posted)) => (headers, axum::Json(serde_json::json!({ "posted": posted }))).into_response(),
                Ok(None) => (StatusCode::NOT_FOUND, headers, "no such draft waiting").into_response(),
                Err(e) => e.into_response(),
            };
        }
        if req.method() != axum::http::Method::POST {
            return (StatusCode::METHOD_NOT_ALLOWED, "POST a note's draft").into_response();
        }
        let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("").to_string();
        let origin = req.headers().get(header::ORIGIN).and_then(|h| h.to_str().ok()).unwrap_or("");
        let json = req.headers().get(header::CONTENT_TYPE).and_then(|h| h.to_str().ok()).is_some_and(|t| t.starts_with("application/json"));
        if !json || origin.split_once("://").map(|(_, h)| h) != Some(host.as_str()) {
            return (StatusCode::FORBIDDEN, "drafts come from the preview's own pages").into_response();
        }
        let Some(OwnVisit(visitor)) = visitor else { return no_visit() };
        let Ok(bytes) = axum::body::to_bytes(req.into_body(), crate::notes::DRAFT_MAX).await else { return (StatusCode::PAYLOAD_TOO_LARGE, "a note's draft is 64 KiB at most").into_response() };
        match engine.keep_draft(preview, visitor, &bytes) {
            Ok(Some(token)) => (StatusCode::CREATED, headers, axum::Json(serde_json::json!({ "draft": token }))).into_response(),
            Ok(None) => (headers, axum::Json(serde_json::json!({}))).into_response(),
            Err(crate::Error::Conflict(m)) => (StatusCode::TOO_MANY_REQUESTS, m).into_response(),
            Err(e) => e.into_response(),
        }
    }

    /// A reviewer's session replay (`POST /__roll/recording`), sent with their note: from this
    /// page (its own origin), read only as far as [`crate::recording::MAX`], cleaned and kept
    /// sealed for their note ([`crate::Engine::keep_recording`]). The token it answers, or `{}`
    /// where nothing is kept.
    async fn own_recording(&self, preview: &str, service: &str, guest: Option<&crate::store::LiveShare>, visitor: Option<&OwnVisit>, req: Request) -> Response {
        let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("").to_string();
        let origin = req.headers().get(header::ORIGIN).and_then(|h| h.to_str().ok()).unwrap_or("");
        if origin.split_once("://").map(|(_, h)| h) != Some(host.as_str()) {
            return (StatusCode::FORBIDDEN, "recordings come from the preview's own pages").into_response();
        }
        let Some(OwnVisit(visitor)) = visitor else { return no_visit() };
        let Ok(bytes) = axum::body::to_bytes(req.into_body(), crate::recording::MAX).await else { return (StatusCode::PAYLOAD_TOO_LARGE, "a recording is 2 MiB at most").into_response() };
        let Ok(engine) = self.engine() else { return StatusCode::SERVICE_UNAVAILABLE.into_response() };
        let headers = [(header::CACHE_CONTROL, "no-store")];
        match engine.keep_recording(preview, guest, visitor, service, bytes.to_vec()).await {
            Ok(Some(token)) => (StatusCode::CREATED, headers, axum::Json(serde_json::json!({ "recording": token }))).into_response(),
            Ok(None) => (headers, axum::Json(serde_json::json!({}))).into_response(),
            Err(crate::Error::Conflict(m)) => (StatusCode::TOO_MANY_REQUESTS, m).into_response(),
            Err(e) => e.into_response(),
        }
    }

    /// A team visitor's session replay (`POST /__roll/session?why=`), sent by their page when
    /// something went wrong on it: from this page (its own origin), read only as far as
    /// [`crate::recording::MAX`], kept sealed when the project keeps sessions
    /// ([`crate::Engine::keep_session`]), with this visitor's own requests through roll in the
    /// last [`crate::notes::NOTE_REQUESTS_MS`] for its timeline (the lines this node kept, as
    /// `/__roll/requests` reads them), and the preview's other lines then only for a request the
    /// page's browser names by its id (its `Server-Timing`, which only the browser that got the
    /// answer has: a sibling service's, which has no visit of its own). `{session}`, or `{}` where
    /// nothing is kept.
    async fn own_session(&self, preview: &str, service: &str, user: &str, visitor: Option<&OwnVisit>, req: Request) -> Response {
        let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("").to_string();
        let origin = req.headers().get(header::ORIGIN).and_then(|h| h.to_str().ok()).unwrap_or("");
        if origin.split_once("://").map(|(_, h)| h) != Some(host.as_str()) {
            return (StatusCode::FORBIDDEN, "sessions come from the preview's own pages").into_response();
        }
        let Some(OwnVisit(visitor)) = visitor else { return no_visit() };
        // When the page sent it, as near as roll can say: before its body's trip.
        let Ok(now) = self.store.now_ms() else { return (StatusCode::SERVICE_UNAVAILABLE, "try again").into_response() };
        let why = req.uri().query().unwrap_or("").split('&').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == "why").map(|(_, v)| percent_decode(v)).unwrap_or_default();
        let Ok(bytes) = axum::body::to_bytes(req.into_body(), crate::recording::MAX).await else { return (StatusCode::PAYLOAD_TOO_LARGE, "a session is 2 MiB at most").into_response() };
        let Ok(engine) = self.engine() else { return StatusCode::SERVICE_UNAVAILABLE.into_response() };
        let since = now - crate::notes::NOTE_REQUESTS_MS;
        let me = OwnVisit(visitor.clone());
        let (lines, others) = self.requests.lock().get(preview).map_or_else(Default::default, |k| {
            k.iter().rev().filter(|(l, _)| l.at >= since).fold((Vec::new(), Vec::new()), |(mut mine, mut others), (l, who)| {
                if who.as_ref() == Some(&me) { mine.push(l.clone()) } else { others.push(l.clone()) }
                (mine, others)
            })
        });
        let headers = [(header::CACHE_CONTROL, "no-store")];
        match engine.keep_session(preview, user, visitor, service, &why, bytes.to_vec(), crate::recording::Proxied { own: lines, named: others, received: now, ..Default::default() }).await {
            Ok(Some(id)) => (StatusCode::CREATED, headers, axum::Json(serde_json::json!({ "session": id }))).into_response(),
            Ok(None) => (headers, axum::Json(serde_json::json!({}))).into_response(),
            Err(crate::Error::Conflict(m)) => (StatusCode::TOO_MANY_REQUESTS, m).into_response(),
            Err(e) => e.into_response(),
        }
    }

    /// `POST /__roll/snapshot?name=` with the project's bypass secret and a PNG (at most
    /// [`SCREENSHOT_MAX`]): the team's tests' picture, kept as page `snap:<name>`. 401 without
    /// the secret (a fork's preview never has one), 400 for anything but a PNG.
    async fn snapshot(&self, preview: &str, req: Request) -> Response {
        if req.method() != axum::http::Method::POST {
            return (StatusCode::METHOD_NOT_ALLOWED, "POST a PNG").into_response();
        }
        let access = match self.store.access(preview) {
            Ok(a) => a,
            Err(_) => return (StatusCode::SERVICE_UNAVAILABLE, "try again").into_response(),
        };
        match self.automation(preview, access.as_ref(), req.headers()).await {
            Ok(true) => {}
            Ok(false) => return (StatusCode::UNAUTHORIZED, "send the project's bypass secret in x-roll-preview-bypass, or CI's OIDC token in x-roll-preview-oidc").into_response(),
            Err(e) => return unasked(preview, &e),
        }
        let query = req.uri().query().unwrap_or("").to_string();
        let param = |k: &str| query.split('&').filter_map(|kv| kv.split_once('=')).find(|(n, _)| *n == k).map(|(_, v)| percent_decode(v));
        let (name, head) = (param("name").unwrap_or_default(), param("head"));
        let Ok(png) = axum::body::to_bytes(req.into_body(), SCREENSHOT_MAX).await else { return (StatusCode::PAYLOAD_TOO_LARGE, "a PNG of 2 MiB at most").into_response() };
        if !png.starts_with(b"\x89PNG\r\n\x1a\n") {
            return (StatusCode::BAD_REQUEST, "the body is a PNG").into_response();
        }
        let e = match self.engine() {
            Ok(e) => e,
            Err(_) => return (StatusCode::SERVICE_UNAVAILABLE, "try again").into_response(),
        };
        match e.snapshot(preview, &name, head.as_deref(), png.to_vec()).await {
            Ok(head) => (StatusCode::CREATED, axum::Json(serde_json::json!({ "page": format!("snap:{name}"), "head": head }))).into_response(),
            Err(err) => err.into_response(),
        }
    }

    /// The notes a share link's guest sees on `path`: those left through it.
    async fn guest_notes(&self, preview: &str, share: &str, path: &str) -> Response {
        let here = match self.engine() {
            Ok(e) => e.guest_notes_of(preview, share, path).await.unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        ([(header::CONTENT_TYPE, "application/json"), (header::CACHE_CONTROL, "private, no-store")], axum::Json(here)).into_response()
    }

    /// Whether a request is the project's automation: the bypass secret in [`BYPASS_HEADER`], a
    /// `roll.toml` check's key for this preview there ([`Store::check_key`]: roll runs the repo's
    /// own tests on it), or CI's OIDC token in [`OIDC_HEADER`] that one of `bypass_issuers`
    /// takes. Never on a fork's preview. An error: it's the bypass secret, and whether its maker
    /// still may couldn't be read.
    async fn automation(&self, preview: &str, access: Option<&crate::store::Access>, headers: &axum::http::HeaderMap) -> anyhow::Result<bool> {
        let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
        if header(BYPASS_HEADER).is_some_and(|k| self.store.check_key_opens(preview, k)) {
            return Ok(true);
        }
        if self.bypassed(access, header(BYPASS_HEADER)).await? {
            return Ok(true);
        }
        Ok(match (access, header(OIDC_HEADER)) {
            (Some(access), Some(token)) => self.oidc_bypassed(preview, &access.project, token).await,
            _ => false,
        })
    }

    /// Whether `token` verifies through roll-oidc for one of `project`'s `bypass_issuers`, on
    /// a trusted preview of it. Checked at every request: only issuers' keys are cached.
    async fn oidc_bypassed(&self, preview: &str, project: &str, token: &str) -> bool {
        let Some(fetch) = self.oidc.get().cloned() else { return false };
        // Only an issuer the project names is ever fetched from, never one a token names.
        let Some(iss) = roll_oidc::Jwt::parse(token).ok().and_then(|j| j.str("iss").map(|i| i.trim_end_matches('/').to_string())) else { return false };
        let Ok(settings) = self.store.settings(project) else { return false };
        let rules: Vec<_> = settings.bypass_issuers.into_iter().filter(|b| b.issuer == iss).collect();
        if rules.is_empty() {
            return false;
        }
        // A fork's code would get what's sent to it, as the bypass secret's rule has it.
        let Ok(row) = self.store.row(preview) else { return false };
        if !row.trusted || row.project_id != project {
            return false;
        }
        let github = match (rules.iter().any(|b| b.subject.is_none()), self.engine()) {
            (true, Ok(e)) => e.github_repo(&row.repo).await,
            _ => None,
        };
        let Ok(now) = self.store.now_ms() else { return false };
        let (keys, token) = (self.oidc_keys.clone(), token.to_string());
        // A key fetch is blocking I/O (bounded by the guarded client).
        match tokio::task::spawn_blocking(move || crate::visit::oidc_admits(&rules, &keys, &*fetch, &token, github.as_ref(), now / 1000)).await {
            Ok(Ok(())) => true,
            Ok(Err(Some(why))) => {
                if self.oidc_told.lock().insert((preview.to_string(), why)) {
                    let _ = self.store.log(preview, why);
                }
                false
            }
            _ => false,
        }
    }

    /// Whether `given` is the project's bypass secret (never a fork's preview's: `access` has
    /// none) and its maker may still open the project's previews ([`crate::visit::bypass_visit`]).
    async fn bypassed(&self, access: Option<&crate::store::Access>, given: Option<&str>) -> anyhow::Result<bool> {
        let (Some(access), Some(given)) = (access, given) else { return Ok(false) };
        if !access.bypass.as_ref().is_some_and(|want| same(&crate::store::bypass_hash(given), want)) {
            return Ok(false);
        }
        crate::visit::bypass_visit(&self.store, self.engine().ok().as_deref(), &access.project, access.bypass_maker.as_deref(), access.bypass_checked, self.cfg.visitor_recheck).await
    }

    /// Link access: a request carries the preview's token in its query (it gets a cookie and is
    /// sent to the same URL without it) or in that cookie. Team access: a session of the
    /// preview's own, from a ticket roll's dashboard gave a person signed in (`visit.rs`); the
    /// link's token lets nobody in (a URL carrying it is sent on without it). Either way a share
    /// link and the CI bypass do; anything else is refused. `None`: let it through.
    async fn gate(&self, preview: &str, service: &str, req: &mut Request) -> Option<Response> {
        // A browser task's key (below) is roll's and the gate's: taken off the request whatever
        // the preview's access, so the app never sees it.
        let browser_keys = take_cookies(req, &self.host_only(browser_cookie(preview)));
        let access = match self.store.access(preview) {
            Ok(Some(a)) => a,
            Ok(None) => return None,
            Err(_) => return Some((StatusCode::SERVICE_UNAVAILABLE, "try again").into_response()),
        };
        if !access.required() {
            return None;
        }
        // A fork's code registers no service worker here: one sees its host's navigations before
        // roll does, with what a link or a hand-on carries in their URLs (the link's token, a
        // share link's, a ticket). A browser asks for a worker's script with this header and
        // registers nothing without an answer. The team's own code may (it holds the preview's
        // key anyway).
        if req.headers().get("service-worker").is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"script")) && !self.store.row(preview).is_ok_and(|r| r.trusted) {
            return Some((StatusCode::FORBIDDEN, [(header::CACHE_CONTROL, "no-store")], "a private preview of code from outside the repo registers no service worker").into_response());
        }
        // Automation (end-to-end tests in CI): the project's bypass secret, or CI's own OIDC
        // token, in a header, for every request (no cookie, no redirect).
        match self.automation(preview, Some(&access), req.headers()).await {
            Ok(true) => return None,
            Ok(false) => {}
            Err(e) => return Some(unasked(preview, &e)),
        }
        // One of the preview's own services calling another (a page rendered on the server asking
        // its API): the preview's key in a header, for every request (no cookie, no redirect).
        // Only this preview's opens it, and the service never sees the header.
        let given = req.headers().get(KEY_HEADER).and_then(|v| v.to_str().ok());
        if let Some(given) = given
            && let Ok(Some(want)) = self.store.service_key(preview)
            && same(given, &want)
        {
            return None;
        }
        // roll's own browser, where it's a task of its own and comes in as a visitor does
        // (`screenshot_apart`): its run's key, for this preview and its minutes, at every
        // request. A key that only reads opens nothing but a `GET` or a `HEAD`; nobody is signed
        // in by it and no toolbar is added.
        let reads = matches!(*req.method(), axum::http::Method::GET | axum::http::Method::HEAD);
        if browser_keys.iter().any(|k| self.store.browser_key_opens(preview, k, !reads)) {
            // A cookie's request, checked as a visitor's is (`Origin`, Fetch Metadata): another
            // site's page loaded in the same browser, another preview's included, makes none of
            // this preview's requests with the run's key.
            return self.by_cookie(preview, req);
        }
        // A CORS preflight from one of the preview's own pages (a browser sends it without
        // credentials, so no cookie could come with it): answered here, never by the app. The
        // request it clears still meets the gate.
        if let Some(r) = self.preflight(preview, req) {
            return Some(r);
        }
        let team = access.mode == crate::settings::Access::Team;
        let query = req.uri().query().unwrap_or("").to_string();
        let given = |name: &str| query.split('&').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == name).map(|(_, v)| v);
        // A webhook URL (Stripe's, GitHub's): its token in the query, for its one path only, at
        // every request (no cookie, no redirect); the service gets the request without it.
        if let Some(t) = given("roll_hook").map(str::to_string)
            && let Some(hook) = match crate::visit::webhook_visit(&self.store, self.engine().ok().as_ref(), preview, &t, service, req.uri().path(), self.cfg.visitor_recheck).await {
                Ok(hook) => hook,
                Err(e) => return Some(unasked(preview, &e)),
            }
        {
            let rest: Vec<&str> = query.split('&').filter(|kv| !kv.starts_with("roll_hook=") && !kv.is_empty()).collect();
            let path = req.uri().path().to_string();
            let Ok(uri) = (if rest.is_empty() { path } else { format!("{path}?{}", rest.join("&")) }).parse() else { return Some((StatusCode::BAD_REQUEST, "bad request").into_response()) };
            *req.uri_mut() = uri;
            if let Ok(now) = self.store.now_ms() {
                let _ = self.store.webhook_hit(&hook.id, now);
            }
            return None;
        }
        // A visitor's access handed on from another of the preview's hosts ([`Runtime::hand_on`]).
        // Like every way in that sets who a visitor is, only on a top-level navigation: any page
        // on the preview domain could otherwise sign a reviewer in as someone else.
        if req.uri().path() == PASS_PATH {
            if !self.top_navigation(req) {
                return Some(not_a_navigation());
            }
            return Some(self.pass(preview, service, &access, &query).await);
        }
        if team {
            // A ticket from roll's dashboard, coming back: the session it opens.
            if req.uri().path() == crate::visit::PATH {
                if !self.top_navigation(req) {
                    return Some(not_a_navigation());
                }
                return Some(self.land_visit(preview, req));
            }
            // An old link's token opens nothing here and never reaches the app: the same URL
            // without it.
            if given("roll_access").is_some() {
                return Some(self.without(req, "roll_access"));
            }
            // Any of the cookies by that name (a sibling preview can set junk on the parent
            // domain, and the browser sends both): one live session lets them in.
            for t in take_cookies(req, &self.host_only(crate::visit::cookie(preview))) {
                if let Some(user) = self.visitor(preview, &t).await {
                    if let Some(r) = self.by_cookie(preview, req) {
                        return Some(r);
                    }
                    if let Some(r) = self.hand_on(preview, service, req, &Came::Session(t.clone())) {
                        return Some(r);
                    }
                    req.extensions_mut().insert(ThroughRoll);
                    req.extensions_mut().insert(SignedIn(user));
                    return None;
                }
            }
        }
        let token = access.link_token().unwrap_or_default().to_string();
        let cookie = self.host_only(format!("roll_access_{preview}"));
        if !token.is_empty() && cookie_value(req, &cookie).is_some_and(|v| same(v, &token)) {
            if let Some(r) = self.by_cookie(preview, req) {
                return Some(r);
            }
            if let Some(r) = self.hand_on(preview, service, req, &Came::Link(token.clone())) {
                return Some(r);
            }
            req.extensions_mut().insert(ThroughRoll);
            return None;
        }
        // A share link (someone outside the team, until it ends), checked again at every request
        // so a revoked or ended one stops at once.
        let share_cookie = self.host_only(format!("roll_share_{preview}"));
        if let Some(t) = cookie_value(req, &share_cookie).map(str::to_string)
            && let Some(live) = match self.share_live(preview, &t).await {
                Ok(live) => live,
                Err(e) => return Some(unasked(preview, &e)),
            }
        {
            if let Some(r) = self.by_cookie(preview, req) {
                return Some(r);
            }
            if let Some(r) = self.hand_on(preview, service, req, &Came::Share(t.clone())) {
                return Some(r);
            }
            req.extensions_mut().insert(ShareVisit(live));
            return None;
        }
        // A link's token or a share link's in the URL becomes a cookie only on a browser's own
        // top-level navigation: anything else (an image, a script, a frame on another tenant's page)
        // is a 403 that sets nothing, before the token is even looked at.
        if (given("roll_access").is_some() || given("roll_share").is_some()) && !self.top_navigation(req) {
            return Some(not_a_navigation());
        }
        if !token.is_empty() && given("roll_access").is_some_and(|v| same(v, &token)) {
            return Some(self.enter(req, "roll_access", &cookie, &token, 2_592_000));
        }
        if let Some(t) = given("roll_share").map(str::to_string)
            && let Some(crate::store::LiveShare { ends, .. }) = match self.share_live(preview, &t).await {
                Ok(live) => live,
                Err(e) => return Some(unasked(preview, &e)),
            }
        {
            let t = t.as_str();
            crate::visit::share_followed(&self.store, preview, t);
            let now = self.store.now_ms().unwrap_or(ends);
            let left = ((ends - now) / 1000).max(1);
            return Some(self.enter(req, "roll_share", &share_cookie, t, left));
        }
        if let Some(r) = self.turned_away(preview, req) {
            return Some(r);
        }
        if team {
            return Some(self.sign_in(preview, req));
        }
        let through = match (&self.cfg.dashboard, self.store.row(preview)) {
            (Some(web), Ok(row)) => Some(format!(
                "{}/dashboard/projects/{}/previews?preview={preview}&go={}",
                web.trim_end_matches('/'),
                row.project_id,
                service
            )),
            _ => None,
        };
        Some(private_page(through.as_deref()))
    }

    /// A request the gate lets in by a visitor's cookie, before it goes anywhere. `None`: let it
    /// on.
    /// - Every preview is the same site, so a browser sends this host's `SameSite=Lax` cookie with
    ///   a request another preview's page makes (another tenant's code): one that names where it
    ///   comes from (`Origin`: a `fetch`, a form's post, a WebSocket) and isn't this host or one
    ///   of the preview's own is turned away, with nothing its page may read. A page load names
    ///   none. `null` (a form posted under `Referrer-Policy: no-referrer`, which any page can
    ///   ask for) is this host's own only when the browser says so (`Sec-Fetch-Site`).
    /// - One that names no origin (a `<script src>`, a stylesheet, an image) is judged by what
    ///   the browser says of it ([`Runtime::asked_from_elsewhere`]).
    /// - What a link carries in its URL ([`GRANTS`]) is roll's and comes off it, as a webhook's
    ///   token does, so the app never reads the token of a link followed again by someone
    ///   already in.
    fn by_cookie(&self, preview: &str, req: &mut Request) -> Option<Response> {
        if let Some(origin) = req.headers().get(header::ORIGIN) {
            let same_origin = req.headers().get("sec-fetch-site").is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"same-origin"));
            let own = origin.to_str().is_ok_and(|o| match o {
                "null" => same_origin,
                o => self.own_origin(preview, req, o),
            });
            if !own {
                return Some((StatusCode::FORBIDDEN, [(header::CACHE_CONTROL, "no-store")], FROM_ELSEWHERE).into_response());
            }
        } else if let Some(why) = self.asked_from_elsewhere(preview, req) {
            return Some((StatusCode::FORBIDDEN, [(header::CACHE_CONTROL, "no-store")], why).into_response());
        }
        let query = req.uri().query()?;
        let carried = |kv: &&str| GRANTS.contains(&kv.split('=').next().unwrap_or(""));
        if !query.split('&').any(|kv| carried(&kv)) {
            return None;
        }
        let rest: Vec<&str> = query.split('&').filter(|kv| !kv.is_empty() && !carried(kv)).collect();
        let path = req.uri().path();
        let Ok(uri) = (if rest.is_empty() { path.to_string() } else { format!("{path}?{}", rest.join("&")) }).parse() else { return Some((StatusCode::BAD_REQUEST, "bad request").into_response()) };
        *req.uri_mut() = uri;
        None
    }

    /// Whether `origin` (`scheme://host`) is the host `req` asks, or another of the preview's own.
    fn own_origin(&self, preview: &str, req: &Request, origin: &str) -> bool {
        let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
        origin.split_once("://").is_some_and(|(_, h)| !h.is_empty() && h == host) || self.own_origins(preview).iter().any(|(_, own)| own == origin)
    }

    /// A visitor's request that names no `Origin` (a `<script src>`, a stylesheet, an image: a
    /// `GET` a page makes without CORS) and that a page outside the preview made. Another
    /// preview's page can't read such an answer, but one that is a script runs in it (JSONP) and
    /// one that is a stylesheet styles it. `Some`: why it is refused.
    /// - Only what a browser says of a request tells (Fetch Metadata, which a page can't set or
    ///   take off): one from this host itself (`Sec-Fetch-Site: same-origin`), one a person
    ///   started (`none`), a navigation (`Sec-Fetch-Mode: navigate`: a link followed, a frame)
    ///   and one from a client that sends none of it go on as before.
    /// - `Referer` names the page: let on from this host or one of the preview's own, refused
    ///   from any other, whatever was asked for (an image too).
    /// - Without `Referer` the page is unknown, and any page can leave it out
    ///   (`Referrer-Policy: no-referrer`), another preview's too. So what would run in the page
    ///   that asked ([`RUNS_IN_ITS_PAGE`]) is refused, which is the part that protects: refusing
    ///   only a `Referer` that names another host would stop nobody who leaves it out. The
    ///   preview's own page that asks a sibling for a script without one gets the 403 too, and
    ///   its words say what to do. An image, a video or a `no-cors` fetch goes on: nothing of
    ///   its answer is the page's to read.
    fn asked_from_elsewhere(&self, preview: &str, req: &Request) -> Option<&'static str> {
        let said = |name: &str| req.headers().get(name).and_then(|v| v.to_str().ok()).map(|v| v.trim().to_ascii_lowercase());
        let another = matches!(said("sec-fetch-site").as_deref(), Some("same-site" | "cross-site"));
        if !another || said("sec-fetch-mode").as_deref() == Some("navigate") {
            return None;
        }
        match req.headers().get(header::REFERER).filter(|r| !r.is_empty()) {
            Some(page) => {
                let own = page.to_str().ok().and_then(origin_of).is_some_and(|o| self.own_origin(preview, req, &o));
                (!own).then_some(FROM_ELSEWHERE)
            }
            None => said("sec-fetch-dest").is_some_and(|dest| RUNS_IN_ITS_PAGE.contains(&dest.as_str())).then_some(FROM_NO_PAGE),
        }
    }

    /// The preview's hosts this gate serves, as `(service, origin)`: its services, then the
    /// earlier pushes it keeps. Each is looked up again by its host, so a visitor's access is
    /// only ever sent to a name that comes back to this gate as this preview.
    fn own_origins(&self, preview: &str) -> Vec<(String, String)> {
        let services = self.store.services(preview).unwrap_or_default().into_iter().map(|s| (s.name, s.url));
        let pinned = self.store.pinned(preview).unwrap_or_default().into_iter().map(|p| (format!("{}@{}", p.service, p.revision), p.url));
        services
            .chain(pinned)
            .filter_map(|(name, url)| {
                let origin = origin_of(&url)?;
                let served = self.service_for_host(origin.split_once("://")?.1).ok()??;
                (served.0 == preview && served.1 == name).then_some((name, origin))
            })
            .collect()
    }

    /// The origins of the preview's services, each once, in order.
    fn service_origins(&self, preview: &str) -> Vec<String> {
        let mut own: Vec<String> = self.store.services(preview).unwrap_or_default().into_iter().filter_map(|s| origin_of(&s.url)).collect();
        own.sort();
        own.dedup();
        own
    }

    /// roll's answer to a CORS preflight (`OPTIONS` with `Access-Control-Request-Method`) whose
    /// `Origin` is one of the preview's own hosts: that origin, with credentials (the request it
    /// clears brings the visitor's cookie for this host), for the method and headers it asked.
    /// Anyone can send such a request, so it never reaches the app (nor wakes it) and says nothing
    /// about it. Any other preflight falls to the gate.
    fn preflight(&self, preview: &str, req: &Request) -> Option<Response> {
        if req.method() != axum::http::Method::OPTIONS {
            return None;
        }
        let method = req.headers().get(header::ACCESS_CONTROL_REQUEST_METHOD)?.clone();
        let origin = req.headers().get(header::ORIGIN)?.clone();
        let asked = origin.to_str().ok()?;
        if !self.own_origins(preview).iter().any(|(_, own)| own == asked) {
            return None;
        }
        let mut r = StatusCode::NO_CONTENT.into_response();
        let h = r.headers_mut();
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        h.insert(header::ACCESS_CONTROL_ALLOW_CREDENTIALS, HeaderValue::from_static("true"));
        h.insert(header::ACCESS_CONTROL_ALLOW_METHODS, method);
        if let Some(headers) = req.headers().get(header::ACCESS_CONTROL_REQUEST_HEADERS) {
            h.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, headers.clone());
        }
        h.insert(header::ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("600"));
        h.insert(header::VARY, HeaderValue::from_static("Origin, Access-Control-Request-Method, Access-Control-Request-Headers"));
        Some(r)
    }

    /// A request from one of the preview's own pages that the gate turns away (a `fetch` without
    /// the visitor's cookie for this host): a 401 that page's code may read, saying how to bring
    /// it. A page load, or a request from anywhere else, gets the gate's own answer.
    fn turned_away(&self, preview: &str, req: &Request) -> Option<Response> {
        let origin = req.headers().get(header::ORIGIN)?.clone();
        let asked = origin.to_str().ok()?;
        if is_page_load(req) || !self.own_origins(preview).iter().any(|(_, own)| own == asked) {
            return None;
        }
        let mut r = (StatusCode::UNAUTHORIZED, [(header::CONTENT_TYPE, "text/plain; charset=utf-8"), (header::CACHE_CONTROL, "no-store")], OWN_PAGE_TURNED_AWAY).into_response();
        r.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        r.headers_mut().insert(header::ACCESS_CONTROL_ALLOW_CREDENTIALS, HeaderValue::from_static("true"));
        r.headers_mut().insert(header::VARY, HeaderValue::from_static("Origin"));
        Some(r)
    }

    /// A page load the gate let in by a cookie of this host's: the visitor's access handed on to
    /// the preview's other services, so the page's requests to them (`credentials: "include"`)
    /// carry a cookie of each host's own. Cookies are host-only and the preview domain is shared
    /// by every preview, so nothing is set on a parent domain: the browser is sent through
    /// [`PASS_PATH`] on each other service and back, once per way in (a cookie on this host
    /// remembers it: a new link, session or service starts another round). Only a navigation a
    /// browser says is one (`Sec-Fetch-Dest: document`, which it sends over HTTPS and on
    /// localhost): a browser keeps the cookie that ends the round, and a script sending a pasted
    /// cookie, which may keep none, is never sent round in circles. `None`: nothing to hand on.
    fn hand_on(&self, preview: &str, service: &str, req: &mut Request, came: &Came) -> Option<Response> {
        let navigation = req.headers().get("sec-fetch-dest").and_then(|v| v.to_str().ok()).is_some_and(|d| d.eq_ignore_ascii_case("document"));
        if req.method() != axum::http::Method::GET || !navigation || req.uri().path().starts_with("/__roll/") {
            return None;
        }
        let own = self.own_origins(preview);
        // Only from a host that is itself one of them.
        if !own.iter().any(|(name, _)| name == service) {
            return None;
        }
        let (_, first) = others(&own, service).next()?;
        let (name, mark) = (self.host_only(pass_cookie(preview)), came.mark(&own));
        if take_cookies(req, &name).iter().any(|v| same(v, &mark)) {
            return None;
        }
        let grant = self.grant(preview, came)?;
        let to = req.uri().path_and_query().map_or("/", |p| p.as_str());
        let mut r = passed_on(&format!("{first}{PASS_PATH}?{grant}&from={}&to={}", crate::visit::encode(service), crate::visit::encode(to)))?;
        r.headers_mut().append(header::SET_COOKIE, self.roll_cookie(&name, &mark, PASS_REMEMBERED_S)?);
        Some(r)
    }

    /// What lets the visitor in at the next host: the link's or the share link's token, as the
    /// links roll hands out carry them (taken off the URL at once), or for a person signed in to
    /// roll a one-use ticket for their session's person and roll session.
    fn grant(&self, preview: &str, came: &Came) -> Option<String> {
        match came {
            Came::Link(t) => Some(format!("roll_access={}", crate::visit::encode(t))),
            Came::Share(t) => Some(format!("roll_share={}", crate::visit::encode(t))),
            Came::Session(t) => {
                let s = self.store.visit_session(&crate::store::bypass_hash(t), preview).ok()??;
                let ticket = format!("rlv_{}", crate::store::new_token());
                let until = self.store.now_ms().ok()? + crate::visit::TICKET_MS;
                // No handle: the one their visit has stays.
                self.store.put_visit_ticket(&crate::store::bypass_hash(&ticket), preview, &s.project, &s.user, "", &s.roll_session, until, Some(s.expires_at)).ok()?.then(|| format!("ticket={ticket}"))
            }
        }
    }

    /// The name of one of roll's own cookies on a preview's hosts: on HTTPS with `__Host-`, so no
    /// other host under the preview domain (another tenant's preview) can set or shadow it for
    /// this one (`Domain=` on the parent). Plain HTTP (local development) can't set a `__Host-`
    /// cookie: the name as it is, as roll apps' gate does. Cookies by the old names are never
    /// read (one set from another host can't be told from roll's), only kept from the app.
    fn host_only(&self, name: String) -> String {
        if self.cfg.scheme == "https" { format!("__Host-{name}") } else { name }
    }

    /// Whether `req` is a browser's own top-level navigation (`Sec-Fetch-Mode: navigate`,
    /// `Sec-Fetch-Dest: document`): the only request a way in takes ([`PASS_PATH`],
    /// [`crate::visit::PATH`], a link's or a share link's token in the URL), so an image, a script
    /// or a frame on any page signs nobody in. roll apps' gate (`public.rs`) has the same rule. A browser sends Fetch Metadata over HTTPS (and to
    /// localhost); on plain HTTP (local development) a request without any is taken as one.
    fn top_navigation(&self, req: &Request) -> bool {
        let said = |h: &str| req.headers().get(h).and_then(|v| v.to_str().ok()).map(str::to_ascii_lowercase);
        match (said("sec-fetch-mode"), said("sec-fetch-dest")) {
            (None, None) => self.cfg.scheme != "https",
            (mode, dest) => mode.as_deref() == Some("navigate") && dest.as_deref() == Some("document"),
        }
    }

    /// One of roll's own cookies on a preview's host: host-only, `HttpOnly`, for `life` seconds.
    fn roll_cookie(&self, name: &str, value: &str, life: i64) -> Option<HeaderValue> {
        let secure = if self.cfg.scheme == "https" { "; Secure" } else { "" };
        HeaderValue::from_str(&format!("{name}={value}; Path=/; Max-Age={life}; HttpOnly; SameSite=Lax{secure}")).ok()
    }

    /// [`PASS_PATH`] on one of the preview's hosts: what the visitor came in by on host `from`
    /// (the link's token, a share link's, or a one-use ticket for a session) becomes this host's
    /// own cookie, as it would have here, and the browser goes on to the next service, or back to
    /// `from` at the page it asked for. Only ever to one of the preview's own hosts; a grant that
    /// doesn't hold sets nothing and goes straight back. The app never sees any of it. A session
    /// opened here ends with the one it came from, and a share link followed here is in the
    /// preview's activity as one followed at its first host is.
    async fn pass(&self, preview: &str, service: &str, access: &crate::store::Access, query: &str) -> Response {
        let param = |k: &str| query.split('&').filter_map(|kv| kv.split_once('=')).find(|(n, _)| *n == k).map(|(_, v)| percent_decode(v));
        let own = self.own_origins(preview);
        let from = param("from").unwrap_or_default();
        let Some((_, back)) = own.iter().find(|(name, _)| *name == from) else { return private_page(None) };
        let to = crate::visit::local_path(&param("to").unwrap_or_default());
        let home = format!("{back}{to}");
        let Ok(now) = self.store.now_ms() else { return (StatusCode::SERVICE_UNAVAILABLE, "try again").into_response() };
        // How they're in here now, and this host's cookie for it: its name, value and life in
        // seconds, each as it would be had they come in here (a share link's ends with the link).
        let came = if let Some(t) = param("roll_access").filter(|t| access.link_token().is_some_and(|token| same(t, token))) {
            Some((self.host_only(format!("roll_access_{preview}")), t.clone(), Came::Link(t), 2_592_000))
        } else if let Some(t) = param("roll_share")
            && let Some(live) = match self.share_live(preview, &t).await {
                Ok(live) => live,
                Err(e) => return unasked(preview, &e),
            }
        {
            crate::visit::share_followed(&self.store, preview, &t);
            Some((self.host_only(format!("roll_share_{preview}")), t.clone(), Came::Share(t), ((live.ends - now) / 1000).max(1)))
        } else if access.mode == crate::settings::Access::Team
            && let Some(t) = param("ticket")
        {
            let session = format!("rls_{}", crate::store::new_token());
            let hash = crate::store::bypass_hash(&session);
            match self.store.open_visit_session(&crate::store::bypass_hash(&t), &hash, preview, now + crate::visit::SESSION_S * 1000, now) {
                Ok(Some(s)) => {
                    // Nobody was asked for this ticket (a dashboard's is given after asking): its
                    // session's first request asks whether its person still may, not one 5 minutes on.
                    let _ = self.store.visit_checked(&hash, preview, &s.user, 0);
                    // It ends when the session it was handed on from does: going from host to
                    // host renews nothing.
                    Some((self.host_only(crate::visit::cookie(preview)), session.clone(), Came::Session(session), ((s.expires_at - now) / 1000).max(1)))
                }
                _ => None,
            }
        } else {
            None
        };
        let Some((name, value, came, life)) = came else { return passed_on(&home).unwrap_or_else(|| private_page(None)) };
        // The service after this one, in their order; after the last, back where they were.
        let next = others(&own, &from).skip_while(|(name, _)| name != service).nth(1).and_then(|(_, origin)| Some(format!("{origin}{PASS_PATH}?{}&from={}&to={}", self.grant(preview, &came)?, crate::visit::encode(&from), crate::visit::encode(&to))));
        let Some(mut r) = passed_on(next.as_deref().unwrap_or(&home)) else { return private_page(None) };
        for c in [self.roll_cookie(&name, &value, life), self.roll_cookie(&self.host_only(pass_cookie(preview)), &came.mark(&own), PASS_REMEMBERED_S)].into_iter().flatten() {
            r.headers_mut().append(header::SET_COOKIE, c);
        }
        r
    }

    /// A visitor with no session of a team-access preview's: a page load goes to roll's
    /// dashboard, which signs them in and sends them back with a ticket; anything else is a 401
    /// that says where.
    fn sign_in(&self, preview: &str, req: &Request) -> Response {
        let Some(web) = self.cfg.dashboard.as_deref() else {
            return roll_page(StatusCode::UNAUTHORIZED, "This preview is private", "<p>It lets in people signed in to roll, and this node doesn't know where roll is.</p>");
        };
        let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
        let back = format!("{}://{host}{}", self.cfg.scheme, req.uri().path_and_query().map_or("/", |p| p.as_str()));
        let url = format!("{}/dashboard/previews/visit?preview={}&to={}", web.trim_end_matches('/'), crate::visit::encode(preview), crate::visit::encode(&back));
        let get = matches!(*req.method(), axum::http::Method::GET | axum::http::Method::HEAD);
        if get
            && is_page_load(req)
            && let Ok(l) = HeaderValue::from_str(&url)
        {
            let mut r = StatusCode::FOUND.into_response();
            r.headers_mut().insert(header::LOCATION, l);
            r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            return r;
        }
        roll_page(StatusCode::UNAUTHORIZED, "This preview is private", &format!("<p><a href=\"{}\">Sign in to roll</a> to open it: it lets in people who can open its project.</p>", escape(&url)))
    }

    /// `/__roll/visit?ticket=…&to=…` on the preview's own host: the ticket traded for a session
    /// cookie (host-only, 12 hours), then on to `to` on the same site.
    fn land_visit(&self, preview: &str, req: &Request) -> Response {
        let mut ticket = None;
        let mut to = "/".to_string();
        for pair in req.uri().query().unwrap_or("").split('&') {
            if let Some(v) = pair.strip_prefix("ticket=") {
                ticket = Some(percent_decode(v));
            } else if let Some(v) = pair.strip_prefix("to=") {
                to = crate::visit::local_path(&percent_decode(v));
            }
        }
        let expired = || roll_page(StatusCode::UNAUTHORIZED, "This sign-in link has expired", "<p>Open the page again: roll signs you in and sends you back.</p>");
        // Where it goes, checked before the ticket is used.
        let Ok(location) = HeaderValue::from_str(&to) else { return expired() };
        let Ok(now) = self.store.now_ms() else { return (StatusCode::SERVICE_UNAVAILABLE, "try again").into_response() };
        let Some(ticket) = ticket else { return expired() };
        let session = format!("rls_{}", crate::store::new_token());
        match self.store.open_visit_session(&crate::store::bypass_hash(&ticket), &crate::store::bypass_hash(&session), preview, now + crate::visit::SESSION_S * 1000, now) {
            Ok(Some(_)) => {}
            Ok(None) => return expired(),
            Err(_) => return (StatusCode::SERVICE_UNAVAILABLE, "try again").into_response(),
        }
        let secure = if self.cfg.scheme == "https" { "; Secure" } else { "" };
        let set = format!("{}={session}; Path=/; Max-Age={}; HttpOnly; SameSite=Lax{secure}", self.host_only(crate::visit::cookie(preview)), crate::visit::SESSION_S);
        let mut r = StatusCode::FOUND.into_response();
        let Ok(c) = HeaderValue::from_str(&set) else { return expired() };
        r.headers_mut().insert(header::LOCATION, location);
        r.headers_mut().insert(header::SET_COOKIE, c);
        r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        r
    }

    /// Share link `token` of `preview`, if it's live ([`Engine::share_visit`]).
    async fn share_live(&self, preview: &str, token: &str) -> anyhow::Result<Option<crate::store::LiveShare>> {
        crate::visit::share_visit(&self.store, self.engine().ok().as_ref(), preview, token, self.cfg.visitor_recheck).await
    }

    /// Whether `token` is a live session in `preview` whose person may still open the project
    /// and whose roll session still signs them in, asked again (off the async workers: it reads
    /// roll's accounts) once it was last asked `visitor_recheck` ago; a session that may not
    /// ends now.
    async fn visitor(&self, preview: &str, token: &str) -> Option<String> {
        let hash = crate::store::bypass_hash(token);
        let (Ok(Some(s)), Ok(now)) = (self.store.visit_session(&hash, preview), self.store.now_ms()) else { return None };
        if s.expires_at <= now {
            return None;
        }
        let user = s.user.clone();
        if s.checked_at <= now - self.cfg.visitor_recheck.as_millis() as i64 {
            let engine = self.engine().ok()?;
            let may = tokio::task::spawn_blocking(move || engine.may_open(&s.user, &s.roll_session, &s.project)).await.unwrap_or(false);
            if !may {
                let _ = self.store.end_visit_session(&hash);
                return None;
            }
            let _ = self.store.visit_checked(&hash, preview, &user, now);
        }
        Some(user)
    }

    /// [`Runtime::proxy_to`], kept in the preview's request log (a write with its body too, where
    /// the project replays writes).
    async fn proxy(self: &Arc<Self>, preview: &str, service: &str, mut req: Request, feedback: bool) -> Response {
        let started = std::time::Instant::now();
        let (method, path) = (roll_net::said::method_start(req.method().as_str()), req.uri().path().chars().take(300).collect::<String>());
        let visitor = req.extensions().get::<OwnVisit>().cloned();
        let trace = self.trace_of(preview, &mut req);
        let write = match self.write_to_keep(preview, service, &mut req).await {
            Ok(w) => w,
            Err(e) => return (StatusCode::BAD_REQUEST, e).into_response(),
        };
        let mut resp = self.proxy_to(preview, service, req, feedback).await;
        // Not after its services went (removed, or moved to another node meanwhile).
        if !self.live.lock().keys().any(|(p, _)| p == preview) {
            return resp;
        }
        if let Some(w) = write
            && let Err(e) = self.store.keep_write(preview, &w)
        {
            warn!(preview, error = %e, "previews: keeping a write to replay");
        }
        let id = hex::encode(roll_crypto::random_array::<8>());
        timed_by_roll(resp.headers_mut(), &id, &self.service_origins(preview));
        let line = crate::RequestLine { at: self.store.now_ms().unwrap_or(0), service: service.into(), method, path, status: resp.status().as_u16(), ms: started.elapsed().as_millis() as u64, trace, id: Some(id) };
        let mut all = self.requests.lock();
        let kept = all.entry(preview.to_string()).or_default();
        kept.push_back((line, visitor));
        if kept.len() > REQUESTS_KEPT {
            kept.pop_front();
        }
        resp
    }

    /// The request's trace, where the project keeps traces (`traces`): the one its own
    /// `traceparent` names, or one started here, said to the service in a `traceparent` whose
    /// parent is roll's proxy ([`crate::engine::traces::PROXY_SPAN`]: the intake takes it off, so
    /// the service's span stays the trace's root). Its request line names it.
    fn trace_of(&self, preview: &str, req: &mut Request) -> Option<String> {
        let traceparent = HeaderName::from_static("traceparent");
        if !self.store.row(preview).ok().and_then(|r| self.store.settings(&r.project_id).ok()).is_some_and(|s| s.traces) {
            return None;
        }
        if let Some(named) = req.headers().get(&traceparent).and_then(|v| v.to_str().ok()).and_then(crate::engine::traces::traceparent_trace) {
            return Some(named);
        }
        let mut id = [0u8; 16];
        roll_crypto::random(&mut id);
        let trace = hex::encode(id);
        let header = HeaderValue::from_str(&format!("00-{trace}-{}-01", crate::engine::traces::PROXY_SPAN)).ok()?;
        req.headers_mut().insert(traceparent, header);
        Some(trace)
    }

    /// `POST /__roll/requests` from the page's button, as its note's form opens: this visitor's
    /// own requests through roll in the last [`crate::notes::NOTE_REQUESTS_MS`] (the lines this
    /// node kept under their visit's id, newest first, at most [`crate::notes::NOTE_REQUESTS`]),
    /// kept for their note under a token ([`crate::Engine::keep_requests`]). From this page only
    /// (`own_origin`: its `Origin` is this host); the lines themselves never go back to the page.
    async fn own_requests(&self, preview: &str, guest: Option<&crate::store::LiveShare>, visitor: Option<&OwnVisit>, own_origin: bool) -> Response {
        if !own_origin {
            return (StatusCode::FORBIDDEN, "asked from the preview's own pages").into_response();
        }
        let Ok(now) = self.store.now_ms() else { return (StatusCode::SERVICE_UNAVAILABLE, "try again").into_response() };
        let since = now - crate::notes::NOTE_REQUESTS_MS;
        let lines: Vec<crate::RequestLine> = match visitor {
            Some(me) => self.own_lines(preview, me, since).into_iter().take(crate::notes::NOTE_REQUESTS).collect(),
            None => Vec::new(),
        };
        let count = lines.len();
        let Ok(engine) = self.engine() else { return StatusCode::SERVICE_UNAVAILABLE.into_response() };
        let headers = [(header::CACHE_CONTROL, "no-store")];
        match engine.keep_requests(preview, guest, visitor.map_or("", |OwnVisit(v)| v.as_str()), lines).await {
            Ok(Some(token)) => (StatusCode::CREATED, headers, axum::Json(serde_json::json!({ "through": token, "count": count }))).into_response(),
            Ok(None) => (headers, axum::Json(serde_json::json!({ "count": 0 }))).into_response(),
            Err(crate::Error::Conflict(m)) => (StatusCode::TOO_MANY_REQUESTS, m).into_response(),
            Err(e) => e.into_response(),
        }
    }

    /// Visitor `me`'s own requests through roll on preview `preview` since `since` (ms), newest
    /// first, as this node kept them.
    fn own_lines(&self, preview: &str, me: &OwnVisit, since: i64) -> Vec<crate::RequestLine> {
        self.requests.lock().get(preview).map(|k| k.iter().rev().filter(|(l, who)| who.as_ref() == Some(me) && l.at >= since).map(|(l, _)| l.clone()).collect()).unwrap_or_default()
    }

    /// A request line as the proxy keeps it for the visit whose page carries `visit` (its
    /// `roll_own_` cookie), for tests that have no service to proxy to.
    #[cfg(test)]
    pub(crate) fn log_request(&self, preview: &str, line: crate::RequestLine, visit: &str) {
        self.requests.lock().entry(preview.to_string()).or_default().push_back((line, Some(OwnVisit(crate::store::bypass_hash(visit)))));
    }

    /// A write to keep for replays on copies of the data (`replay_writes`): to a trusted change's
    /// preview's own service (not an earlier push's or a replay's `web@…`; never main's or a
    /// branch's preview's, which no replay sends: only a change's own writes are replayed, so
    /// what their visitors typed is never kept), with a `Content-Length` of at
    /// most [`crate::store::WRITE_BODY_MAX`]. Its body is read and put back; its method, path
    /// (never the query) and content type are kept, never its other headers (a visitor's cookies
    /// are their credentials).
    async fn write_to_keep(&self, preview: &str, service: &str, req: &mut Request) -> Result<Option<crate::store::KeptWrite>, &'static str> {
        use base64::Engine as _;
        let m = req.method();
        if !matches!(*m, axum::http::Method::POST | axum::http::Method::PUT | axum::http::Method::PATCH | axum::http::Method::DELETE) || service.contains('@') || is_upgrade(req.headers()) {
            return Ok(None);
        }
        let len = match req.headers().get(header::CONTENT_LENGTH).map(|v| v.to_str().ok().and_then(|v| v.parse::<usize>().ok())) {
            Some(Some(n)) => n,
            None if !req.headers().contains_key(header::TRANSFER_ENCODING) => 0,
            _ => return Ok(None),
        };
        if len > crate::store::WRITE_BODY_MAX || self.store.sealer.get().is_none() {
            return Ok(None);
        }
        let Ok(r) = self.store.row(preview) else { return Ok(None) };
        if !r.trusted || r.change_id.is_none() || !self.store.settings(&r.project_id).is_ok_and(|s| s.replay_writes) {
            return Ok(None);
        }
        let body = std::mem::take(req.body_mut());
        let Ok(bytes) = axum::body::to_bytes(body, crate::store::WRITE_BODY_MAX).await else {
            return Err("the request's body didn't arrive whole");
        };
        let w = crate::store::KeptWrite {
            at: 0,
            service: service.to_string(),
            method: req.method().to_string(),
            path: req.uri().path().chars().take(300).collect(),
            content_type: req.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).map(|v| v.chars().take(200).collect()),
            body: base64::engine::general_purpose::STANDARD.encode(&bytes),
        };
        *req.body_mut() = Body::from(bytes);
        Ok(Some(w))
    }

    /// `method` `path` (with `body`) to the service through its proxy, as roll reads a page: its
    /// status, the headers worth seeing, and its body up to `most` bytes.
    #[allow(clippy::too_many_arguments)]
    async fn ask(self: &Arc<Self>, preview: &str, service: &str, method: axum::http::Method, path: &str, content_type: Option<&str>, body: Vec<u8>, most: usize) -> anyhow::Result<crate::ports::Fetched> {
        Ok(read_answer(self.asked(preview, service, crate::ports::Ask { method: method.as_str(), path, content_type, body, session: None }).await?, most).await)
    }

    /// [`Self::ask`]'s request sent, with its session (a replay's sign-in's, only ever to a
    /// replay's run on a copy): the service's answer.
    async fn asked(self: &Arc<Self>, preview: &str, service: &str, ask: crate::ports::Ask<'_>) -> anyhow::Result<Response> {
        let crate::ports::Ask { method, path, content_type, body, session } = ask;
        let method = axum::http::Method::from_bytes(method.as_bytes())?;
        let host = self.store.service_host(preview, service)?.ok_or_else(|| anyhow::anyhow!("no service {service}"))?;
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, format!("{host}.{}", self.cfg.domain))
            .header(header::ACCEPT, "text/html,application/json,text/plain;q=0.9,*/*;q=0.5")
            .header(header::ACCEPT_ENCODING, "identity");
        if let Some(t) = content_type {
            req = req.header(header::CONTENT_TYPE, t);
        }
        if let Some(s) = session {
            anyhow::ensure!(replay_run(service), "a replay's session only goes to its own run on a copy");
            // A header its app's answer can't be sent back as fails the request: never sent on.
            if let Some(c) = &s.cookie {
                req = req.header(header::COOKIE, HeaderValue::from_str(c).map_err(|_| anyhow::anyhow!("the sign-in's cookie isn't a header's value"))?);
            }
            if let Some(a) = &s.authorization {
                let mut a = HeaderValue::from_str(a).map_err(|_| anyhow::anyhow!("the sign-in's Authorization isn't a header's value"))?;
                a.set_sensitive(true);
                req = req.header(header::AUTHORIZATION, a);
            }
        }
        Ok(self.proxy(preview, service, req.body(Body::from(body))?, false).await)
    }

    async fn proxy_to(self: &Arc<Self>, preview: &str, service: &str, mut req: Request, feedback: bool) -> Response {
        // Swapped for a laptop's process: its requests go there, not to the container.
        let laptop = self.swaps.lock().get(&(preview.to_string(), service.to_string())).cloned();
        if let Some(laptop) = laptop {
            return self.to_laptop(laptop, req, feedback).await;
        }
        // Gone, or waiting for a writer's approval: nothing of it starts.
        if let Some(r) = self.not_running(preview) {
            return r;
        }
        // Asleep for its project's spent budget: only someone who can write the project starts it.
        let visitor = req.extensions().get::<SignedIn>().map(|u| u.0.clone());
        if let Some(r) = self.budget_asleep(preview, service, visitor).await {
            return r;
        }
        let signed_in = req.extensions().get::<SignedIn>().is_some();
        let mut retried = false;
        let addr = loop {
            let addr = match self.ready(preview, service, self.cfg.wait).await {
                Ok(a) => a,
                // Stopped while it woke (a sleep or a deploy landing then) and the preview is still
                // there: the waking page, whose refresh starts what runs now.
                Err(u) if u.overtaken() && self.store.row(preview).is_ok_and(|r| r.desired == crate::Desired::Active && r.state != crate::State::AwaitingApproval) => {
                    return self.waking_page(preview, service);
                }
                Err(u) => return self.unavailable(preview, service, u, signed_in),
            };
            // A container that died underneath us: start it again, once.
            if retried || answers(addr).await {
                break addr;
            }
            retried = true;
            // Only the container it reached: if that one was already replaced (a deploy stopped
            // it, a new one is starting), stopping now would kill the new one.
            let live = self.live(preview, service);
            if matches!(*live.phase.borrow(), Phase::Running { addr: a } if a == addr) {
                self.stop(preview, service, &live, Some("the container stopped answering".into())).await;
            }
        };
        let pq = req.uri().path_and_query().map(|p| p.as_str().to_string()).unwrap_or_else(|| "/".into());
        let Ok(uri) = format!("http://{addr}{pq}").parse::<Uri>() else {
            return (StatusCode::BAD_REQUEST, "bad request").into_response();
        };
        let upgrade = is_upgrade(req.headers());
        let client_upgrade = upgrade.then(|| hyper::upgrade::on(&mut req));
        let host = req.headers().get(header::HOST).cloned();
        *req.uri_mut() = uri;
        *req.version_mut() = axum::http::Version::HTTP_11;
        strip_hop_by_hop(req.headers_mut(), upgrade);
        only_ours_for_the_app(req.headers_mut());
        if let Some(h) = host {
            req.headers_mut().insert(HeaderName::from_static("x-forwarded-host"), h);
        }
        req.headers_mut().insert(HeaderName::from_static("x-forwarded-proto"), HeaderValue::from_str(&self.cfg.scheme).unwrap_or(HeaderValue::from_static("http")));
        // A page that gets the feedback button is asked for whole and uncompressed.
        if feedback {
            req.headers_mut().insert(header::ACCEPT_ENCODING, HeaderValue::from_static("identity"));
        }
        let mut resp = match self.client.request(req).await {
            Ok(r) => r,
            Err(e) => return (StatusCode::BAD_GATEWAY, format!("the preview didn't answer: {e}")).into_response(),
        };
        if resp.status() == StatusCode::SWITCHING_PROTOCOLS
            && let Some(client_upgrade) = client_upgrade
        {
            let upstream = hyper::upgrade::on(&mut resp);
            tokio::spawn(async move {
                if let (Ok(a), Ok(b)) = tokio::join!(client_upgrade, upstream) {
                    let _ = tokio::io::copy_bidirectional(&mut TokioIo::new(a), &mut TokioIo::new(b)).await;
                }
            });
        } else {
            strip_hop_by_hop(resp.headers_mut(), false);
        }
        strip_roll_headers(resp.headers_mut());
        let resp = resp.map(Body::new);
        if feedback { add_feedback(resp) } else { resp }
    }

    /// Skew protection (`roll.toml` `skew_protection`; Vercel's): a request a page loaded before a
    /// push makes, naming the push that served it, goes to that push's own service (`web@<rev>`,
    /// as its own URL would, past the same gate), while it's kept and for a day after it was
    /// replaced. A page load always gets the current push, and a cookie naming it, so a reload
    /// moves a visitor on. The cookie is roll's: the app never sees it.
    fn skew(&self, preview: &str, service: String, req: &mut Request) -> (String, Option<String>) {
        let cookie = take_cookies(req, &self.host_only(SKEW_COOKIE.into())).pop();
        if service.contains('@') {
            return (service, None);
        }
        let page = req.method() == axum::http::Method::GET && is_page_load(req);
        let asked = if page { None } else { skew_asked(req, cookie) };
        if !page && asked.is_none() {
            return (service, None);
        }
        match self.store.skew(preview, &service, asked.as_deref()) {
            Ok(Some((current, _))) if page => (service, Some(current)),
            Ok(Some((_, true))) => (format!("{service}@{}", asked.unwrap_or_default()), None),
            _ => (service, None),
        }
    }

    /// A request for a swapped service, over the laptop's HTTP/2 connection (`roll preview swap`):
    /// as the container would get it (its gate passed, roll's own headers and cookies taken
    /// out). A WebSocket isn't carried.
    async fn to_laptop(&self, mut laptop: crate::ports::Laptop, mut req: Request, feedback: bool) -> Response {
        if is_upgrade(req.headers()) {
            return (StatusCode::NOT_IMPLEMENTED, "this service is swapped for a laptop's process, which takes no WebSocket from the preview").into_response();
        }
        let host = req.headers().get(header::HOST).cloned();
        let authority = host.as_ref().and_then(|h| h.to_str().ok()).filter(|h| h.parse::<axum::http::uri::Authority>().is_ok()).unwrap_or("preview").to_string();
        let pq = req.uri().path_and_query().map(|p| p.as_str().to_string()).unwrap_or_else(|| "/".into());
        let Ok(uri) = format!("http://{authority}{pq}").parse::<Uri>() else {
            return (StatusCode::BAD_REQUEST, "bad request").into_response();
        };
        *req.uri_mut() = uri;
        *req.version_mut() = axum::http::Version::HTTP_2;
        strip_hop_by_hop(req.headers_mut(), false);
        req.headers_mut().remove(header::HOST);
        only_ours_for_the_app(req.headers_mut());
        if let Some(h) = host {
            req.headers_mut().insert(HeaderName::from_static("x-forwarded-host"), h);
        }
        req.headers_mut().insert(HeaderName::from_static("x-forwarded-proto"), HeaderValue::from_str(&self.cfg.scheme).unwrap_or(HeaderValue::from_static("http")));
        if feedback {
            req.headers_mut().insert(header::ACCEPT_ENCODING, HeaderValue::from_static("identity"));
        }
        if laptop.ready().await.is_err() {
            return (StatusCode::BAD_GATEWAY, "the laptop standing in for this service went").into_response();
        }
        match laptop.send_request(req).await {
            Ok(r) => {
                let mut r = r.map(Body::new);
                strip_hop_by_hop(r.headers_mut(), false);
                strip_roll_headers(r.headers_mut());
                if feedback { add_feedback(r) } else { r }
            }
            Err(e) => (StatusCode::BAD_GATEWAY, format!("the laptop standing in for this service didn't answer: {e}")).into_response(),
        }
    }

    #[cfg(test)]
    pub(crate) fn pretend_running(&self, preview: &str, service: &str, addr: SocketAddr) {
        let live = self.live(preview, service);
        *live.started.lock() = Some(Instant::now());
        live.phase.send_replace(Phase::Running { addr });
    }
}

/// A request [`Runtime::gate`] let in as someone who came through roll: link access's cookie, or
/// a live session of a team-access preview (a person signed in to roll). Not a share link, the CI
/// bypass or a public preview: those get no feedback button.
#[derive(Clone, Copy)]
struct ThroughRoll;

/// A request [`Runtime::gate`] let in by a live session of a person signed in to roll who may
/// open the project's previews (team access, asked again every `visitor_recheck`): the visitor
/// a page of roll's shows the way to the preview's sheet, where its logs are, and the only one
/// whose session replay may be kept without a note (their user id).
#[derive(Clone)]
struct SignedIn(String);

/// Whose a request is, for a note they may leave: the hash of a random id of this visit, which
/// roll's proxy gives a visitor with the feedback button in a cookie of the preview's own host
/// ([`own_cookie`]: HttpOnly, for the browser's session, never sent on to the app). Nothing of
/// the person: not their address, their browser or their sign-in. Kept only in memory, with
/// their lines of the request log.
#[derive(Clone, Debug, PartialEq, Eq)]
struct OwnVisit(String);

/// The cookie a visit's id is in, on a preview's hosts.
fn own_cookie(preview: &str) -> String {
    format!("roll_own_{preview}")
}

impl OwnVisit {
    /// The visit a request's cookie names (taken off the request), if it's one roll's proxy
    /// could have given: a sibling preview's host can set junk under the name on the parent
    /// domain, and the browser sends both.
    fn of(name: &str, req: &mut Request) -> Option<OwnVisit> {
        take_cookies(req, name).into_iter().find(|v| v.len() == 24 && v.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())).map(|v| OwnVisit(crate::store::bypass_hash(&v)))
    }

    /// A new visit: its id for the cookie, and what's kept of it.
    fn new() -> (String, OwnVisit) {
        let id = crate::store::new_token();
        let kept = OwnVisit(crate::store::bypass_hash(&id));
        (id, kept)
    }
}

/// How the gate let a visitor's browser in on a host: what [`Runtime::hand_on`] hands to the
/// preview's other hosts (the link's token, a share link's, a signed-in person's session).
enum Came {
    Link(String),
    Share(String),
    Session(String),
}

impl Came {
    /// What a host's cookie says once the visitor's access was handed on from it: this way in and
    /// these services, by a hash (never the token), so a new link, session or service hands on
    /// again.
    fn mark(&self, own: &[(String, String)]) -> String {
        let (kind, token) = match self {
            Came::Link(t) => ("link", t),
            Came::Share(t) => ("share", t),
            Came::Session(t) => ("session", t),
        };
        let services: Vec<&str> = own.iter().filter(|(name, _)| !name.contains('@')).map(|(_, origin)| origin.as_str()).collect();
        crate::store::bypass_hash(&format!("pass\0{kind}\0{token}\0{}", services.join(" ")))[..16].to_string()
    }
}

/// The query parameters that let a visitor in (a link's token, a share link's): roll's own, taken
/// off a URL before the app sees it.
const GRANTS: [&str; 2] = ["roll_access", "roll_share"];

/// How long a host remembers it handed a visitor's access on ([`pass_cookie`]), in seconds: a
/// signed-in session's life, after which a page load goes round once more.
const PASS_REMEMBERED_S: i64 = crate::visit::SESSION_S;

/// The most hosts a visitor's access is handed on to (a browser follows about 20 redirects).
const PASS_HOSTS: usize = 8;

/// The preview's services a visitor in at `from` is handed on to, in order (never an earlier
/// push's host: its visitor gets in there by its own link).
fn others<'a>(own: &'a [(String, String)], from: &'a str) -> impl Iterator<Item = &'a (String, String)> {
    own.iter().filter(move |(name, _)| !name.contains('@') && name != from).take(PASS_HOSTS)
}

/// The cookie that remembers a host handed its visitor's access on ([`Came::mark`]).
fn pass_cookie(preview: &str) -> String {
    format!("roll_pass_{preview}")
}

/// A redirect to `location` that nothing keeps, and that tells the next host nothing of this URL.
fn passed_on(location: &str) -> Option<Response> {
    let mut r = (StatusCode::FOUND, "").into_response();
    r.headers_mut().insert(header::LOCATION, HeaderValue::from_str(location).ok()?);
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r.headers_mut().insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    Some(r)
}

/// What a request from one of the preview's own pages reads when the gate turns it away.
const OWN_PAGE_TURNED_AWAY: &str = "This preview is private. From its own pages, call its services with the visitor's cookies: fetch(url, {credentials: \"include\"}). From its own services, send ROLL_PREVIEW_KEY in x-roll-preview-key.";

/// What a visitor's request from a page outside the preview gets.
const FROM_ELSEWHERE: &str = "a private preview takes a visitor's requests from its own pages only";

/// What a visitor's request for something that runs in its page gets when it names no page
/// (`Referer`), from another host: the preview's own page reads it in its console.
const FROM_NO_PAGE: &str = "This preview is private, and this request doesn't say which page asked. A script or stylesheet on another of the preview's hosts has to name its page: referrerpolicy=\"strict-origin\" on its tag, or a Referrer-Policy that sends the origin.";

/// The destinations (`Sec-Fetch-Dest`) whose answer runs in the page that asked, or styles it:
/// what another page gets out of an answer it can't read.
const RUNS_IN_ITS_PAGE: [&str; 9] = ["script", "style", "worker", "sharedworker", "serviceworker", "json", "audioworklet", "paintworklet", "xslt"];

/// A share link's visitor (its link live at this request).
#[derive(Clone)]
struct ShareVisit(crate::store::LiveShare);

/// Who gets the feedback button, and where their note goes.
enum Feedback {
    /// Someone who came in through roll: the note is posted in roll's dashboard, as them.
    Team(String),
    /// A share link's guest (the link takes notes): posted from the page, as `guest:<name>`.
    Guest(crate::store::LiveShare),
}

/// Where a preview's pages load the feedback button from (its own host, so `script-src 'self'`
/// allows it), and the tag that loads it.
pub const FEEDBACK_PATH: &str = "/__roll/feedback.js";
/// The feedback already left on a page (`?path=`), for the button to list.
pub const FEEDBACK_NOTES_PATH: &str = "/__roll/feedback.json";
/// Where a share link's guest posts a note from the button.
pub const GUEST_NOTE_PATH: &str = "/__roll/notes";
/// The visitor's own requests through roll, kept for the note they're writing (the page's button).
pub const OWN_REQUESTS_PATH: &str = "/__roll/requests";
/// Where the button sends the picture a reviewer took of their own tab (`POST`, the image): kept
/// for their note, its token answered.
pub const SCREEN_PATH: &str = "/__roll/screen";
/// Where the button sends a reviewer's session replay with their note (`POST`, the recording's
/// JSON): kept for the note, its token answered. Nothing is ever read back from here: a page's
/// code would be the one reading it.
pub const RECORDING_PATH: &str = "/__roll/recording";
/// Where a team visitor's page sends its session replay when something went wrong on it
/// (`POST ?why=`, the recording's JSON), where the project keeps sessions. Nothing is read back.
pub const SESSION_PATH: &str = "/__roll/session";
/// Where the button sends a team reviewer's note before roll's window opens (`POST`, the draft's
/// JSON): kept sealed for that window, its token answered. `GET ?draft=` says only whether its
/// note was posted (`{posted}`), so the page knows when to let go of the text. Never the draft.
pub const DRAFT_PATH: &str = "/__roll/draft";
/// The toolbar's Main: the page on main's preview (`?path=`), as `{url}` (a team visitor's only).
pub const MAIN_PAGE_PATH: &str = "/__roll/main";
/// The toolbar's Review: the page's own review against main's (`?path=`), as JSON, and each
/// entry's picture (`REVIEW_PICTURE_PATH?page=&pic=after|before|diff`); a team visitor's only.
pub const REVIEW_PATH: &str = "/__roll/review.json";
pub const REVIEW_PICTURE_PATH: &str = "/__roll/review.png";
/// On an earlier push's link its preview no longer keeps: start it again ([`Engine::restart_push`]).
pub const START_PUSH_PATH: &str = "/__roll/start-push";
/// Where the team's tests send a snapshot (`POST ?name=`, a PNG, the project's bypass secret).
pub const SNAPSHOT_PATH: &str = "/__roll/snapshot";
/// Where a visitor's access is handed on to another of the preview's hosts ([`Runtime::pass`]).
pub const PASS_PATH: &str = "/__roll/pass";
pub(crate) const FEEDBACK_TAG: &[u8] = b"<script src=\"/__roll/feedback.js\" defer></script>";
/// Adds the feedback button's tag to a page as it streams: before the first `</body>` (matched
/// across chunk boundaries, in any case), or at the end of a page without one. Chunks pass on as
/// they come, so streamed rendering stays streamed and memory stays one chunk.
struct Tagger {
    /// The last bytes of what's been read, held back in case `</body>` starts in them.
    held: Vec<u8>,
    done: bool,
}

impl Tagger {
    const CLOSE: &'static [u8] = b"</body>";

    fn new() -> Tagger {
        Tagger { held: Vec::new(), done: false }
    }

    /// What to send on after `chunk`.
    fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        if self.done {
            return chunk.to_vec();
        }
        let mut buf = std::mem::take(&mut self.held);
        buf.extend_from_slice(chunk);
        if let Some(at) = buf.windows(Self::CLOSE.len()).position(|w| w.eq_ignore_ascii_case(Self::CLOSE)) {
            self.done = true;
            buf.splice(at..at, FEEDBACK_TAG.iter().copied());
            return buf;
        }
        let keep = (Self::CLOSE.len() - 1).min(buf.len());
        self.held = buf.split_off(buf.len() - keep);
        buf
    }

    /// What's left at the end of the page.
    fn finish(&mut self) -> Vec<u8> {
        let mut rest = std::mem::take(&mut self.held);
        if !self.done {
            self.done = true;
            rest.extend_from_slice(FEEDBACK_TAG);
        }
        rest
    }
}

/// An HTML page from the service with the feedback button added as it streams; anything
/// compressed or not HTML passes through as it came.
fn add_feedback(resp: Response) -> Response {
    let html = resp.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|t| t.trim_start().to_ascii_lowercase().starts_with("text/html"));
    let plain = resp.headers().get(header::CONTENT_ENCODING).and_then(|v| v.to_str().ok()).is_none_or(|e| e.eq_ignore_ascii_case("identity"));
    if resp.status() != StatusCode::OK || !html || !plain {
        return resp;
    }
    let (mut parts, body) = resp.into_parts();
    // This visitor's page now (a shared cache mustn't hand it to anyone else), and not the
    // service's bytes any more.
    parts.headers.remove(header::CONTENT_LENGTH);
    parts.headers.remove(header::ETAG);
    parts.headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-cache"));
    let stream = futures::stream::unfold((body.into_data_stream(), Tagger::new(), false), |(mut s, mut t, ended)| async move {
        if ended {
            return None;
        }
        match s.next().await {
            Some(Ok(c)) => Some((Ok::<_, axum::Error>(Bytes::from(t.push(&c))), (s, t, false))),
            Some(Err(e)) => Some((Err(e), (s, t, true))),
            None => Some((Ok(Bytes::from(t.finish())), (s, t, true))),
        }
    });
    Response::from_parts(parts, Body::from_stream(stream))
}

/// The feedback button's script, sending notes to `target` (the preview in roll's dashboard).
/// The toolbar's cookie, `roll_flags_<preview>` (one preview's, never another's): a reviewer's own
/// flags (`name:value|…`). The script sets it, so it isn't `HttpOnly`; on HTTPS it's `__Host-`.
const FLAGS_COOKIE: &str = "roll_flags";
/// The header the services get them in (`name=value,…`).
const FLAGS_HEADER: HeaderName = HeaderName::from_static("x-roll-flags");

/// A request's `x-roll-*` headers as a preview's service gets them: none but the reviewer's flags
/// ([`FLAGS_HEADER`], which [`serve`] set from the toolbar's cookie, dropping a visitor's own). Not
/// a cluster hop's signature (another node's forward, `x-roll-code-*`: replayed to the API host
/// within its minute it reaches every `/internal` route), the project's bypass secret, CI's token,
/// the preview's own key, nor anything else a visitor sent by roll's names.
fn only_ours_for_the_app(h: &mut axum::http::HeaderMap) {
    let flags = h.remove(FLAGS_HEADER);
    strip_roll_headers(h);
    if let Some(flags) = flags {
        h.insert(FLAGS_HEADER, flags);
    }
}

/// `record`: where a recording can be kept sealed, the days this visitor's sessions are kept
/// (0: none are; only a note takes a recording), or `None`: nothing is recorded. `canvas`: the
/// project records canvases (`replay_canvas`).
#[allow(clippy::too_many_arguments)]
fn feedback_script(target: &str, guest: bool, own_screen: bool, record: Option<u32>, canvas: bool, draft: bool, flags: &[crate::settings::FlagRule], flags_cookie: &str) -> Response {
    // The recorder (a function, `recorder.js`) only where a recording can be kept sealed.
    let recorder = if record.is_some() { format!("({}\n)", include_str!("recorder.js")) } else { "null".to_string() };
    let js = include_str!("feedback.js")
        .replace("__ROLL_RECORDER__", &recorder)
        .replace("__ROLL_CANVAS__", if canvas { "true" } else { "false" })
        .replace("__ROLL_TARGET__", &serde_json::to_string(target).unwrap_or_else(|_| "\"\"".into()))
        .replace("__ROLL_GUEST__", if guest { "true" } else { "false" })
        .replace("__ROLL_SCREEN__", if own_screen { "true" } else { "false" })
        .replace("__ROLL_OWN__", "true")
        // Kept sessions' days, where this visitor's are kept (a team visitor's, the rule on): the
        // page says so on its toolbar and sends a session when something goes wrong on it.
        .replace("__ROLL_SESSIONS__", &record.filter(|_| !guest).unwrap_or(0).to_string())
        // A note waits on this host for roll's window, only where it can be kept sealed.
        .replace("__ROLL_DRAFT__", if draft && !guest { "true" } else { "false" })
        .replace("__ROLL_MAIN__", if guest { "false" } else { "true" })
        .replace("__ROLL_FLAGS__", &serde_json::to_string(flags).unwrap_or_else(|_| "[]".into()))
        .replace("__ROLL_FLAGS_COOKIE__", &serde_json::to_string(flags_cookie).unwrap_or_else(|_| "\"roll_flags\"".into()));
    ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8"), (header::CACHE_CONTROL, "private, max-age=300")], js).into_response()
}

/// The biggest screenshot kept (a 1280×800 PNG of an ordinary page is 10–200 KiB).
pub const SCREENSHOT_MAX: usize = 2 << 20;
/// A screenshot run's report lines (speed, checks and words of the first page; then the other
/// pages'), each at most this, and everything it writes: every PNG it can take, in base64, and
/// those lines.
const SHOT_REPORT_MAX: usize = 4 << 20;
/// An agent's run (`…/try`), at most.
const TRY_FOR: Duration = Duration::from_secs(60);

/// What a run said (its PNG's base64 on the first line, then `{status, step_failed, text,
/// errors}`), bounded: the page is the preview's code, so only a PNG within the cap, a status, one
/// printable line for the step, its text (line breaks kept, cut) and 20 printable lines of errors.
fn tried(out: &str) -> crate::ports::Tried {
    use base64::Engine as _;
    let (b64, said) = out.split_once('\n').unwrap_or((out, ""));
    let png = base64::engine::general_purpose::STANDARD.decode(b64.trim()).ok().filter(|p| p.starts_with(b"\x89PNG") && p.len() <= SCREENSHOT_MAX);
    let said: serde_json::Value = serde_json::from_str(said.trim()).unwrap_or_default();
    let line = |s: &str, n: usize| s.chars().filter(|c| !c.is_control()).take(n).collect::<String>();
    crate::ports::Tried {
        png,
        status: said["status"].as_u64().unwrap_or(0).min(999) as u16,
        step_failed: said["step_failed"].as_str().map(|s| line(s, 200)),
        text: said["text"].as_str().unwrap_or("").chars().filter(|c| !c.is_control() || *c == '\n').take(40_000).collect(),
        errors: said["errors"].as_array().into_iter().flatten().filter_map(|e| e.as_str().map(|e| line(e, 300))).take(20).collect(),
        login: said["login"].as_str().map(|s| line(s, 200)),
    }
}
/// The line of what a run's pages served (`$OUT.bodies.json`: 8 MiB as base64, and JSON).
const BODIES_LINE_MAX: usize = 12 << 20;

/// What a run's pages served (`[{path, b64}]`), bounded again: at most 40 bodies and 8 MiB, each
/// under a path. The pages are the preview's code: nothing of it is kept, only looked in.
fn served_bodies(line: Option<&str>) -> Vec<(String, Vec<u8>)> {
    use base64::Engine as _;
    #[derive(serde::Deserialize)]
    struct Served {
        path: String,
        b64: String,
    }
    let Some(line) = line.filter(|l| l.len() <= BODIES_LINE_MAX) else { return Vec::new() };
    let all: Vec<Served> = serde_json::from_str(line.trim()).unwrap_or_default();
    let mut total = 0;
    let mut out = Vec::new();
    for s in all.into_iter().take(40) {
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(s.b64) else { continue };
        total += bytes.len();
        if total > 8 << 20 {
            break;
        }
        if s.path.starts_with('/') {
            out.push((s.path.chars().filter(|c| !c.is_control() && *c != '`').take(200).collect(), bytes));
        }
    }
    out
}
/// A story's PNG, at most (one clipped to what it renders).
const STORY_MAX: usize = 256 << 10;
/// A stories run's output: its report, and its PNGs as base64.
const STORIES_OUTPUT_MAX: usize = crate::settings::MAX_STORIES * (STORY_MAX * 4 / 3 + 8000) + (64 << 10);
/// A stories run, at most (its own 100 s, and the browser's start).
const STORIES_FOR: Duration = Duration::from_secs(150);

/// `docker run` for a browser run in container `name`'s network (its page at
/// `127.0.0.1:<port>`), locked down: the page is the preview's code.
fn shot_args(shot: &str, name: &str, port: u16) -> Vec<String> {
    let mut args: Vec<String> = vec!["run".into(), "--rm".into(), "-i".into(), "--name".into(), shot.to_string(), "--network".into(), format!("container:{name}")];
    // Cleaned up with the runtime's own containers after a crash.
    args.extend(["--label".into(), format!("{}=preview", code_preview::docker::LABEL)]);
    if let Some(l) = code_preview::docker::home_label() {
        args.extend(["--label".into(), l]);
    }
    // No capabilities, no new privileges, nothing written but /tmp.
    args.extend(["--cap-drop".into(), "ALL".into(), "--security-opt".into(), "no-new-privileges".into(), "--read-only".into(), "--tmpfs".into(), "/tmp:rw,size=256m".into()]);
    args.extend(code_preview::docker::limits(1024, 1.0));
    args.extend(["--env".into(), format!("URL=http://127.0.0.1:{port}/"), "--env".into(), "OUT=/tmp/s.png".into(), "--env".into(), "HOME=/tmp".into()]);
    args.extend(["--env".into(), format!("ROLL_SHOT_JS={SHOT_JS}")]);
    args
}

/// What a stories run said (`[{id, errors}]`), and its PNGs a line each, in that order: each
/// story once, by an id roll accepts, with a PNG of at most [`STORY_MAX`] bytes, at most
/// [`crate::settings::MAX_STORIES`]. The run is the preview's code: nothing else is taken.
fn story_shots<'a>(said: &str, pngs: impl Iterator<Item = &'a str>) -> (Vec<crate::ports::PageShot>, crate::Skipped) {
    use base64::Engine as _;
    #[derive(serde::Deserialize)]
    struct Said {
        id: String,
        #[serde(default)]
        errors: u32,
        #[serde(default)]
        a11y: Option<serde_json::Value>,
        #[serde(default)]
        play: Option<crate::Play>,
        #[serde(default)]
        play_error: Option<String>,
        #[serde(default)]
        play_step: Option<String>,
    }
    #[derive(Default, serde::Deserialize)]
    struct Run {
        #[serde(default)]
        stories: Vec<Said>,
        #[serde(default)]
        left: u32,
        #[serde(default)]
        first_left: Vec<String>,
        #[serde(default)]
        touched_left: u32,
        #[serde(default)]
        touched_total: u32,
        #[serde(default)]
        touched_taken: u32,
        #[serde(default)]
        by_files: bool,
    }
    let run: Run = serde_json::from_str(said.trim()).unwrap_or_default();
    // What it didn't take, as it said (its ids checked: the index is the preview's code's).
    // Ordered by files alone matters only for what it left.
    let skipped = crate::Skipped {
        pages: Vec::new(),
        stories: run.left.min(100_000),
        first_stories: run.first_left.into_iter().filter(|id| crate::settings::story_id_ok(id)).take(10).collect(),
        touched_stories: run.touched_left.min(run.left).min(100_000),
        touched_total: run.touched_total.min(100_000),
        touched_taken: run.touched_taken.min(run.touched_total).min(100_000),
        by_files: run.by_files && run.left > 0,
    };
    let said = run.stories;
    let mut out: Vec<crate::ports::PageShot> = Vec::new();
    for (s, b64) in said.into_iter().zip(pngs).take(crate::settings::MAX_STORIES) {
        let path = format!("story:{}", s.id);
        let Ok(png) = base64::engine::general_purpose::STANDARD.decode(b64.trim()) else { continue };
        if !crate::settings::story_id_ok(&s.id) || !png.starts_with(b"\x89PNG") || png.len() > STORY_MAX || out.iter().any(|p| p.path == path) {
            continue;
        }
        // Read as a page's is (the same bounds): compared with main's same story like a page's.
        // What it threw: one printable line, only beside a failed one (the preview's code's words).
        let play_error = s.play_error.filter(|_| s.play == Some(crate::Play::Failed)).map(|t| t.chars().filter(|c| !c.is_control()).take(300).collect::<String>()).filter(|t| !t.trim().is_empty());
        let play_step = play_step_of(s.play_step, s.play);
        let report = crate::PageReport { a11y: s.a11y.and_then(|a| crate::PageA11y::parse(&serde_json::json!({ "a11y": a }).to_string())), play: s.play, play_error, play_step, ..Default::default() };
        out.push(crate::ports::PageShot { path, png, errors: s.errors.min(10_000), report });
    }
    (out, skipped)
}
/// A failed interaction test's step as the run said it (`expect.toBeVisible`): names and dots
/// only, 120 characters at most, and only beside a failed test (the preview's code's words).
fn play_step_of(step: Option<String>, play: Option<crate::Play>) -> Option<String> {
    step.filter(|_| play == Some(crate::Play::Failed))
        .map(|t| t.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '$')).take(120).collect::<String>())
        .filter(|t| !t.is_empty())
}

/// Shards' stories back in the touched-first order they were dealt from (one each in turn: the
/// i-th of every shard, then the next), and what they left together. `failed` shards' share of
/// the stories the change touched (what the others neither took nor left) counts as untaken, so
/// the visual review holds on it as on the ones left out.
fn merge_story_shards(shards: Vec<(Vec<crate::ports::PageShot>, crate::Skipped)>, failed: usize) -> (Vec<crate::ports::PageShot>, crate::Skipped) {
    let mut skipped = crate::Skipped::default();
    let (mut touched, mut accounted) = (0u32, 0u32);
    let mut firsts: Vec<std::vec::IntoIter<String>> = Vec::new();
    let mut lists: Vec<std::vec::IntoIter<crate::ports::PageShot>> = Vec::new();
    for (shots, left) in shards {
        touched = touched.max(left.touched_total);
        accounted += left.touched_taken + left.touched_stories;
        skipped.stories += left.stories;
        skipped.touched_stories += left.touched_stories;
        skipped.by_files |= left.by_files;
        firsts.push(left.first_stories.into_iter());
        lists.push(shots.into_iter());
    }
    let mut shots = Vec::new();
    while lists.iter().any(|l| !l.as_slice().is_empty()) {
        shots.extend(lists.iter_mut().filter_map(Iterator::next));
    }
    while skipped.first_stories.len() < 10 && firsts.iter().any(|l| !l.as_slice().is_empty()) {
        skipped.first_stories.extend(firsts.iter_mut().filter_map(Iterator::next));
    }
    skipped.first_stories.truncate(10);
    if failed > 0 {
        let missing = touched.saturating_sub(accounted);
        skipped.touched_stories += missing;
        skipped.stories += missing;
    }
    (shots, skipped)
}

/// How many of a change's first stories the other browsers take (`story:<id>@<browser>`).
pub const STORIES_IN_BROWSERS: usize = 5;

/// How long one run shrinking a recording's photos may take: Chromium's start, then each photo.
fn shrink_for(photos: usize) -> Duration {
    Duration::from_secs(20 + 15 * photos as u64)
}

/// The reasons `shrink.js` gives that roll repeats (what the sandbox writes is the page's picture's
/// doing: anything else is said as the last, which is no verdict on the photo: asked again later).
const SHRINK_WHYS: [&str; 3] = ["it doesn't decode", "still past 1 MiB", SHRINK_BROKE];
pub(crate) const SHRINK_BROKE: &str = "it couldn't be drawn";

/// A replay's photos past 1 MiB (docs/previews.md, "Its pictures and fonts, from roll"), shrunk in
/// `image` (roll's browsers image, [`BROWSERS_IMAGE`]) by Chromium, which decodes pages' pictures
/// for a living, so rolld's process never decodes one: one container for them all, with no
/// network (`--network none`), no capabilities, read-only but a small /tmp, 1 GiB and one CPU,
/// within [`shrink_for`]; the photos go in on its stdin and come back a line each, read up to
/// their caps. Each one's WebP (within [`crate::recording::assets::PICTURE_MAX`], checked again by
/// whoever keeps it), or why not, in order.
pub async fn shrink_in(image: &str, photos: &[crate::recording::assets::Shrink]) -> anyhow::Result<Vec<Result<Vec<u8>, String>>> {
    use base64::Engine as _;
    use crate::recording::assets::PICTURE_MAX;
    let run = format!("roll-previews-shrink-{}", hex::encode(roll_crypto::random_array::<6>()));
    let mut args: Vec<String> = vec!["run".into(), "--rm".into(), "-i".into(), "--name".into(), run.clone(), "--network".into(), "none".into()];
    args.extend(["--label".into(), format!("{}=preview", code_preview::docker::LABEL)]);
    if let Some(l) = code_preview::docker::home_label() {
        args.extend(["--label".into(), l]);
    }
    args.extend(["--cap-drop".into(), "ALL".into(), "--security-opt".into(), "no-new-privileges".into(), "--read-only".into(), "--tmpfs".into(), "/tmp:rw,size=256m".into()]);
    args.extend(code_preview::docker::limits(1024, 1.0));
    args.extend(["--env".into(), "HOME=/tmp".into(), "--env".into(), format!("ROLL_SHRINK_JS={SHRINK_JS}"), image.into(), "sh".into(), "-c".into(), r#"node -e "$ROLL_SHRINK_JS""#.into()]);
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut input = String::new();
    for p in photos {
        let line = serde_json::json!({ "d": base64::engine::general_purpose::STANDARD.encode(&p.bytes), "type": p.kind, "scale": p.scale, "side": p.side, "max": PICTURE_MAX });
        input.push_str(&line.to_string());
        input.push('\n');
    }
    let within = shrink_for(photos.len());
    let max = photos.len() * (PICTURE_MAX * 4 / 3 + 256) + 4096;
    let out = match tokio::time::timeout(within, docker_with_input(&argv, input, max)).await {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => {
            code_preview::docker::remove(&run).await;
            return Err(e);
        }
        Err(_) => {
            code_preview::docker::remove(&run).await;
            anyhow::bail!("shrinking took over {} s", within.as_secs());
        }
    };
    #[derive(serde::Deserialize)]
    struct Line {
        #[serde(default)]
        webp: Option<String>,
        #[serde(default)]
        why: Option<String>,
    }
    let mut lines = out.lines().map(|l| serde_json::from_str::<Line>(l).ok());
    Ok(photos
        .iter()
        .map(|_| match lines.next().flatten() {
            Some(Line { webp: Some(b), .. }) => base64::engine::general_purpose::STANDARD.decode(b.trim()).ok().filter(|b| b.len() <= PICTURE_MAX).ok_or_else(|| SHRINK_WHYS[2].to_string()),
            Some(Line { why: Some(w), .. }) => Err(SHRINK_WHYS.iter().find(|k| **k == w).unwrap_or(&SHRINK_WHYS[2]).to_string()),
            _ => Err(SHRINK_WHYS[2].to_string()),
        })
        .collect())
}

#[async_trait::async_trait]
impl crate::ports::Shrinker for Runtime {
    /// Only where previews run in Docker, in [`BROWSERS_IMAGE`] (built once a node, as the other
    /// browsers' screenshots build it).
    async fn shrink(&self, photos: Vec<crate::recording::assets::Shrink>) -> anyhow::Result<Vec<Result<Vec<u8>, String>>> {
        anyhow::ensure!(self.iso.name() == "docker", "photos are shrunk only where previews run in Docker");
        self.browsers_image().await?;
        shrink_in(BROWSERS_IMAGE, &photos).await
    }
}

/// A container of the other browsers' image in service `name`'s network, locked down (no
/// capabilities, read-only but its /tmp, 1 GiB and one CPU), its URL the service's.
fn browsers_args(run: &str, name: &str, port: u16) -> Vec<String> {
    let mut args: Vec<String> = vec!["run".into(), "--rm".into(), "-i".into(), "--name".into(), run.to_string(), "--network".into(), format!("container:{name}")];
    args.extend(["--label".into(), format!("{}=preview", code_preview::docker::LABEL)]);
    if let Some(l) = code_preview::docker::home_label() {
        args.extend(["--label".into(), l]);
    }
    args.extend(["--cap-drop".into(), "ALL".into(), "--security-opt".into(), "no-new-privileges".into(), "--read-only".into(), "--tmpfs".into(), "/tmp:rw,size=512m".into()]);
    args.extend(code_preview::docker::limits(1024, 1.0));
    args.extend(["--env".into(), format!("URL=http://127.0.0.1:{port}/"), "--env".into(), "HOME=/tmp".into()]);
    args
}

/// What the stories in the other browsers said (a line each: `{story, browser, errors, png}`):
/// only a story and a browser asked for, once each, with a PNG within a story's cap. The lines
/// are the preview's code's.
fn browser_story_shots(out: &str, ids: &[&String], browsers: &[&String]) -> Vec<crate::ports::PageShot> {
    use base64::Engine as _;
    #[derive(serde::Deserialize)]
    struct Line {
        story: String,
        browser: String,
        #[serde(default)]
        errors: u32,
        png: String,
        #[serde(default)]
        play: Option<crate::Play>,
        #[serde(default)]
        play_error: Option<String>,
        #[serde(default)]
        play_step: Option<String>,
    }
    let mut shots: Vec<crate::ports::PageShot> = Vec::new();
    for l in out.lines().filter_map(|l| serde_json::from_str::<Line>(l).ok()) {
        let path = format!("story:{}@{}", l.story, l.browser);
        if !ids.iter().any(|i| **i == l.story) || !browsers.iter().any(|b| **b == l.browser) || shots.iter().any(|p| p.path == path) {
            continue;
        }
        let Ok(png) = base64::engine::general_purpose::STANDARD.decode(l.png.trim()) else { continue };
        if png.starts_with(b"\x89PNG") && png.len() <= STORY_MAX {
            // Its interaction test in that browser, as Chromium's run reads its own (one line).
            let play_error = l.play_error.filter(|_| l.play == Some(crate::Play::Failed)).map(|t| t.chars().filter(|c| !c.is_control()).take(300).collect::<String>()).filter(|t| !t.trim().is_empty());
            let play_step = play_step_of(l.play_step, l.play);
            let report = crate::PageReport { play: l.play, play_error, play_step, ..Default::default() };
            shots.push(crate::ports::PageShot { path, png, errors: l.errors.min(10_000), report });
        }
    }
    shots
}

const SHOT_OUTPUT_MAX: usize = BODIES_LINE_MAX + (crate::flows::RUN_PAGES + 2) * SCREENSHOT_MAX * 4 / 3 + 2 * SHOT_REPORT_MAX + crate::flows::RUN_PAGES * PAGE_SAID_MAX + crate::store::CROPS_PER_RUN * crate::store::CROP_MAX * 4 / 3 + crate::coverage::LINE_MAX + crate::recording::FLOW_LINE_MAX + (64 << 10);
/// What a run may say of one of its other pages (`pages.json`): its words (40,000 characters,
/// escaped), its checks and its step, with room to spare.
const PAGE_SAID_MAX: usize = 320 << 10;

/// How long the line saying what a run's pages were may be: [`SHOT_REPORT_MAX`], or more for a
/// flows' run's every checkpoint, so a run at its budget is never read as having said nothing.
fn said_max(opts: &crate::ports::ShotOptions) -> usize {
    SHOT_REPORT_MAX.max(pages_budget(opts) * PAGE_SAID_MAX)
}

/// The header automation sends a project's bypass secret in (docs/previews.md, "Safety").
pub const BYPASS_HEADER: &str = "x-roll-preview-bypass";

/// The header CI sends its own OIDC token in, for a project's `bypass_issuers`. Not
/// `Authorization`: that one is the app's (a test signs in to it), and the gate takes its own
/// header off every request before the app sees it.
pub const OIDC_HEADER: &str = "x-roll-preview-oidc";

/// The header a preview's own services send its key in (`ROLL_PREVIEW_KEY`) to reach each other
/// through its gate (docs/previews.md, "Safety").
pub const KEY_HEADER: &str = "x-roll-preview-key";

/// A private preview's answer to a request without its link: where to get in, if roll knows.
/// `%xx` and `+` in a query value, as a browser's `URLSearchParams` writes them.
fn percent_decode(v: &str) -> String {
    let b = v.as_bytes();
    let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => match (b.get(i + 1).copied().and_then(hex), b.get(i + 2).copied().and_then(hex)) {
                (Some(h), Some(l)) => {
                    out.push(h * 16 + l);
                    i += 3;
                    continue;
                }
                _ => out.push(b'%'),
            },
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The value of cookie `name` on `req`.
fn cookie_value<'a>(req: &'a Request, name: &str) -> Option<&'a str> {
    req.headers().get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(';')).filter_map(|kv| kv.trim().split_once('=')).find(|(k, _)| *k == name).map(|(_, v)| v)
}

/// Every cookie `name` taken off `req` (a browser sends one per domain and path that set it):
/// their values, and the rest of the cookies kept.
fn take_cookies(req: &mut Request, name: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut kept = Vec::new();
    for v in req.headers().get_all(header::COOKIE).iter().filter_map(|v| v.to_str().ok()) {
        for c in v.split(';').map(str::trim).filter(|c| !c.is_empty()) {
            match c.split_once('=') {
                Some((k, v)) if k == name => found.push(v.to_string()),
                _ => kept.push(c.to_string()),
            }
        }
    }
    if found.is_empty() {
        return found;
    }
    req.headers_mut().remove(header::COOKIE);
    if !kept.is_empty()
        && let Ok(v) = HeaderValue::from_str(&kept.join("; "))
    {
        req.headers_mut().insert(header::COOKIE, v);
    }
    found
}

/// A page load: a browser says so (`Sec-Fetch-Dest: document`, so not a fetch, a fragment or an
/// iframe); without that header, one that asks for HTML.
fn is_page_load(req: &Request) -> bool {
    let header_of = |h: &str| req.headers().get(h).and_then(|v| v.to_str().ok()).map(str::to_ascii_lowercase);
    match header_of("sec-fetch-dest") {
        Some(dest) => dest == "document",
        None => header_of("accept").is_some_and(|a| a.contains("text/html")),
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// An upload from a page with no visit of its own ([`OwnVisit`]): roll counts what a page sends
/// per visit, and a page of the preview's that has the button has one.
fn no_visit() -> Response {
    (StatusCode::FORBIDDEN, "sent from a page of the preview's own: load the page again").into_response()
}

/// Whether what someone came in by (a share link, a webhook URL, the bypass secret) still works
/// couldn't be read, its maker's rights included: nobody gets in and nothing ends.
fn unasked(preview: &str, e: &anyhow::Error) -> Response {
    tracing::warn!(preview = %preview, error = %format!("{e:#}"), "previews: whether a way into a preview still works couldn't be read");
    (StatusCode::SERVICE_UNAVAILABLE, [(header::CACHE_CONTROL, "no-store"), (header::RETRY_AFTER, "5")], "try again").into_response()
}

/// A way in asked by something other than a browser's own navigation ([`Runtime::top_navigation`]):
/// nothing set, nobody signed in.
fn not_a_navigation() -> Response {
    roll_page(StatusCode::FORBIDDEN, "Open it from its link", "<p>roll lets you in to a preview only when your browser opens its link as a page.</p>")
}

fn private_page(through: Option<&str>) -> Response {
    let action = match through {
        Some(u) => format!("<p><a href=\"{}\">Open it through roll</a>: sign in, and you're sent on with its link.</p>", escape(u)),
        None => "<p>Open it from its link in roll.</p>".into(),
    };
    roll_page(StatusCode::UNAUTHORIZED, "This preview is private", &action)
}

/// The Horizon mark: `@roll/brand`'s export (`packages/brand/assets/horizon-dark.svg`, which
/// builds don't copy) drawn in the text's colour, as roll apps' pages have it.
const HORIZON: &str = include_str!("horizon.svg");

/// roll's own answer on a preview's host: the mark, a title and a line (`body` is HTML), dark
/// first.
fn roll_page(status: StatusCode, title: &str, body: &str) -> Response {
    roll_page_shown(status, title, body, None)
}

/// [`roll_page`] that loads again every `every` seconds (and says so in `Retry-After`).
fn roll_page_every(status: StatusCode, title: &str, body: &str, every: u32) -> Response {
    roll_page_shown(status, title, body, Some(every))
}

fn roll_page_shown(status: StatusCode, title: &str, body: &str, every: Option<u32>) -> Response {
    let refresh = every.map_or(String::new(), |s| format!("<meta http-equiv=\"refresh\" content=\"{s}\">"));
    // A busy service's dot breathes once a refresh, and is still when motion is reduced.
    let html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\">{refresh}<title>{title} · roll</title><style>\
         :root{{color-scheme:dark light;--bg:#000;--fg:#ededed;--muted:#8f8f8f;--line:#262626;--accent:#4c8dff}}\
         @media (prefers-color-scheme:light){{:root{{--bg:#fff;--fg:#111;--muted:#666;--line:#eaeaea;--accent:#2065df}}}}\
         body{{margin:0;min-height:100vh;display:grid;place-items:center;background:var(--bg);color:var(--fg);\
         font:14px/1.5 ui-sans-serif,system-ui,sans-serif}}main{{max-width:520px;padding:24px}}svg{{display:block;width:28px;height:28px;margin:0 0 16px}}\
         h1{{font-size:20px;font-weight:600;letter-spacing:-0.04em;margin:0 0 8px}}p{{color:var(--muted);margin:0}}p+p{{margin-top:8px}}\
         code{{font:12px ui-monospace,monospace;color:var(--fg)}}a{{color:var(--accent)}}\
         ul{{list-style:none;padding:0;margin:16px 0 0;font:12px/1.6 ui-monospace,monospace;color:var(--muted)}}\
         li{{display:flex;justify-content:space-between;gap:16px;padding:6px 0;border-top:1px solid var(--line)}}\
         .busy span::before{{content:\"\";display:inline-block;width:6px;height:6px;margin-right:8px;border-radius:50%;background:var(--accent);vertical-align:middle;animation:b 2s ease-in-out infinite}}\
         @keyframes b{{50%{{opacity:.35}}}}@media (prefers-reduced-motion:reduce){{.busy span::before{{animation:none}}}}\
         </style></head><body><main>{HORIZON}<h1>{title}</h1>{body}</main></body></html>"
    );
    let mut r = (status, [(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-store")], html).into_response();
    if let Some(v) = every.and_then(|s| HeaderValue::from_str(&s.to_string()).ok()) {
        r.headers_mut().insert(header::RETRY_AFTER, v);
    }
    r
}

/// Equal, in time that doesn't depend on where they differ.
pub(crate) fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// On Docker, a container reaches the host as `host.docker.internal`: rewrite loopback hosts
/// in URLs and `host:port` lists (`KAFKA_BOOTSTRAP_SERVERS`) too.
fn reach_local(v: &str, docker: bool) -> String {
    if !docker {
        return v.to_string();
    }
    // A bare host (`SMTP_HOST=127.0.0.1`).
    if ["127.0.0.1", "localhost", "0.0.0.0", "[::1]"].contains(&v) {
        return "host.docker.internal".into();
    }
    let mut out = v.to_string();
    for local in ["127.0.0.1", "localhost", "0.0.0.0", "[::1]"] {
        for (pre, post) in [("//", ":"), ("@", ":"), ("", ":")] {
            let needle = format!("{pre}{local}{post}");
            if pre.is_empty() {
                // A bare `host:port` (at the start, or after a comma).
                let parts: Vec<String> = out
                    .split(',')
                    .map(|p| match p.trim().strip_prefix(&format!("{local}:")) {
                        Some(rest) if rest.bytes().all(|b| b.is_ascii_digit()) && !rest.is_empty() => format!("host.docker.internal:{rest}"),
                        _ => p.to_string(),
                    })
                    .collect();
                out = parts.join(",");
            } else {
                out = out.replace(&needle, &format!("{pre}host.docker.internal{post}"));
            }
        }
    }
    out
}

enum Unavailable {
    NotFound,
    Starting,
    Failed(String),
}

/// A start that a stop, a newer deploy or a lost approval overtook: not the service failing.
fn superseded(e: &str) -> bool {
    e.starts_with("stopped while starting") || e.starts_with("the change moved on") || e.contains("isn't approved")
}

impl Unavailable {
    /// Stopped before it was up, by something other than the service.
    fn overtaken(&self) -> bool {
        match self {
            Unavailable::NotFound => true,
            Unavailable::Failed(e) => superseded(e),
            Unavailable::Starting => false,
        }
    }
}

/// How often the waking page looks again.
const WAKING_EVERY: u32 = 2;
/// How often the page of a preview waiting for approval looks again.
const APPROVAL_EVERY: u32 = 30;

/// A preview's host that names nothing (any more): one 404, whether it never was a preview's or
/// its preview was deleted, so it says neither.
fn no_preview() -> Response {
    let mut r = roll_page(StatusCode::NOT_FOUND, "No preview here", "<p>This address isn't a preview's, or its preview was deleted.</p>");
    r.headers_mut().insert(header::HeaderName::from_static("x-robots-tag"), header::HeaderValue::from_static("noindex"));
    r
}

/// A fork's preview (code from someone who can't push) before a writer approves its head: only to
/// a visitor its gate let in, and naming nobody.
fn awaiting_approval() -> Response {
    roll_page_every(
        StatusCode::SERVICE_UNAVAILABLE,
        "Waiting for approval",
        &format!("<p>This preview runs code from outside the repo, so it starts only once a writer of the repo approves it on the change.</p><p>This page looks again every {APPROVAL_EVERY} s.</p>"),
        APPROVAL_EVERY,
    )
}

/// The middle one of a service's last cold starts on this node.
fn usual_wake(wakes: &std::collections::VecDeque<Duration>) -> Option<Duration> {
    let mut v: Vec<Duration> = wakes.iter().copied().collect();
    v.sort();
    v.get(v.len() / 2).copied()
}

/// The step a failed push of `t` stopped at (the first it didn't finish), in a visitor's words.
fn failed_step(t: &crate::Timeline) -> Option<&'static str> {
    const STEPS: [(&str, &str); 4] = [("data", "making its data branches"), ("setup", "its setup (seed and release)"), ("deploy", "deploying its services (build and start)"), ("checks", "its health check")];
    STEPS.iter().find(|(step, _)| !t.steps.iter().any(|s| s.step == *step)).map(|(_, words)| *words)
}

/// Why a service's start failed, in roll's own words only: its error and output can carry the
/// code's secrets, so they stay in its logs.
fn start_failure(e: &str) -> &'static str {
    let first = e.lines().next().unwrap_or("");
    if first.starts_with("the service's command exited") {
        "its command exited while it started"
    } else if first.starts_with("didn't answer within") {
        "it didn't answer in time"
    } else {
        "starting its container"
    }
}

impl Runtime {
    /// A page for a preview that runs nothing now, whatever is asked: gone (or going), or waiting
    /// for a writer's approval. `None` when it may run.
    fn not_running(&self, preview: &str) -> Option<Response> {
        let Ok(row) = self.store.row(preview) else { return Some(no_preview()) };
        if row.desired == crate::Desired::Deleted || row.state == crate::State::Deleting {
            return Some(no_preview());
        }
        (row.state == crate::State::AwaitingApproval).then(awaiting_approval)
    }

    /// What a visitor the gate let in sees while `service` doesn't answer.
    fn unavailable(&self, preview: &str, service: &str, u: Unavailable, signed_in: bool) -> Response {
        if let Some(r) = self.not_running(preview) {
            return r;
        }
        match u {
            Unavailable::NotFound => no_preview(),
            Unavailable::Starting => self.waking_page(preview, service),
            Unavailable::Failed(e) => self.failed_page(preview, service, &e, signed_in),
        }
    }

    /// What a visit that would start `service` gets while the preview is asleep for its project's
    /// spent budget (`budget_action: "sleep"`): the page that says so, never a start. `None` when
    /// the service is up or starting already, the preview isn't held, or the visitor is signed in
    /// to roll and can write the project (their visit wakes it, and it stays awake).
    async fn budget_asleep(&self, preview: &str, service: &str, user: Option<String>) -> Option<Response> {
        let up = self.live.lock().get(&(preview.to_string(), service.to_string())).is_some_and(|l| !matches!(*l.phase.borrow(), Phase::Stopped | Phase::Failed(_)));
        if up {
            return None;
        }
        let signed_in = user.is_some();
        let (store, engine, id) = (self.store.clone(), self.engine().ok(), preview.to_string());
        let starts = tokio::task::spawn_blocking(move || crate::engine::budget::visit_starts(&store, &id, |project| matches!((&user, &engine), (Some(u), Some(e)) if e.may_write(u, project))));
        if starts.await.unwrap_or(true) {
            return None;
        }
        let mut body = String::from(
            "<p>The project's preview budget for this month is spent, so its previews sleep until the budget is raised or the month ends.</p>\
             <p>Someone who can write the project can wake this one from roll. Its owners and admins can raise the budget in the project's preview rules.</p>",
        );
        let sheet = match (&self.cfg.dashboard, self.store.row(preview)) {
            (Some(web), Ok(r)) if signed_in => Some(format!("{}/dashboard/projects/{}/previews?preview={preview}", web.trim_end_matches('/'), crate::visit::encode(&r.project_id))),
            _ => None,
        };
        if let Some(u) = sheet {
            body.push_str(&format!("<p><a href=\"{}\">Open it in roll</a>.</p>", escape(&u)));
        }
        Some(roll_page(StatusCode::SERVICE_UNAVAILABLE, "This preview is asleep", &body))
    }

    /// The waking page: the preview's services as they are on this node (the one asked for
    /// first, with how long it has been starting), and its usual time to wake once this node has
    /// timed one. It looks again every [`WAKING_EVERY`] seconds.
    fn waking_page(&self, preview: &str, service: &str) -> Response {
        let mut names: Vec<String> = self.store.services(preview).unwrap_or_default().into_iter().map(|s| s.name).filter(|n| n != service).collect();
        names.insert(0, service.to_string());
        let mut list = String::new();
        for name in &names {
            let live = self.live.lock().get(&(preview.to_string(), name.clone())).cloned();
            let phase = live.as_ref().map(|l| l.phase.borrow().clone());
            let starting = name == service || matches!(phase, Some(Phase::Starting));
            let word = match phase {
                _ if starting => match live.as_ref().and_then(|l| *l.waking.lock()) {
                    Some(at) => format!("starting · {} s", at.elapsed().as_secs()),
                    None => "starting".into(),
                },
                Some(Phase::Running { .. } | Phase::Frozen { .. }) => "up".into(),
                Some(Phase::Failed(_)) => "didn't start".into(),
                _ => "asleep".into(),
            };
            list.push_str(&format!("<li{}><code>{}</code><span>{word}</span></li>", if starting { " class=busy" } else { "" }, escape(name)));
        }
        let usual = self.live.lock().get(&(preview.to_string(), service.to_string())).cloned().and_then(|l| usual_wake(&l.wakes.lock()));
        let line = match usual {
            Some(d) => format!("<p>It usually wakes in about {} s. This page looks again every {WAKING_EVERY} s and opens it when it's up.</p>", d.as_secs().max(1)),
            None => format!("<p>This page looks again every {WAKING_EVERY} s and opens it when it's up.</p>"),
        };
        roll_page_every(StatusCode::SERVICE_UNAVAILABLE, "Waking the preview…", &format!("{line}<ul>{list}</ul>"), WAKING_EVERY)
    }

    /// The page of a service that didn't start: which, and at what step (its latest push's, when
    /// that failed before it was up), never its error or output. A person signed in to roll who
    /// may open the project's previews gets the way to its sheet, where its logs are.
    fn failed_page(&self, preview: &str, service: &str, e: &str, signed_in: bool) -> Response {
        let row = self.store.row(preview).ok();
        let stopped = row
            .as_ref()
            .filter(|r| r.state == crate::State::Failed)
            .and_then(|r| self.store.runtime_fact::<crate::Timeline>(preview, "timeline").ok().flatten().filter(|t| t.head == r.head))
            .and_then(|t| failed_step(&t));
        let mut body = format!("<p><code>{}</code> didn't start: {}.</p>", escape(service), start_failure(e));
        if let Some(step) = stopped {
            body.push_str(&format!("<p>Its latest push stopped at {step}.</p>"));
        }
        let sheet = match (&self.cfg.dashboard, &row) {
            (Some(web), Some(r)) if signed_in => Some(format!("{}/dashboard/projects/{}/previews?preview={preview}", web.trim_end_matches('/'), crate::visit::encode(&r.project_id))),
            _ => None,
        };
        body.push_str(&match sheet {
            Some(u) => format!("<p><a href=\"{}\">Open its logs in roll</a>.</p>", escape(&u)),
            None => "<p>Its team can read why in roll.</p>".into(),
        });
        roll_page(StatusCode::BAD_GATEWAY, "The preview didn't start", &body)
    }

    /// A running service's container and port, started if it sleeps: where a browser run joins
    /// its network (a screenshot, an agent's run; a flows' run on a copy, `web@flows`). `None`
    /// where no browser runs beside a service ([`code_preview::Can::browser`]: the engine reads
    /// the same answer first and says so) or for a service it doesn't run.
    async fn running_target(&self, preview: &str, service: &str) -> anyhow::Result<Option<(String, u16)>> {
        if self.iso.can().browser != Browser::Beside {
            return Ok(None);
        }
        let Some(host) = self.store.service_host(preview, service)? else { return Ok(None) };
        let me = self.me.upgrade().ok_or_else(|| anyhow::anyhow!("the preview runtime is stopping"))?;
        match me.ready(preview, service, self.cfg.wait).await {
            Ok(_) => {}
            Err(Unavailable::Failed(e)) => anyhow::bail!("the service didn't start: {e}"),
            Err(_) => anyhow::bail!("the service didn't start in time"),
        }
        let name = container_name(&host);
        // The service's own port, as its container says (`sh.roll.code.port`: with `egress: roll`
        // it's on a network of its own and publishes nothing), else the one the runtime published
        // (a container made before the label), never whatever else its image exposes.
        let said = code_preview::docker::docker(&["inspect", "-f", &format!("{{{{index .Config.Labels \"{}.port\"}}}} {{{{range $p, $_ := .HostConfig.PortBindings}}}}{{{{$p}}}} {{{{end}}}}", code_preview::docker::LABEL), &name]).await?;
        let port = said.split_whitespace().find_map(|p| p.split('/').next().and_then(|p| p.parse::<u16>().ok())).ok_or_else(|| anyhow::anyhow!("the service says no port"))?;
        Ok(Some((name, port)))
    }

    /// An agent's run (`…/try`) in container `name`'s network, locked down as a screenshot is: the
    /// page at `path`, `steps` taken, then what the browser saw ([`tried`]).
    pub async fn try_in(&self, name: &str, port: u16, path: &str, steps: &[crate::settings::Step], login: Option<&crate::ports::Login>) -> anyhow::Result<crate::ports::Tried> {
        if code_preview::docker::docker(&["image", "inspect", "--format", "{{.Id}}", &self.cfg.screenshot_image]).await.is_err() {
            code_preview::docker::docker(&["pull", "--quiet", &self.cfg.screenshot_image]).await?;
        }
        // Two may run at once for one preview: each a container of its own.
        let shot = format!("roll-previews-try-{}", crate::new_id().trim_start_matches("pv_"));
        let mut args = shot_args(&shot, name, port);
        // The steps (typed text among them) go on stdin, never a command line (`ps`, `docker
        // inspect`): written to a file in the container's own /tmp.
        // The sign-in first (`login_json`), then the run's own.
        let mut asked = login_json(login)?;
        asked.extend(serde_json::to_vec(&serde_json::json!({ "path": path, "steps": steps }))?);
        args.extend(["--env".into(), "TRY=1".into(), "--env".into(), "TRY_FILE=/tmp/try.json".into(), "--env".into(), "LOGIN_FILE=/tmp/login.json".into()]);
        args.extend([
            self.cfg.screenshot_image.clone(),
            "sh".into(),
            "-c".into(),
            format!("IFS= read -r L; printf '%s' \"$L\" > /tmp/login.json; L=; cat > /tmp/try.json; {} >/dev/null 2>&1; (base64 -w0 /tmp/s.png 2>/dev/null || true) && echo && (cat /tmp/s.png.try.json 2>/dev/null || true)", self.cfg.screenshot_command),
        ]);
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = match tokio::time::timeout(TRY_FOR, docker_with_input(&argv, asked, SCREENSHOT_MAX * 4 / 3 + SHOT_REPORT_MAX)).await {
            Ok(Ok(out)) => out,
            Ok(Err(e)) => {
                code_preview::docker::remove(&shot).await;
                return Err(e);
            }
            Err(_) => {
                code_preview::docker::remove(&shot).await;
                anyhow::bail!("the run took over {} s", TRY_FOR.as_secs());
            }
        };
        Ok(tried(&out))
    }
}

#[async_trait]
impl Apps for Runtime {
    async fn deploy(&self, t: &Target) -> anyhow::Result<Option<String>> {
        // Whatever runs serves an older revision (or older URLs): the next request starts the
        // new one.
        let live = self.live(&t.preview, &t.service);
        *live.sleep_after.lock() = t.sleep_after;
        // A worker that's stopped here starts again at the timer's next look, while one of its
        // preview's web services is awake (`tend_workers`); a new deploy starts its wait afresh.
        live.worker.store(t.spec.worker, std::sync::atomic::Ordering::Relaxed);
        *live.exits.lock() = (0, None);
        let running = !matches!(*live.phase.borrow(), Phase::Stopped);
        if running {
            self.stop(&t.preview, &t.service, &live, None).await;
        }
        Ok(None)
    }

    async fn wake(&self, preview: &str, service: &str) -> anyhow::Result<()> {
        let me = self.me.upgrade().ok_or_else(|| anyhow::anyhow!("the preview runtime is stopping"))?;
        match me.ready(preview, service, self.cfg.start_timeout).await {
            Ok(_) | Err(Unavailable::Starting) => Ok(()),
            Err(Unavailable::Failed(e)) => Err(anyhow::anyhow!(e)),
            Err(Unavailable::NotFound) => Err(anyhow::anyhow!("it stopped while starting")),
        }
    }

    async fn sleep(&self, preview: &str, service: &str) {
        let live = self.live.lock().get(&(preview.to_string(), service.to_string())).cloned();
        if let Some(live) = live {
            self.stop(preview, service, &live, None).await;
        }
    }

    fn requests(&self, preview: &str) -> Vec<crate::RequestLine> {
        self.requests.lock().get(preview).map(|k| k.iter().rev().map(|(l, _)| l.clone()).collect()).unwrap_or_default()
    }

    async fn remove(&self, preview: &str, service: &str) -> anyhow::Result<()> {
        let key = (preview.to_string(), service.to_string());
        // Its request log goes with its last service.
        if !self.live.lock().keys().any(|(p, s)| p == preview && s != service) {
            self.requests.lock().remove(preview);
            self.sending.lock().remove(preview);
        }
        let live = self.live.lock().get(&key).cloned();
        if let Some(live) = live {
            self.stop(preview, service, &live, None).await;
            self.forget(&key, live);
        }
        if let Ok(Some(host)) = self.store.service_host(preview, service) {
            // Whichever node started it.
            self.iso.remove(&container_name(&host)).await;
        }
        // Its kept builds go with it: all of a service that goes, an earlier push's (or a run on a
        // copy's) with the push it belonged to.
        if self.iso.can().builds != Keeps::Nothing {
            match service.contains('@') {
                false => {
                    self.drop_builds(preview, Some(service)).await;
                    self.drop_shared_builds(preview, service).await;
                }
                true => self.prune_builds().await,
            }
        }
        // What was said and found out about its builds goes with it.
        if !service.contains('@') {
            self.told_rebuilds.lock().retain(|(p, s, _)| !(p == preview && s == service));
            self.unkeepable.lock().retain(|of, _| !(of.change == preview && of.service == service));
        }
        // The preview's own network goes with its last container (refused while one's attached),
        // its egress proxy first when no service of the preview is left.
        let others = self.live.lock().keys().any(|(p, s)| p == preview && s != service);
        if !others {
            self.drop_network(preview).await;
        }
        if let Ok(services) = self.store.services(preview)
            && let Some(svc) = services.iter().find(|s| s.name == service)
        {
            // A cache of the preview's own (its code is, or was, from outside the repo) goes
            // with the preview's last service of the repo.
            if !services.iter().any(|s| s.name != service && s.repo == svc.repo) {
                self.iso.drop_cache(&job_cache(&svc.repo, preview, true)).await;
            }
            // The repo's cache goes with its last preview service, and with it the volume it had
            // under its name of before (nothing mounts that one any more).
            if !self.store.repo_has_other_services(&svc.repo, preview).unwrap_or(true) {
                self.iso.drop_cache(&job_cache(&svc.repo, preview, false)).await;
                self.iso.drop_cache(&Cache { name: old_cache_name(&svc.repo), repo: None }).await;
            }
        }
        Ok(())
    }

    async fn logs(&self, preview: &str, service: &str, lines: usize) -> Vec<String> {
        let Ok(Some(host)) = self.store.services(preview).map(|v| v.into_iter().find(|s| s.name == service).map(|s| s.host)) else { return Vec::new() };
        self.iso.logs_tail(&container_name(&host), lines.clamp(1, 2000)).await.lines().map(str::to_string).collect()
    }

    async fn follow(&self, preview: &str, service: &str, lines: usize) -> Option<tokio::sync::mpsc::Receiver<(bool, String)>> {
        let host = self.store.services(preview).ok()?.into_iter().find(|s| s.name == service)?.host;
        self.iso.follow(&container_name(&host), lines.clamp(1, 2000)).await
    }

    /// `docker cp <container>:<path> -`, read as it comes; the process goes when the stream does.
    async fn read_files(&self, preview: &str, service: &str, path: &str) -> anyhow::Result<Option<crate::ports::FileStream>> {
        let me = self.me.upgrade().ok_or_else(|| anyhow::anyhow!("the preview runtime is stopping"))?;
        let name = me.shell_container(preview, service).await?;
        let mut child = tokio::process::Command::new("docker")
            .args(["cp", &format!("{name}:{path}"), "-"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let out = child.stdout.take().ok_or_else(|| anyhow::anyhow!("docker cp gave no output"))?;
        self.hold(preview, service);
        Ok(Some(Box::new(ChildOut { _child: child, out })))
    }

    /// A relay in the service's network namespace (`--network container:<it>`, as screenshots
    /// join it): busybox's `nc` to `127.0.0.1:<port>` there, its stdio the connection. Removed
    /// when the connection is dropped.
    async fn can_swap(&self, _preview: &str, _service: &str) -> anyhow::Result<bool> {
        Ok(true)
    }

    async fn fetch(&self, preview: &str, service: &str, _url: &str, _access: Option<&str>, path: &str, head: bool, most: usize) -> anyhow::Result<Option<crate::ports::Fetched>> {
        let me = self.me.upgrade().ok_or_else(|| anyhow::anyhow!("the preview runtime is stopping"))?;
        Ok(Some(me.ask(preview, service, if head { axum::http::Method::HEAD } else { axum::http::Method::GET }, path, None, Vec::new(), most).await?))
    }

    async fn send(&self, preview: &str, service: &str, ask: crate::ports::Ask<'_>) -> anyhow::Result<Option<crate::ports::Fetched>> {
        let me = self.me.upgrade().ok_or_else(|| anyhow::anyhow!("the preview runtime is stopping"))?;
        Ok(Some(read_answer(me.asked(preview, service, ask).await?, crate::ports::FETCH_MAX).await))
    }

    async fn sign_in(&self, preview: &str, service: &str, method: &str, path: &str, body: Vec<u8>) -> anyhow::Result<Option<crate::ports::SignInAnswer>> {
        use crate::ports::{SIGN_IN_COOKIES, SIGN_IN_HEADER_MAX};
        let me = self.me.upgrade().ok_or_else(|| anyhow::anyhow!("the preview runtime is stopping"))?;
        // A sign-in writes a session into the data it's sent to: a copy's only.
        anyhow::ensure!(replay_run(service), "a replay signs in only on its own run on a copy");
        let resp = me.asked(preview, service, crate::ports::Ask { method, path, content_type: Some("application/json"), body, session: None }).await?;
        let text = |v: &HeaderValue| v.to_str().ok().filter(|s| s.len() <= SIGN_IN_HEADER_MAX).map(str::to_string);
        let set_cookies = resp.headers().get_all(header::SET_COOKIE).iter().filter_map(text).take(SIGN_IN_COOKIES).collect();
        let authorization = resp.headers().get(header::AUTHORIZATION).and_then(text);
        let read = read_answer(resp, crate::ports::FETCH_MAX).await;
        Ok(Some(crate::ports::SignInAnswer { status: read.status, set_cookies, authorization, body: if read.truncated { Vec::new() } else { read.body } }))
    }

    fn swap(&self, preview: &str, service: &str, to: Option<crate::ports::Laptop>) {
        let key = (preview.to_string(), service.to_string());
        match to {
            Some(l) => self.swaps.lock().insert(key, l),
            None => self.swaps.lock().remove(&key),
        };
    }

    async fn forward(&self, preview: &str, service: &str, port: u16) -> anyhow::Result<Option<Box<dyn crate::ports::ShellIo>>> {
        let me = self.me.upgrade().ok_or_else(|| anyhow::anyhow!("the preview runtime is stopping"))?;
        let name = me.shell_container(preview, service).await?;
        let relay = format!("roll-previews-fwd-{}", &crate::store::new_token()[..12]);
        // Labelled as the runtime's other helpers: a crash's leftovers go with them.
        let mut args: Vec<String> = vec!["run".into(), "--rm".into(), "-i".into(), "--name".into(), relay.clone(), "--label".into(), format!("{}=preview", code_preview::docker::LABEL)];
        if let Some(l) = code_preview::docker::home_label() {
            args.extend(["--label".into(), l]);
        }
        args.extend(["--network", &format!("container:{name}"), "--memory", "32m", "--cpus", "0.25", "--pids-limit", "16", "--cap-drop", "ALL", "--security-opt", "no-new-privileges", FORWARD_IMAGE, "nc", "127.0.0.1", &port.to_string()].map(String::from));
        let mut child = tokio::process::Command::new("docker")
            .args(&args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
        let (Some(stdin), Some(stdout)) = (stdin, stdout) else { anyhow::bail!("the relay took no input") };
        self.hold(preview, service);
        Ok(Some(Box::new(Relay { _child: child, name: relay, stdin, stdout })))
    }

    /// `docker cp - <container>:<dir>` with the tar on its stdin.
    async fn write_files(&self, preview: &str, service: &str, dir: &str, tar: &std::path::Path) -> anyhow::Result<bool> {
        let mut tar = tokio::fs::File::open(tar).await?;
        let me = self.me.upgrade().ok_or_else(|| anyhow::anyhow!("the preview runtime is stopping"))?;
        let name = me.shell_container(preview, service).await?;
        let mut child = tokio::process::Command::new("docker")
            .args(["cp", "-", &format!("{name}:{dir}")])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let mut stdin = child.stdin.take().ok_or_else(|| anyhow::anyhow!("docker cp took no input"))?;
        tokio::io::copy(&mut tar, &mut stdin).await?;
        drop(stdin);
        let out = tokio::time::timeout(Duration::from_secs(120), child.wait_with_output()).await.map_err(|_| anyhow::anyhow!("writing the files took over 2 minutes"))??;
        self.hold(preview, service);
        if !out.status.success() {
            let said = String::from_utf8_lossy(&out.stderr);
            anyhow::bail!("{}", said.trim().lines().last().unwrap_or("docker cp failed").chars().take(300).collect::<String>());
        }
        Ok(true)
    }

    async fn drain_from(&self, preview: &str, service: &str, since: &str) -> Option<tokio::sync::mpsc::Receiver<(bool, String)>> {
        let host = self.store.services(preview).ok()?.into_iter().find(|s| s.name == service)?.host;
        self.iso.follow_since(&container_name(&host), since).await
    }

    /// Its running container's use, from Docker (a sleeping or frozen service has none).
    async fn metrics(&self, preview: &str, service: &str) -> Option<(f64, u64)> {
        if self.iso.name() != "docker" {
            return None;
        }
        let live = self.live.lock().get(&(preview.to_string(), service.to_string())).cloned()?;
        if !matches!(*live.phase.borrow(), Phase::Running { .. }) {
            return None;
        }
        let name = live.container.lock().clone()?;
        let out = code_preview::docker::docker(&["stats", "--no-stream", "--format", "{{.CPUPerc}}|{{.MemUsage}}", &name]).await.ok()?;
        crate::parse_docker_stats(&out)
    }

    /// The service's page as a browser first shows it (a PNG): the browser runs in the service
    /// container's own network (it reaches nothing the service can't), bounded in memory, CPU and
    /// time, and goes when done.
    async fn probe(&self, preview: &str, service: &str, path: &str) -> anyhow::Result<Option<(u16, String)>> {
        let me = self.me.upgrade().ok_or_else(|| anyhow::anyhow!("the preview runtime is stopping"))?;
        // Never long in a converge slot: a service still starting (installing, booting) or whose
        // start a stop or a push overtook isn't failing; the engine asks again later.
        let later = |why: String| -> anyhow::Result<Option<(u16, String)>> { Err(crate::ports::StillDeploying(why).into()) };
        let addr = match me.ready(preview, service, Duration::from_secs(5)).await {
            Ok(a) => a,
            Err(Unavailable::Starting) => return later("starting".into()),
            Err(Unavailable::Failed(e)) if superseded(&e) => return later(e),
            Err(Unavailable::NotFound) => return later("it was stopped while starting".into()),
            Err(Unavailable::Failed(e)) => anyhow::bail!("the service didn't start: {e}"),
        };
        let req = axum::http::Request::get(format!("http://{addr}{path}")).header(header::USER_AGENT, "roll-previews-health").body(Body::empty())?;
        let resp = tokio::time::timeout(Duration::from_secs(10), self.client.request(req)).await.map_err(|_| anyhow::anyhow!("no answer in 10 s"))??;
        let status = resp.status().as_u16();
        // The first line of what it said: at most 4 KiB, read for at most 2 s.
        let mut stream = Body::new(resp.into_body()).into_data_stream();
        let mut said = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            while said.len() < 4096
                && let Some(Ok(chunk)) = stream.next().await
            {
                said.extend_from_slice(&chunk);
            }
        })
        .await;
        // Cut wide here: the engine masks it whole and then cuts it to 200 (a value isn't left half shown).
        let first = String::from_utf8_lossy(&said[..said.len().min(4096)]).lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").chars().filter(|c| !c.is_control()).take(2000).collect();
        Ok(Some((status, first)))
    }

    async fn try_page(&self, preview: &str, service: &str, path: &str, steps: &[crate::settings::Step], login: Option<&crate::ports::Login>) -> anyhow::Result<Option<crate::ports::Tried>> {
        let Some((name, port)) = self.running_target(preview, service).await? else { return Ok(None) };
        self.try_in(&name, port, path, steps, login).await.map(Some)
    }

    async fn screenshot(&self, preview: &str, service: &str, opts: &crate::ports::ShotOptions) -> anyhow::Result<Option<crate::ports::Shot>> {
        if self.iso.can().browser == Browser::Apart {
            return self.screenshot_apart(preview, service, opts).await;
        }
        let Some((name, port)) = self.running_target(preview, service).await? else { return Ok(None) };
        self.screenshot_in(&name, port, opts).await.map(Some)
    }

    async fn seed(&self, job: &crate::ports::SeedJob) -> anyhow::Result<(i32, String)> {
        self.seed_job(job).await
    }

    fn status(&self, preview: &str, service: &str) -> Option<ServiceState> {
        self.service_status(preview, service)
    }

    fn running(&self) -> Vec<(String, String)> {
        self.live.lock().iter().filter(|(_, l)| matches!(*l.phase.borrow(), Phase::Running { .. })).map(|(k, _)| k.clone()).collect()
    }

    /// The runtime's own proxy counts on the preview's record as it goes.
    async fn intercepted(&self, _preview: &str) -> Option<crate::AppsIntercepted> {
        None
    }

    /// What the isolation says, when it knows: one that hasn't read yet whether a browser runs
    /// ([`Browser::Unknown`]) is an error, never a "no", so no rule a browser keeps is let go of
    /// and no head is recorded as tried meanwhile.
    async fn can(&self, _project: &str) -> anyhow::Result<crate::ports::Can> {
        let can = self.iso.can();
        anyhow::ensure!(can.browser != Browser::Unknown, "this server's runtime ({}) hasn't read yet whether a browser runs for a preview", self.iso.name());
        Ok(crate::ports::Can::of(self.iso.name(), can))
    }

    async fn egress_refused(&self, preview: &str) -> Vec<String> {
        if self.iso.name() != "docker" {
            return self.fleet_refused.lock().get(preview).cloned().unwrap_or_default();
        }
        let tail = code_preview::docker::logs_tail(&egress_name(preview), 200).await;
        let mut out: Vec<String> = Vec::new();
        for h in tail.lines().filter_map(|l| l.strip_prefix("refused ")).map(|h| h.trim().chars().take(262).collect::<String>()) {
            if !h.is_empty() && !out.contains(&h) {
                out.push(h);
            }
        }
        out
    }

    fn warm(&self, preview: &str, service: &str) -> bool {
        self.live.lock().get(&(preview.to_string(), service.to_string())).is_some_and(|l| matches!(*l.phase.borrow(), Phase::Frozen { .. }))
    }
}

impl Runtime {
    /// A screenshot run where roll's browser is a job of its own ([`Browser::Apart`]: a Fargate
    /// task; docs/previews.md, "Checks on the fleet"). No job's network holds it, so it loads the
    /// service's pages the way a visitor does: on the preview's public host, through this
    /// runtime's proxy and its gate, with a key made for this run ([`Store::browser_key`]: this
    /// preview, the run's minutes, reads only unless the run signs in first). Chromium's run
    /// only: the first page and its checks, the project's other pages, widths, modes and states,
    /// and the notes' crops, read back as Docker's run is ([`read_shot`]).
    ///
    /// `None` for what a visitor's way in doesn't reach or this run doesn't take: a run on a
    /// copy of the data (a flows' run: shut in, on a host no visitor reaches), another engine's,
    /// a roll apps view.
    async fn screenshot_apart(&self, preview: &str, service: &str, opts: &crate::ports::ShotOptions) -> anyhow::Result<Option<crate::ports::Shot>> {
        if service.contains('@') || opts.pages_only || opts.engine.is_some() || opts.view.is_some() {
            return Ok(None);
        }
        // The preview's services' hosts that come back to this gate as this preview
        // ([`Runtime::own_origins`]): where a visitor finds this one, and the only hosts the
        // run's key is ever sent to.
        let hosts: Vec<(String, String)> = self.own_origins(preview).into_iter().filter(|(name, _)| !name.contains('@')).collect();
        let Some(origin) = hosts.iter().find(|(name, _)| name == service).map(|(_, origin)| origin.clone()) else { return Ok(None) };
        let me = self.me.upgrade().ok_or_else(|| anyhow::anyhow!("the preview runtime is stopping"))?;
        match me.ready(preview, service, self.cfg.wait).await {
            Ok(_) => {}
            Err(Unavailable::Failed(e)) => anyhow::bail!("the service didn't start: {e}"),
            Err(_) => anyhow::bail!("the service didn't start in time"),
        }
        let ask = chromium_ask(opts)?;
        // The sign-in is the one thing a run writes: its key reads only without one.
        let mut login = login_line(opts)?;
        login.pop();
        // The key is good for the task's start and the run, which is as long as its process may
        // go on; reading what it left needs no key. It ends when this returns, however it does.
        let alive = code_preview::fargate::BROWSER_START + ask.within;
        let whole = alive + BROWSE_AFTER;
        let until = self.store.now_ms()? + alive.as_millis() as i64;
        let Some(key) = self.store.browser_key(preview, until, !login.is_empty())? else {
            anyhow::bail!("its code is held to roll's products (egress or egress_forks: \"roll\"): this server's runtime ({}) would load its pages in a browser with the internet", self.iso.name());
        };
        let key = RunKey { store: self.store.clone(), key };
        // Every service's host of the preview's: its pages ask each other. Each cookie is its
        // host's alone, and no page's script reads it.
        let cookie = self.host_only(browser_cookie(preview));
        let cookies: Vec<serde_json::Value> = hosts.iter().map(|(_, o)| serde_json::json!({ "name": cookie, "value": key.key, "url": format!("{o}/") })).collect();
        let dir = JobKind::Preview.workdir();
        let mut env: Vec<(String, String)> = ask.env.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        env.extend([("URL", format!("{origin}/")), ("OUT", format!("{dir}/{BROWSE_OUT}/s.png")), ("HOME", "/tmp".into()), ("AXE", format!("{dir}/axe.js")), ("LOGIN_FILE", format!("{dir}/login.json")), ("COOKIES_FILE", format!("{dir}/cookies.json"))].map(|(k, v)| (k.to_string(), v)));
        let files = vec![("shot.js".to_string(), SHOT_JS.as_bytes().to_vec()), ("axe.js".to_string(), AXE_JS.as_bytes().to_vec()), ("login.json".to_string(), login), ("cookies.json".to_string(), serde_json::to_vec(&cookies)?)];
        // The driver as Docker's container runs it, from the file the bundle brought; what it
        // was given to get in goes before anything is handed back.
        let run = format!("mkdir -p {dir}/{BROWSE_OUT} && ROLL_SHOT_JS=\"$(cat {dir}/shot.js)\" && export ROLL_SHOT_JS && {{ {} >/dev/null 2>&1; code=$?; rm -f {dir}/login.json {dir}/cookies.json; exit $code; }}", self.cfg.screenshot_command);
        let job = Browse { name: format!("roll-browser-{}", &crate::store::new_token()[..12]), image: self.cfg.screenshot_image.clone(), run, env, files, memory_mb: 1024, cpus: 1.0, timeout: ask.within, max_bytes: BROWSE_MAX };
        // Awake for as long as the run goes: a page that loads while its service sleeps would be
        // the proxy's "waking" page.
        let held = async {
            loop {
                self.hold(preview, service);
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        };
        let ran = tokio::select! {
            r = tokio::time::timeout(whole, self.iso.browse(&job)) => r,
            () = held => unreachable!("the hold never ends"),
        };
        // The run is over, whatever came of it: its key opens nothing from here on.
        drop(key);
        let done = match ran {
            Ok(Ok(done)) => done,
            Ok(Err(e)) => {
                self.iso.remove(&job.name).await;
                return Err(e);
            }
            Err(_) => {
                self.iso.remove(&job.name).await;
                anyhow::bail!("the screenshot's browser task took over {} s", whole.as_secs());
            }
        };
        anyhow::ensure!(done.code == 0, "the screenshot's browser exited {}", done.code);
        // What it cost, in the unit Docker's browser time is counted in.
        let container_ms = (done.ms as f64 * f64::from(done.memory_mb) / 1024.0 / BROWSER_GIB) as u64;
        let shot = read_shot(&browsed_lines(&done.files, pages_budget(opts)), opts, &ask, container_ms)?;
        tracing::info!(preview, service, pages = ask.pages.len(), task_ms = done.ms, "previews: screenshot run in a browser task");
        Ok(Some(shot))
    }

    /// A service's output over the last `minutes` as `(ms, from stderr, text)`, oldest first, at
    /// most its last `lines` (each cut at 16 KiB, at most 4 MiB a stream, read for at most 10 s):
    /// what its errors are read from. Only Docker stamps its lines: on another backend nothing
    /// (an old crash in its tail would read as new).
    pub async fn timed_lines(&self, preview: &str, service: &str, minutes: i64, lines: usize) -> Vec<(i64, bool, String)> {
        let Ok(Some(host)) = self.store.services(preview).map(|v| v.into_iter().find(|s| s.name == service).map(|s| s.host)) else { return Vec::new() };
        if self.iso.name() != "docker" {
            return Vec::new();
        }
        let (since, tail, name) = (format!("{minutes}m"), lines.to_string(), container_name(&host));
        let args = ["logs", "--timestamps", "--since", &since, "--tail", &tail, &name];
        let spawned = tokio::process::Command::new("docker").args(args).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).kill_on_drop(true).spawn();
        let Ok(mut child) = spawned else { return Vec::new() };
        let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else { return Vec::new() };
        let read = async { tokio::join!(read_timed(stdout, false, TIMED_KEEP_MAX), read_timed(stderr, true, TIMED_KEEP_MAX)) };
        // Past its time `child` is dropped, which kills it.
        let Ok((out, err)) = tokio::time::timeout(TIMED_READ_FOR, read).await else { return Vec::new() };
        merge_timed(out, err, lines)
    }

    /// A screenshot run in container `name`'s own network (its page at `127.0.0.1:<port>`, so the
    /// page's code reaches only what the service does): this runtime's containers, and roll
    /// apps' instances (rolld's `RollApps`, through roll apps' `reachable`). The container must
    /// be running and kept so for the run.
    pub async fn screenshot_in(&self, name: &str, port: u16, opts: &crate::ports::ShotOptions) -> anyhow::Result<crate::ports::Shot> {
        anyhow::ensure!(self.iso.can().browser == Browser::Beside, "this server's runtime ({}) runs no browser beside a preview", self.iso.name());
        // The browser image once, in the background task screenshots run in (a cold pull isn't
        // bounded by the screenshot's 90 s).
        if code_preview::docker::docker(&["image", "inspect", "--format", "{{.Id}}", &self.cfg.screenshot_image]).await.is_err() {
            code_preview::docker::docker(&["pull", "--quiet", &self.cfg.screenshot_image]).await?;
        }
        // A flows' run in another engine: its checkpoints only, in that engine.
        if let Some(engine) = opts.engine.as_deref() {
            return self.flows_in_engine(name, port, opts, engine).await;
        }
        let shot = format!("roll-previews-shot-{}", name.trim_start_matches("roll-previews-"));
        let mut args = shot_args(&shot, name, port);
        args.extend(["--env".into(), "AXE=/tmp/axe.js".into()]);
        let ask = chromium_ask(opts)?;
        args.extend(ask.env.iter().flat_map(|(k, v)| ["--env".to_string(), format!("{k}={v}")]));
        let mut input = login_line(opts)?;
        input.extend_from_slice(AXE_JS.as_bytes());
        args.extend(["--env".into(), "LOGIN_FILE=/tmp/login.json".into()]);
        // The PNG on the first line, the timings (if the command wrote them) on the second, the
        // phone-width PNG (if it took one) on the third, then the other pages: what each said,
        // and their PNGs a line each.
        args.extend([
            self.cfg.screenshot_image.clone(),
            "sh".into(),
            "-c".into(),
            format!(
                "IFS= read -r L; printf '%s' \"$L\" > /tmp/login.json; L=; cat > /tmp/axe.js; {} >/dev/null 2>&1 && base64 -w0 /tmp/s.png && echo && (cat /tmp/s.png.json 2>/dev/null || true) && echo && (base64 -w0 /tmp/s.png.phone.png 2>/dev/null || true) \
                 && echo && (cat /tmp/s.png.pages.json 2>/dev/null || true) && for n in {}; do echo; base64 -w0 /tmp/s.png.$n.png 2>/dev/null || true; done \
                 && echo && (cat /tmp/s.png.crops.json 2>/dev/null || true) && for n in 0 1 2 3 4 5 6 7 8 9; do echo; base64 -w0 /tmp/s.png.crop.$n.png 2>/dev/null || true; done \
                 && echo && (cat /tmp/s.png.bodies.json 2>/dev/null || true) && echo && (cat /tmp/s.png.coverage.json 2>/dev/null || true) \
                 && echo && (cat /tmp/s.png.recordings.json 2>/dev/null || true)",
                self.cfg.screenshot_command,
                (0..pages_budget(opts)).map(|n| n.to_string()).collect::<Vec<_>>().join(" ")
            ),
        ]);
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        let within = ask.within;
        let chromium = std::time::Instant::now();
        // The other browsers the project asked for, in a run of their own alongside Chromium's (a
        // container each in the service's network): the slot is held for the longer, not both.
        let browsers_run = async {
            let started = std::time::Instant::now();
            // Also for a note whose reviewer's browser was another engine.
            let wanted = !opts.browsers.is_empty() || opts.crops.iter().any(|c| c.browser.is_some());
            let r = if wanted { Some(self.other_browsers(name, port, opts).await) } else { None };
            (r, started.elapsed().as_millis() as u64)
        };
        // Its Storybook's stories, in a run of their own alongside (`checks.storybook`).
        let stories_run = async {
            let mut took = 0;
            let r = match opts.stories.as_deref().filter(|p| crate::settings::page_path_ok(p) && p.ends_with('/')) {
                Some(at) => {
                    let (mut r, ms) = self.stories_in(name, port, at, &opts.changed, &opts.stories_first, opts.story_runs).await;
                    took += ms;
                    // Then the first of them in the other browsers asked for, once Chromium's run
                    // knows which the change touched first. Best effort: Chromium's stand alone.
                    if let Ok((shots, _)) = &mut r
                        && !opts.browsers.is_empty()
                    {
                        let ids: Vec<String> = shots.iter().filter_map(|p| p.path.strip_prefix("story:").map(str::to_string)).take(STORIES_IN_BROWSERS).collect();
                        let started = std::time::Instant::now();
                        match self.browser_stories(name, port, at, &ids, &opts.browsers).await {
                            Ok(more) => shots.extend(more),
                            Err(e) => warn!(service = %name, error = %e, "previews: the stories in the other browsers"),
                        }
                        took += started.elapsed().as_millis() as u64;
                    }
                    Some(r)
                }
                None => None,
            };
            // Each of its containers' time (the shards run side by side).
            (r, took)
        };
        // Each container's own time (they run side by side): what the run costs.
        let chromium_run = async {
            let started = std::time::Instant::now();
            let r = tokio::time::timeout(within, docker_with_input(&argv, input, SHOT_OUTPUT_MAX)).await;
            (r, started.elapsed().as_millis() as u64)
        };
        let ((run, chromium_ms), (more, browsers_ms), (stories, stories_ms)) = tokio::join!(chromium_run, browsers_run, stories_run);
        let container_ms = chromium_ms + if more.is_some() { browsers_ms } else { 0 } + if stories.is_some() { stories_ms } else { 0 };
        let out = match run {
            Ok(Ok(out)) => out,
            // Its container outlives a docker CLI that gave up on it (too much output).
            Ok(Err(e)) => {
                code_preview::docker::remove(&shot).await;
                return Err(e);
            }
            Err(_) => {
                code_preview::docker::remove(&shot).await;
                anyhow::bail!("the screenshot took over {} s", within.as_secs());
            }
        };
        let mut shot = read_shot(&out, opts, &ask, container_ms)?;
        // The other browsers', best effort: Chromium's screenshot stands.
        match more {
            Some(Ok((more, crops))) => {
                shot.pages.extend(more);
                shot.crops.extend(crops);
            }
            Some(Err(e)) => tracing::warn!(container = name, error = %e, "previews: other browsers' screenshots"),
            None => {}
        }
        // The stories, best effort too.
        match stories {
            Some(Ok((s, left))) => {
                shot.pages.extend(s);
                // All it said about the stories it left (how many, the first, how many the change
                // touched, chosen by files alone); the pages' own stay.
                shot.skipped = crate::Skipped { pages: std::mem::take(&mut shot.skipped.pages), ..left };
            }
            Some(Err(e)) => tracing::warn!(container = name, error = %e, "previews: Storybook's stories"),
            None => {}
        }
        // How long it took, and the other browsers' run within it.
        tracing::info!(container = name, pages = ask.pages.len(), run_ms = chromium.elapsed().as_millis() as u64, browsers_ms, "previews: screenshot run");
        Ok(shot)
    }

    /// A service's Storybook stories (`checks.storybook`; Chromatic's stories), served at `at`: a
    /// run of their own in its network, locked down as the screenshot's is, each story a page
    /// (`story:<id>`).
    /// The stories in `runs` containers side by side (`checks.story_runs`), each its share of the
    /// touched-first order, merged back into that order: the shots, what was left, and the
    /// containers' time together (what it costs). One that fails leaves the others' stand; all
    /// failing is the first's error.
    async fn stories_in(&self, name: &str, port: u16, at: &str, changed: &[String], first: &[String], runs: usize) -> (anyhow::Result<(Vec<crate::ports::PageShot>, crate::Skipped)>, u64) {
        let runs = runs.clamp(1, crate::settings::MAX_STORY_RUNS);
        let shards = (0..runs).map(|i| async move {
            let started = std::time::Instant::now();
            let r = self.stories_shard(name, port, at, changed, first, (i, runs)).await;
            (r, started.elapsed().as_millis() as u64)
        });
        let done = futures::future::join_all(shards).await;
        let ms = done.iter().map(|(_, ms)| *ms).sum();
        let (mut oks, mut first_err, mut failed) = (Vec::new(), None, 0);
        for (r, _) in done {
            match r {
                Ok(ok) => oks.push(ok),
                Err(e) => {
                    warn!(service = %name, error = %e, "previews: a share of Storybook's stories");
                    failed += 1;
                    first_err.get_or_insert(e);
                }
            }
        }
        match (oks.is_empty(), first_err) {
            (true, Some(e)) => (Err(e), ms),
            _ => (Ok(merge_story_shards(oks, failed)), ms),
        }
    }

    /// One container's share of the stories (`shard`: `(i, k)`, every k-th from the i-th).
    async fn stories_shard(&self, name: &str, port: u16, at: &str, changed: &[String], first: &[String], shard: (usize, usize)) -> anyhow::Result<(Vec<crate::ports::PageShot>, crate::Skipped)> {
        let (i, runs) = shard;
        let base = format!("roll-previews-story-{}", name.trim_start_matches("roll-previews-"));
        let shot = if runs > 1 { format!("{base}-{i}") } else { base };
        let mut args = shot_args(&shot, name, port);
        // axe-core for each story's accessibility, on stdin as the page run's is.
        args.extend(["--env".into(), format!("STORIES={at}"), "--env".into(), "AXE=/tmp/axe.js".into()]);
        if runs > 1 {
            args.extend(["--env".into(), format!("STORIES_SHARD={i}/{runs}")]);
        }
        // What the change touched, so its stories go first: as many paths as fit in 64 KiB.
        let mut fit = Vec::new();
        let mut size = 0;
        for p in changed.iter().filter(|p| p.len() <= 400 && !p.chars().any(char::is_control)) {
            size += p.len() + 4;
            if size > 64 << 10 {
                break;
            }
            fit.push(p);
        }
        if !fit.is_empty() {
            args.extend(["--env".into(), format!("STORIES_CHANGED={}", serde_json::to_string(&fit)?)]);
        }
        let first: Vec<&String> = first.iter().filter(|i| crate::settings::story_id_ok(i)).take(crate::settings::MAX_STORIES * runs).collect();
        if !first.is_empty() {
            args.extend(["--env".into(), format!("STORIES_FIRST={}", serde_json::to_string(&first)?)]);
        }
        args.extend([
            self.cfg.screenshot_image.clone(),
            "sh".into(),
            "-c".into(),
            format!(
                "cat > /tmp/axe.js; {} >/dev/null 2>&1; (cat /tmp/s.png.stories.json 2>/dev/null || true) && for n in $(seq 0 {}); do echo; base64 -w0 /tmp/s.png.story.$n.png 2>/dev/null || true; done",
                self.cfg.screenshot_command,
                crate::settings::MAX_STORIES - 1
            ),
        ]);
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = match tokio::time::timeout(STORIES_FOR, docker_with_input(&argv, AXE_JS.as_bytes().to_vec(), STORIES_OUTPUT_MAX)).await {
            Ok(Ok(out)) => out,
            Ok(Err(e)) => {
                code_preview::docker::remove(&shot).await;
                return Err(e);
            }
            Err(_) => {
                code_preview::docker::remove(&shot).await;
                anyhow::bail!("its stories took over {} s", STORIES_FOR.as_secs());
            }
        };
        let mut lines = out.split('\n');
        let said = lines.next().filter(|l| l.len() <= SHOT_REPORT_MAX).unwrap_or("");
        Ok(story_shots(said, lines))
    }

    /// The change's first stories (`ids`, as the Chromium run took them, at most
    /// [`STORIES_IN_BROWSERS`]) in the other browsers `browsers` names (Chromatic's cross-browser
    /// stories): `story:<id>@<browser>` pages, each loaded alone and clipped to its root, in the
    /// service's network and locked down as the other browsers' run is. No sign-in: stories don't.
    async fn browser_stories(&self, name: &str, port: u16, at: &str, ids: &[String], browsers: &[String]) -> anyhow::Result<Vec<crate::ports::PageShot>> {
        let browsers: Vec<&String> = browsers.iter().filter(|b| crate::settings::BROWSERS.contains(&b.as_str())).collect();
        let ids: Vec<&String> = ids.iter().filter(|i| crate::settings::story_id_ok(i)).take(STORIES_IN_BROWSERS).collect();
        if browsers.is_empty() || ids.is_empty() {
            return Ok(Vec::new());
        }
        self.browsers_image().await?;
        let run = format!("roll-previews-bstories-{}", name.trim_start_matches("roll-previews-"));
        let mut args = browsers_args(&run, name, port);
        args.extend(["--env".into(), format!("BROWSERS={}", serde_json::to_string(&browsers)?), "--env".into(), format!("STORIES={at}"), "--env".into(), format!("STORY_IDS={}", serde_json::to_string(&ids)?)]);
        args.extend(["--env".into(), format!("ROLL_BROWSERS_JS={BROWSERS_JS}"), BROWSERS_IMAGE.into(), "sh".into(), "-c".into(), r#"node -e "$ROLL_BROWSERS_JS""#.into()]);
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        let within = Duration::from_secs(30 + browsers.len() as u64 * (20 + 8 * ids.len() as u64));
        let max = browsers.len() * ids.len() * (STORY_MAX * 4 / 3 + 4096);
        let out = match tokio::time::timeout(within, docker_with_input(&argv, Vec::new(), max)).await {
            Ok(Ok(out)) => out,
            Ok(Err(e)) => {
                code_preview::docker::remove(&run).await;
                return Err(e);
            }
            Err(_) => {
                code_preview::docker::remove(&run).await;
                anyhow::bail!("the stories in the other browsers took over {} s", within.as_secs());
            }
        };
        Ok(browser_story_shots(&out, &ids, &browsers))
    }

    /// A flows' run in another engine (`checks.flow_browsers`; docs/previews.md, "In Firefox and
    /// WebKit too"): `opts.flows` replayed by `browsers.js` in `engine`, each checkpoint a page
    /// (`flow:<name>.<n>@<engine>`), in the service's network and locked down as the other
    /// browsers' run is, signed in first as Chromium's is. Under the same page budget and time
    /// as Chromium's flows' run, and read back the same way (`page_shots`).
    async fn flows_in_engine(&self, name: &str, port: u16, opts: &crate::ports::ShotOptions, engine: &str) -> anyhow::Result<crate::ports::Shot> {
        anyhow::ensure!(crate::flows::FLOW_BROWSERS.contains(&engine), "flows replay in Chromium, Firefox and WebKit (at a desktop's or a phone's size) only");
        self.browsers_image().await?;
        let (asked, cut) = shot_pages(opts);
        let pages: Vec<&String> = asked.into_iter().filter(|p| crate::flows::flow_key(p).is_some_and(|f| f.engine == Some(engine))).collect();
        let run = format!("roll-previews-flows-{}", name.trim_start_matches("roll-previews-"));
        let mut args = browsers_args(&run, name, port);
        args.extend(["--env".into(), format!("BROWSERS={}", serde_json::to_string(&[engine])?), "--env".into(), format!("PAGES={}", serde_json::to_string(&pages)?)]);
        args.extend(["--env".into(), format!("FLOWS={}", serde_json::to_string(&flows_env(opts))?), "--env".into(), "OUT=/tmp/f".into(), "--env".into(), "LOGIN_FILE=/tmp/login.json".into()]);
        let hide: Vec<&String> = opts.hide.iter().filter(|s| crate::settings::selector_ok(s)).take(crate::settings::MAX_HIDE).collect();
        args.extend(["--env".into(), format!("HIDE={}", serde_json::to_string(&hide)?)]);
        // What its pages said, then their PNGs a line each, as Chromium's run writes them, then
        // what its pages served (looked through for the preview's secrets, as Chromium's are).
        let png_lines = pages.len().max(1);
        args.extend([
            "--env".into(),
            format!("ROLL_BROWSERS_JS={BROWSERS_JS}"),
            BROWSERS_IMAGE.into(),
            "sh".into(),
            "-c".into(),
            format!(
                "IFS= read -r L; printf '%s' \"$L\" > /tmp/login.json; L=; node -e \"$ROLL_BROWSERS_JS\" >/dev/null 2>&1; (cat /tmp/f.pages.json 2>/dev/null || true); for n in {}; do echo; base64 -w0 /tmp/f.$n.png 2>/dev/null || true; done; echo; (cat /tmp/f.bodies.json 2>/dev/null || true)",
                (0..png_lines).map(|n| n.to_string()).collect::<Vec<_>>().join(" ")
            ),
        ]);
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        // As long as Chromium's flows' run may take for as many checkpoints.
        let within = Duration::from_secs(90 + 55 * pages.len() as u64);
        let within = opts.within_ms.map_or(within, |ms| within.min(Duration::from_millis(ms)));
        let max = said_max(opts) + pages.len() * (SCREENSHOT_MAX * 4 / 3 + 1) + BODIES_LINE_MAX + 4096;
        let started = std::time::Instant::now();
        let out = match tokio::time::timeout(within, docker_with_input(&argv, login_line(opts)?, max)).await {
            Ok(Ok(out)) => out,
            Ok(Err(e)) => {
                code_preview::docker::remove(&run).await;
                return Err(e);
            }
            Err(_) => {
                code_preview::docker::remove(&run).await;
                anyhow::bail!("its flows in {engine} took over {} s", within.as_secs());
            }
        };
        let mut lines = out.split('\n');
        let said = lines.next().filter(|l| l.len() <= said_max(opts)).unwrap_or("");
        let pngs: Vec<&str> = lines.by_ref().take(png_lines).collect();
        let pages = page_shots(&pages, said, pngs.into_iter());
        let bodies = served_bodies(lines.next());
        tracing::info!(container = name, engine, pages = pages.len(), run_ms = started.elapsed().as_millis() as u64, "previews: a flows' run in another engine");
        Ok(crate::ports::Shot { png: Vec::new(), speed: None, health: None, a11y: None, text: None, links: None, api: None, phone: None, pages, crops: Vec::new(), bodies, login: None, skipped: crate::Skipped { pages: cut, ..Default::default() }, coverage: Vec::new(), recordings: Vec::new(), container_ms: started.elapsed().as_millis() as u64 })
    }

    /// The other browsers' image (`BROWSERS_IMAGE`), built once from the screenshot image; a failed
    /// build is tried again within the hour. Only the build is one at a time: runs go side by side.
    async fn browsers_image(&self) -> anyhow::Result<()> {
        let _building = self.browsers_building.lock().await;
        if code_preview::docker::docker(&["image", "inspect", "--format", "{{.Id}}", BROWSERS_IMAGE]).await.is_err() {
            if let Some(at) = *self.browsers_failed.lock() {
                anyhow::ensure!(at.elapsed() >= BROWSERS_RETRY, "building {BROWSERS_IMAGE} failed {} min ago; tried again within the hour", at.elapsed().as_secs() / 60);
            }
            let label = format!("{}=preview", code_preview::docker::LABEL);
            let dockerfile = BROWSERS_DOCKERFILE.replace("{image}", &self.cfg.screenshot_image);
            let built = match tokio::time::timeout(BROWSERS_BUILD, docker_with_input(&["build", "--quiet", "--label", &label, "-t", BROWSERS_IMAGE, "-"], dockerfile, 1 << 20)).await {
                Ok(r) => r,
                Err(_) => Err(anyhow::anyhow!("building {BROWSERS_IMAGE} took over {} s", BROWSERS_BUILD.as_secs())),
            };
            if let Err(e) = built {
                *self.browsers_failed.lock() = Some(std::time::Instant::now());
                return Err(e);
            }
            *self.browsers_failed.lock() = None;
        }
        Ok(())
    }

    /// The first page in the other browsers `opts.browsers` names (`browser:<name>` pages), in the
    /// service's network as Chromium's run is, locked down the same way.
    async fn other_browsers(&self, name: &str, port: u16, opts: &crate::ports::ShotOptions) -> anyhow::Result<(Vec<crate::ports::PageShot>, Vec<(String, Vec<u8>)>)> {
        use base64::Engine as _;
        self.browsers_image().await?;
        let browsers: Vec<&String> = opts.browsers.iter().filter(|b| crate::settings::BROWSERS.contains(&b.as_str())).collect();
        let hide: Vec<&String> = opts.hide.iter().filter(|s| crate::settings::selector_ok(s)).take(crate::settings::MAX_HIDE).collect();
        let run = format!("roll-previews-browsers-{}", name.trim_start_matches("roll-previews-"));
        let mut args = browsers_args(&run, name, port);
        args.extend(["--env".into(), format!("BROWSERS={}", serde_json::to_string(&browsers)?), "--env".into(), format!("HIDE={}", serde_json::to_string(&hide)?)]);
        // The notes in another engine, as roll checked them (their pages and selectors).
        let crops: Vec<&crate::ports::CropAsk> = opts
            .crops
            .iter()
            .filter(|c| c.browser.as_deref().is_some_and(|b| crate::settings::BROWSERS.contains(&b)) && crate::settings::page_path_ok(&c.path) && crate::settings::selector_ok(&c.selector))
            .take(10)
            .collect();
        args.extend(["--env".into(), format!("CROPS={}", serde_json::to_string(&crops)?)]);
        // Each browser signs in first too (`login_line`).
        args.extend(["--env".into(), "LOGIN_FILE=/tmp/login.json".into()]);
        args.extend(["--env".into(), format!("ROLL_BROWSERS_JS={BROWSERS_JS}"), BROWSERS_IMAGE.into(), "sh".into(), "-c".into(), r#"IFS= read -r L; printf '%s' "$L" > /tmp/login.json; L=; node -e "$ROLL_BROWSERS_JS""#.into()]);
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        let within = Duration::from_secs(30 + 40 * browsers.len() as u64 + 25 * crops.len() as u64);
        let max = browsers.len() * (SCREENSHOT_MAX * 4 / 3 + 4096) + crops.len() * (crate::store::CROP_MAX * 4 / 3 + 4096);
        let out = match tokio::time::timeout(within, docker_with_input(&argv, login_line(opts)?, max)).await {
            Ok(Ok(out)) => out,
            Ok(Err(e)) => {
                code_preview::docker::remove(&run).await;
                return Err(e);
            }
            Err(_) => {
                code_preview::docker::remove(&run).await;
                anyhow::bail!("the other browsers took over {} s", within.as_secs());
            }
        };
        #[derive(serde::Deserialize)]
        struct Line {
            #[serde(default)]
            browser: Option<String>,
            #[serde(default)]
            crop: Option<String>,
            #[serde(default)]
            errors: u32,
            png: String,
        }
        let (mut pages, mut cropped): (Vec<crate::ports::PageShot>, Vec<(String, Vec<u8>)>) = (Vec::new(), Vec::new());
        for l in out.lines().filter_map(|l| serde_json::from_str::<Line>(l).ok()) {
            let Ok(png) = base64::engine::general_purpose::STANDARD.decode(l.png.trim()) else { continue };
            if !png.starts_with(b"\x89PNG") {
                continue;
            }
            match (l.browser, l.crop) {
                (Some(b), None) => {
                    let path = format!("browser:{b}");
                    if png.len() <= SCREENSHOT_MAX && browsers.iter().any(|x| **x == b) && !pages.iter().any(|p| p.path == path) {
                        pages.push(crate::ports::PageShot { path, png, errors: l.errors.min(10_000), report: Default::default() });
                    }
                }
                // Only a note asked for, once, within a crop's size.
                (None, Some(note)) if png.len() <= crate::store::CROP_MAX && crops.iter().any(|c| c.note == note) && !cropped.iter().any(|(n, _)| *n == note) => cropped.push((note, png)),
                _ => {}
            }
        }
        Ok((pages, cropped))
    }

    async fn seed_job(&self, job: &crate::ports::SeedJob) -> anyhow::Result<(i32, String)> {
        use code_preview::runner::Outcome;
        let docker = self.iso.name() == "docker";
        let env: Vec<(String, String)> = job.env.iter().map(|(k, v)| (k.clone(), reach_local(&self.iso.reach(v), docker))).collect();
        let spec = code_preview::config::CheckSpec {
            image: job.seed.image.clone(),
            setup: None,
            run: job.seed.run.clone(),
            timeout: Duration::from_secs(job.seed.timeout_s as u64),
            memory_mb: job.seed.memory_mb,
            cpus: 1.0,
            env: Default::default(),
            // A seed's variables come from the preview (`job.env`), not a secrets environment.
            secrets: None,
            fresh: true,
            preview: false,
        };
        // Held to what the preview's services reach: on its own network under Roll only, the
        // listed hosts through its egress proxy (a fork's migrations can't post its data out).
        let mut env = env;
        let network = self.closed_network(&job.preview, "its command", job.egress, false).await?;
        // On the fleet the isolation tells it of the nodes' proxy ([`fleet_egress`]).
        if let Some(n) = network.as_ref().filter(|n| n.closed && !job.egress_hosts.is_empty() && self.iso.name() == "docker") {
            self.egress_proxy(&job.preview, &n.name, &job.egress_hosts).await?;
            let proxy = format!("http://{EGRESS_ALIAS}:3128");
            for k in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"] {
                env.push((k.into(), proxy.clone()));
            }
            for k in ["NO_PROXY", "no_proxy"] {
                env.push((k.into(), "host.docker.internal,localhost,127.0.0.1".into()));
            }
        }
        let out = self.trees.run(&self.iso, &spec, &job.repo, &job.revision, &env, network, job.watch.clone()).await?;
        match out.result {
            Outcome::Exited(code) => Ok((code, out.log)),
            Outcome::TimedOut => Ok((124, format!("timed out after {}s\n{}", job.seed.timeout_s, out.log))),
            Outcome::OutOfMemory => Ok((137, format!("ran out of memory ({} MiB)\n{}", job.seed.memory_mb, out.log))),
            Outcome::CouldntRun(c) => Err(c.into()),
            // A seed has no run log, so no one can stop it this way.
            Outcome::Stopped => Err(anyhow::anyhow!("the seed was stopped before it ended")),
        }
    }

    fn service_status(&self, preview: &str, service: &str) -> Option<ServiceState> {
        let live = self.live.lock().get(&(preview.to_string(), service.to_string())).cloned()?;
        let phase = live.phase.borrow().clone();
        Some(match phase {
            Phase::Stopped => ServiceState::Sleeping,
            Phase::Starting => ServiceState::Deploying,
            Phase::Running { .. } => ServiceState::Running,
            Phase::Frozen { .. } => ServiceState::Sleeping,
            Phase::Failed(_) => ServiceState::Failed,
        })
    }
}

/// The notes' crops a screenshot run took: which note each line is (`[{note, n}]`, each `n` the
/// crop's line), and the PNGs a line each. Only notes that were asked for, each once, each a PNG
/// within [`crate::store::CROP_MAX`].
fn note_crops<'a>(asked: &[&str], said: &str, pngs: impl Iterator<Item = &'a str>) -> Vec<(String, Vec<u8>)> {
    #[derive(serde::Deserialize)]
    struct Said {
        note: String,
        n: usize,
    }
    use base64::Engine as _;
    let said: Vec<Said> = serde_json::from_str(said.trim()).unwrap_or_default();
    let pngs: Vec<&str> = pngs.take(crate::store::CROPS_PER_RUN).collect();
    let b64e = base64::engine::general_purpose::STANDARD;
    let mut out: Vec<(String, Vec<u8>)> = Vec::new();
    for s in said {
        if !asked.contains(&s.note.as_str()) || out.iter().any(|(n, _)| *n == s.note) {
            continue;
        }
        let Some(png) = pngs.get(s.n).and_then(|l| b64e.decode(l.trim()).ok()) else { continue };
        if png.starts_with(b"\x89PNG") && png.len() <= crate::store::CROP_MAX {
            out.push((s.note, png));
        }
    }
    out
}

pub(crate) const EGRESS_JS: &str = include_str!("egress.js");

mod fleet_egress;

/// What an egress proxy's container is made with so it's never a router: it sits on two networks
/// (the closed one it serves and the proxies' way out, [`code_preview::docker::WAY_OUT`]), and a container starts with
/// IP forwarding on, so the kernel in it would pass packets from one to the other. Code on the
/// closed network has `NET_RAW` and can address a packet to the proxy for anywhere: with
/// forwarding off the proxy only ever answers as itself, on its port. IPv6's is set where this
/// host has IPv6 (the sysctl isn't there without it, and Docker would refuse the container).
pub(crate) fn no_forwarding() -> Vec<String> {
    let mut args = vec!["--sysctl".to_string(), "net.ipv4.ip_forward=0".to_string()];
    if std::path::Path::new("/proc/sys/net/ipv6/conf/all/forwarding").exists() {
        args.extend(["--sysctl".to_string(), "net.ipv6.conf.all.forwarding=0".to_string()]);
    }
    args
}
/// The egress proxy's name on a preview's network.
const EGRESS_ALIAS: &str = "roll-egress";

fn egress_name(preview: &str) -> String {
    format!("roll-previews-egress-{}", preview.trim_start_matches("pv_"))
}

impl Runtime {
    /// The preview's egress proxy running with `hosts` (made again when they changed): on the
    /// preview's network as [`EGRESS_ALIAS`] and on the proxies' own one, its way out
    /// ([`code_preview::docker::WAY_OUT`]).
    /// Remove the preview's egress proxy (its project lists no hosts any more), under the same
    /// lock as making it.
    async fn drop_egress_proxy(&self, preview: &str) {
        let turn = self.egress_making.lock().entry(preview.to_string()).or_default().clone();
        let _turn = turn.lock().await;
        code_preview::docker::remove(&egress_name(preview)).await;
        self.stop_intercepting(preview);
    }

    /// A preview being intercepted: its code trusts its interception CA too (the CA's PEM as a
    /// variable, written to a file and added to the system's bundle before the command runs):
    /// `NODE_EXTRA_CA_CERTS`, and `SSL_CERT_FILE`, `REQUESTS_CA_BUNDLE` and `CURL_CA_BUNDLE` as the
    /// system's bundle plus it, so every other host still verifies as before. A runtime with a
    /// store of its own (Java's keystore) doesn't read these.
    fn trust_intercept_ca(&self, preview: &str, job: &mut code_preview::isolation::Job) {
        let Some(dir) = self.cfg.intercept_dir.as_ref().filter(|_| self.intercepting.lock().contains_key(preview)) else { return };
        let Ok(pem) = std::fs::read_to_string(dir.join(preview).join("ca.pem")) else { return };
        job.env.push(("ROLL_INTERCEPT_CA".into(), pem));
        job.run = format!("{TRUST_INTERCEPT_CA}\n{}", job.run);
    }

    fn stop_intercepting(&self, preview: &str) {
        if let Some((_, h)) = self.intercepting.lock().remove(preview) {
            h.abort();
        }
        if let Some(d) = &self.cfg.intercept_dir {
            let _ = std::fs::remove_dir_all(d.join(preview));
        }
    }

    /// The preview's interception, if it has one and this node intercepts: its socket served (made
    /// again when what it covers changed) and what its egress container needs (the directory to
    /// mount, the hosts, its owner to run as).
    async fn intercepting(&self, preview: &str) -> anyhow::Result<Option<(std::path::PathBuf, String, String)>> {
        let (Some(dir), Some(source)) = (self.cfg.intercept_dir.clone(), self.intercepts.get().cloned()) else { return Ok(None) };
        let p = preview.to_string();
        let Some(i) = tokio::task::spawn_blocking(move || source.of(&p)).await?? else {
            self.stop_intercepting(preview);
            return Ok(None);
        };
        let covered = serde_json::to_string(&i.hosts)?;
        // A new CA with the same hosts is a new listener too: the old one's CA has ended.
        let made = format!("{covered}#{}", i.id);
        let dir = dir.join(preview);
        let user = {
            use std::os::unix::fs::{DirBuilderExt, MetadataExt};
            let fresh = self.intercepting.lock().get(preview).is_none_or(|(c, h)| *c != made || h.is_finished());
            if fresh {
                // The directory stays (a running egress container has it mounted): only its socket
                // is made again.
                if let Some((_, h)) = self.intercepting.lock().remove(preview) {
                    h.abort();
                }
                std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir.join("sock"))?;
                std::fs::write(dir.join("ca.pem"), &i.ca_pem)?;
                let sock = dir.join("sock").join("intercept.sock");
                let _ = std::fs::remove_file(&sock);
                let listener = tokio::net::UnixListener::bind(&sock)?;
                let done = self.intercept_done(preview);
                let (upstream, dial) = match &self.cfg.intercept_private {
                    Some(root) => (crate::intercept::with_root(root)?, crate::intercept::any_dial()),
                    None => (crate::intercept::system_upstream(), crate::intercept::public_dial()),
                };
                let task = tokio::spawn(crate::intercept::listen(listener, crate::intercept::Interceptor::new(i.interception, upstream, dial), done));
                self.intercepting.lock().insert(preview.to_string(), (made.clone(), task.abort_handle()));
            }
            let m = std::fs::metadata(dir.join("sock"))?;
            format!("{}:{}", m.uid(), m.gid())
        };
        Ok(Some((dir, covered, user)))
    }

    /// What hears each intercepted connection of `preview`'s (Docker's socket, the fleet's
    /// proxy): its record's counts and its activity's line.
    fn intercept_done(&self, preview: &str) -> Arc<dyn Fn(String, anyhow::Result<crate::intercept::Served>) + Send + Sync> {
        let engine = self.engine.get().cloned();
        let id = preview.to_string();
        Arc::new(move |host, out| {
            // Its record's counts: requests a key was swapped into, and refusals.
            let (swapped, refused) = match &out {
                Ok(s) => (s.swapped as u64, s.blocked.len() as u64),
                Err(_) => (0, 1),
            };
            if swapped + refused > 0
                && let Some(e) = engine.as_ref().and_then(Weak::upgrade)
            {
                let _ = e.store.update_intercepted(&id, |x| {
                    x.swapped += swapped;
                    x.refused += refused;
                });
            }
            let line = match out {
                Ok(s) if s.blocked.is_empty() && s.swapped == 0 => return,
                Ok(s) if s.blocked.is_empty() => format!("egress to {host}: {} request(s), {} key(s) swapped in", s.requests, s.swapped),
                Ok(s) => format!("egress to {host}: {} request(s), {} key(s) swapped in, refused: {}", s.requests, s.swapped, s.blocked.join("; ")),
                // Its CA ended (a key's bound hosts changed): a converge makes the new one
                // and restarts the services with it.
                Err(e) if format!("{e:#}").contains("interception CA has ended") => {
                    if let Some(e) = engine.as_ref().and_then(Weak::upgrade) {
                        let _ = e.store.update(&id, |row| row.next_at = 0);
                        e.kick();
                    }
                    format!("egress to {}: refused: a key's bound hosts changed; restarting with a new interception certificate", if host.is_empty() { "?" } else { &host })
                }
                Err(e) => format!("egress to {}: refused: {e:#}", if host.is_empty() { "?" } else { &host }),
            };
            if let Some(e) = engine.as_ref().and_then(Weak::upgrade) {
                let _ = e.store.log(&id, &line);
            }
        })
    }

    async fn egress_proxy(&self, preview: &str, network: &str, hosts: &[String]) -> anyhow::Result<()> {
        let hosts: Vec<&String> = hosts.iter().filter(|h| crate::settings::egress_host_ok(h)).take(crate::settings::MAX_EGRESS_HOSTS).collect();
        let turn = self.egress_making.lock().entry(preview.to_string()).or_default().clone();
        let _turn = turn.lock().await;
        // Under the turn: two starts at once make one socket and one listener.
        let intercept = self.intercepting(preview).await?;
        // What it's made with is part of what it is: a proxy made before forwarding was turned
        // off in it is made again.
        let sysctls = no_forwarding();
        // Its way out, part of what it is too: one made on Docker's default network is made again.
        let out = code_preview::docker::way_out(self.cfg.networks).await?;
        let list = serde_json::to_string(&(&hosts, intercept.as_ref().map(|(_, c, _)| c), &sysctls, out))?;
        let digest = format!("{:016x}", list.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3)));
        let name = egress_name(preview);
        let running = code_preview::docker::docker(&["inspect", "-f", "{{.State.Running}} {{index .Config.Labels \"sh.roll.egress\"}}", &name]).await.ok();
        if running.as_deref() == Some(format!("true {digest}").as_str()) {
            return Ok(());
        }
        code_preview::docker::remove(&name).await;
        let mut args: Vec<String> = vec!["run".into(), "-d".into(), "--name".into(), name.clone(), "--network".into(), network.into(), "--network-alias".into(), EGRESS_ALIAS.into()];
        args.extend(["--label".into(), format!("{}=preview", code_preview::docker::LABEL), "--label".into(), format!("sh.roll.egress={digest}")]);
        if let Some(l) = code_preview::docker::home_label() {
            args.extend(["--label".into(), l]);
        }
        args.extend(["--cap-drop".into(), "ALL".into(), "--security-opt".into(), "no-new-privileges".into(), "--read-only".into(), "--tmpfs".into(), "/tmp:rw,size=16m".into()]);
        args.extend(sysctls);
        args.extend(code_preview::docker::limits(128, 0.25));
        // Hosts a placeholder's key is bound to go to rolld's socket: mounted, and the proxy runs as
        // the socket's owner (it can't reach it as a root with no capabilities otherwise).
        if let Some((dir, covered, user)) = &intercept {
            args.extend(["--user".into(), user.clone(), "-v".into(), format!("{}:/roll:ro", dir.join("sock").display()), "--env".into(), format!("INTERCEPT={covered}")]);
        }
        args.extend(["--env".into(), format!("HOSTS={}", serde_json::to_string(&hosts)?), "--env".into(), format!("ROLL_EGRESS_JS={EGRESS_JS}"), self.cfg.screenshot_image.clone(), "sh".into(), "-c".into(), r#"node -e "$ROLL_EGRESS_JS""#.into()]);
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        code_preview::docker::docker(&argv).await?;
        // Its way out: the proxies' own network too, where no container reaches another.
        code_preview::docker::docker(&["network", "connect", out, &name]).await?;
        Ok(())
    }
}

/// What a service's command runs after when its preview is intercepted (`trust_intercept_ca`).
const TRUST_INTERCEPT_CA: &str = r#"if [ -n "$ROLL_INTERCEPT_CA" ]; then printf '%s\n' "$ROLL_INTERCEPT_CA" > /tmp/roll-intercept-ca.pem; b=/tmp/roll-ca-bundle.pem; : > "$b"; for f in /etc/ssl/certs/ca-certificates.crt /etc/pki/tls/certs/ca-bundle.crt /etc/ssl/cert.pem; do if [ -r "$f" ]; then cat "$f" >> "$b"; break; fi; done; cat /tmp/roll-intercept-ca.pem >> "$b"; export NODE_EXTRA_CA_CERTS=/tmp/roll-intercept-ca.pem SSL_CERT_FILE="$b" REQUESTS_CA_BUNDLE="$b" CURL_CA_BUNDLE="$b"; fi"#;

pub(crate) use code_preview::docker::used_subnets;

impl Runtime {
    /// The preview's own network on this node, made if it isn't there (docs/previews.md, "A
    /// network of its own"): `closed` with no route out. `None` where the isolation makes none.
    async fn network(&self, preview: &str, closed: bool) -> anyhow::Result<Option<code_preview::isolation::Network>> {
        if self.iso.name() != "docker" {
            return self.iso.network(preview, closed).await;
        }
        code_preview::docker::preview_network(preview, self.cfg.networks, closed).await.map(Some)
    }

    /// The preview has no container left on this node (its last service went, or it moved to
    /// another node): its egress proxy goes, then its network. On the fleet what the nodes'
    /// proxy kept of it goes (what it refused, as Docker's proxy's log does, and its
    /// interception).
    async fn drop_network(&self, preview: &str) {
        if self.iso.name() == "docker" {
            code_preview::docker::remove(&egress_name(preview)).await;
            self.egress_making.lock().remove(preview);
        } else {
            self.fleet_refused.lock().remove(preview);
            self.fleet_interceptors.lock().remove(preview);
        }
        self.iso.remove_network(preview).await;
    }

    /// One pass over the running services' own disks (the tick's): one past the bound is
    /// stopped, and its preview's activity says why. Nothing where a quota holds them
    /// ([`Isolation::over_disk`]).
    pub async fn bound_disks(&self) {
        let max = self.cfg.service_disk_max_bytes;
        if max == 0 {
            return;
        }
        let running: Vec<((String, String), Arc<Live>)> = self.live.lock().iter().filter(|(_, l)| matches!(*l.phase.borrow(), Phase::Running { .. })).map(|(k, l)| (k.clone(), l.clone())).collect();
        for ((preview, service), live) in running {
            let Some(name) = live.container.lock().clone() else { continue };
            let Some(bytes) = self.iso.over_disk(&name, max).await else { continue };
            let why = format!("it wrote {} MiB to its container's own disk, more than a preview's service may ({} MiB); roll stopped it", bytes >> 20, max >> 20);
            self.stop_over_disk(&preview, &service, &live, &name, why).await;
        }
    }

    /// Stop a running service whose container wrote past its disk's bound: failed, saying why.
    /// Its next visit starts it again with an empty layer.
    async fn stop_over_disk(&self, preview: &str, service: &str, live: &Live, name: &str, why: String) {
        let _turn = live.lifecycle.lock().await;
        // Another container since it was measured (a redeploy, a wake): not this one's bytes.
        if live.container.lock().as_deref() != Some(name) {
            return;
        }
        live.stops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        live.container.lock().take();
        let out = self.iso.logs_tail(name, KEEP_LINES).await;
        self.iso.release(name).await;
        self.keep_output(preview, service, live, false, &out).await;
        let ran = live.started.lock().take().map(|t| t.elapsed().as_millis() as i64).unwrap_or(0);
        warn!(%preview, %service, %why, "preview service over its disk's bound; stopped");
        live.phase.send_replace(Phase::Failed(why.clone()));
        if let Ok(e) = self.engine() {
            e.observed(preview, service, ServiceState::Failed, Some(why), ran).await;
        }
    }
}

/// The other pages a screenshot run took: what it said about each (`[{path, errors}]`, in order)
/// and their PNGs, one line each. Only paths that were asked for, each once.
/// How long a browser task's results may take to come back once its run has ended.
const BROWSE_AFTER: Duration = Duration::from_secs(300);
/// The most a browser task hands back, its files as they are: the first page and its phone
/// width, ten more pages and ten crops at their caps (27 MiB), what the pages said and served
/// (19 MiB), with room to spare. Docker's bound ([`SHOT_OUTPUT_MAX`]) is for base64 lines and a
/// flows' run's forty pages, which no browser task takes.
const BROWSE_MAX: u64 = 64 << 20;

/// A browser task's run's key, ended when the run is ([`crate::store::Store::end_browser_key`]):
/// on every way out of the run, a caller that gives up on it included.
struct RunKey {
    store: Arc<Store>,
    key: String,
}

impl Drop for RunKey {
    fn drop(&mut self) {
        self.store.end_browser_key(&self.key);
    }
}

/// The cookie a browser task's run comes in with ([`crate::store::Store::browser_key`]).
fn browser_cookie(preview: &str) -> String {
    format!("roll_browser_{preview}")
}

/// A browser task's files as the lines Docker's run writes ([`read_shot`]): a PNG as base64, what
/// the driver said as it is (one line: anything else isn't the driver's), nothing for a file that
/// isn't there.
fn browsed_lines(files: &[(String, Vec<u8>)], pages: usize) -> String {
    use base64::Engine as _;
    let file = |name: &str| files.iter().find(|(n, _)| n == name).map(|(_, d)| d.as_slice());
    let png = |name: &str| file(name).map(|d| base64::engine::general_purpose::STANDARD.encode(d)).unwrap_or_default();
    let said = |name: &str| file(name).and_then(|d| std::str::from_utf8(d).ok()).map(str::trim_end).filter(|t| !t.contains('\n')).unwrap_or_default().to_string();
    let mut lines = vec![png("s.png"), said("s.png.json"), png("s.png.phone.png"), said("s.png.pages.json")];
    lines.extend((0..pages).map(|n| png(&format!("s.png.{n}.png"))));
    lines.push(said("s.png.crops.json"));
    lines.extend((0..10).map(|n| png(&format!("s.png.crop.{n}.png"))));
    lines.extend([said("s.png.bodies.json"), said("s.png.coverage.json"), said("s.png.recordings.json")]);
    lines.join("\n")
}

/// What Chromium's screenshot run is asked for, as `shot.js` reads it: its variables (but where
/// its files are, which is its caller's), the pages it takes and those cut, the notes' crops, and
/// how long it may take.
struct ChromiumAsk<'a> {
    env: Vec<(&'static str, String)>,
    pages: Vec<&'a String>,
    cut: Vec<String>,
    crops: Vec<serde_json::Value>,
    within: Duration,
}

fn chromium_ask(opts: &crate::ports::ShotOptions) -> anyhow::Result<ChromiumAsk<'_>> {
    let mut env: Vec<(&'static str, String)> = Vec::new();
    let (pages, cut) = shot_pages(opts);
    env.push(("PAGES", serde_json::to_string(&pages)?));
    let hide: Vec<&String> = opts.hide.iter().filter(|s| crate::settings::selector_ok(s)).take(crate::settings::MAX_HIDE).collect();
    env.push(("HIDE", serde_json::to_string(&hide)?));
    if let Some(path) = opts.openapi.as_deref().filter(|p| crate::settings::page_path_ok(p)) {
        env.push(("OPENAPI", path.to_string()));
    }
    // Each state's page and steps, by name (`shot.js` reaches them before the capture).
    let states: std::collections::BTreeMap<&str, serde_json::Value> =
        opts.states
            .iter()
            .filter(|s| crate::settings::state_name_ok(&s.name) && crate::settings::page_path_ok(&s.page) && s.steps.len() <= crate::settings::MAX_STEPS && s.steps.iter().all(crate::settings::step_ok))
            .map(|s| (s.name.as_str(), serde_json::json!({ "page": s.page, "steps": s.steps })))
            .collect();
    if !states.is_empty() {
        env.push(("STATES", serde_json::to_string(&states)?));
    }
    // Each flow's page and steps, by name, up to the first it can't replay and why
    // (`shot.js` replays them to each checkpoint).
    let flows = flows_env(opts);
    if !flows.is_empty() {
        env.push(("FLOWS", serde_json::to_string(&flows)?));
    }
    // Each mode's emulation, by name (`shot.js` takes the first page in it).
    let modes: std::collections::BTreeMap<&str, &crate::settings::ModeRule> = opts.modes.iter().map(|m| (m.name.as_str(), m)).collect();
    if !modes.is_empty() {
        env.push(("MODES", serde_json::to_string(&modes)?));
    }
    let endpoints: Vec<&String> = opts.endpoints.iter().filter(|p| crate::settings::page_path_ok(p)).take(crate::settings::MAX_ENDPOINTS).collect();
    if !endpoints.is_empty() {
        env.push(("ENDPOINTS", serde_json::to_string(&endpoints)?));
    }
    let crops = crops_env(&opts.crops);
    if !crops.is_empty() {
        env.push(("CROPS", serde_json::to_string(&crops)?));
    }
    if opts.pages_only {
        env.push(("PAGES_ONLY", "1".to_string()));
    }
    // Main's flows' run: what each flow's page ran, by its scripts' source maps.
    if opts.coverage && opts.pages_only && !flows.is_empty() {
        env.push(("COVERAGE", "1".to_string()));
    }
    // Every Chromium flows' run records its pages, as a person's page is recorded (main's
    // too, so both sides' pages run the same); only one that may keep them hands back its
    // failed flows' recordings.
    if opts.pages_only && !flows.is_empty() {
        env.push(("ROLL_RECORDER_JS", RECORDER_JS.to_string()));
        if opts.record {
            env.push(("RECORD", "1".to_string()));
        }
    }
    // Each other page is taken and checked too (accessibility, links up to 20 s, SEO, words).
    // A page state's steps take up to about 25 s more.
    // A flow's checkpoint replays its steps, up to 20 s.
    let state_pages = pages.iter().filter(|p| crate::settings::state_entry(p).is_some() || crate::flows::flow_entry(p).is_some()).count() as u64;
    // A crop loads its page again: about 15 s each.
    let within = Duration::from_secs(90 + 30 * pages.len() as u64 + 25 * state_pages + 15 * crops.len() as u64 + if endpoints.is_empty() { 0 } else { 25 });
    // A flows' run ends by its screenshot run's flows' time too.
    let within = opts.within_ms.map_or(within, |ms| within.min(Duration::from_millis(ms)));
    Ok(ChromiumAsk { env, pages, cut, crops, within })
}

/// What Chromium's screenshot run wrote, read back: its PNG on the first line, the timings (if
/// the command wrote them) on the second, the phone-width PNG (if it took one) on the third, then
/// the other pages (what each said, and their PNGs a line each), the notes' crops, what the pages
/// served, a flows' run's coverage and its recordings. Every line is the preview's code's to
/// forge: each is bounded and only what was asked for is taken.
fn read_shot(out: &str, opts: &crate::ports::ShotOptions, ask: &ChromiumAsk<'_>, container_ms: u64) -> anyhow::Result<crate::ports::Shot> {
    use base64::Engine as _;
    let mut lines = out.split('\n');
    // The report lines are the page's to forge: one too long to be ours reads as nothing.
    fn report(l: Option<&str>) -> &str {
        l.filter(|l| l.len() <= SHOT_REPORT_MAX).unwrap_or("")
    }
    let (b64, speed, phone) = (lines.next().unwrap_or(""), report(lines.next()), lines.next().unwrap_or(""));
    // What its pages said: a flows' run's every checkpoint may say more.
    let said = lines.next().filter(|l| l.len() <= said_max(opts)).unwrap_or("");
    let b64e = base64::engine::general_purpose::STANDARD;
    let png = b64e.decode(b64.trim()).map_err(|e| anyhow::anyhow!("the screenshot isn't a PNG: {e}"))?;
    anyhow::ensure!(png.starts_with(b"\x89PNG") && png.len() <= SCREENSHOT_MAX, "the screenshot isn't a PNG of at most {SCREENSHOT_MAX} bytes");
    let phone = b64e.decode(phone.trim()).ok().filter(|p| p.starts_with(b"\x89PNG") && p.len() <= SCREENSHOT_MAX);
    // A line for each page it may take, then what the crops said and their PNGs.
    let page_lines: Vec<&str> = lines.by_ref().take(pages_budget(opts)).collect();
    let crops_said = report(lines.next());
    let crop_lines: Vec<&str> = lines.by_ref().take(10).collect();
    let bodies = served_bodies(lines.next());
    let asked: Vec<&str> = ask.crops.iter().filter_map(|c| c["note"].as_str()).collect();
    let coverage = lines.next();
    let recordings = if opts.record { lines.next().map(crate::recording::flow_takes).unwrap_or_default() } else { Vec::new() };
    Ok(crate::ports::Shot {
        png,
        speed: crate::PageSpeed::parse(speed),
        health: crate::PageHealth::parse(speed),
        a11y: crate::PageA11y::parse(speed),
        text: crate::page_text(speed),
        links: crate::PageLinks::parse(speed),
        api: crate::openapi::lines(speed),
        phone,
        pages: page_shots(&ask.pages, said, page_lines.into_iter()),
        crops: note_crops(&asked, crops_said, crop_lines.into_iter()),
        bodies,
        // What `shot.js` said of the sign-in (its own words, never the page's), one line.
        login: serde_json::from_str::<serde_json::Value>(speed).ok().and_then(|v| v["login"].as_str().map(|s| s.chars().take(200).collect())),
        skipped: crate::Skipped { pages: ask.cut.clone(), ..Default::default() },
        container_ms,
        coverage: if opts.coverage { coverage.map(crate::coverage::from_browser).unwrap_or_default() } else { Vec::new() },
        recordings,
    })
}

/// Each flow's page and steps a flows' run replays, by name, up to the first it can't replay and
/// why: only what roll checks (a name, a page path, bounded steps in roll's grammar).
fn flows_env(opts: &crate::ports::ShotOptions) -> std::collections::BTreeMap<&str, serde_json::Value> {
    opts.flows
        .iter()
        .filter(|f| crate::settings::state_name_ok(&f.name) && crate::settings::page_path_ok(&f.page) && f.steps.len() <= crate::flows::MAX_FLOW_STEPS && f.steps.iter().all(crate::flows::FlowStep::ok))
        .map(|f| (f.name.as_str(), serde_json::json!({ "page": f.page, "steps": f.steps, "stop": f.stop })))
        .collect()
}

/// How many pages a screenshot run takes: 10 (`settings::MAX_PAGES`), or a flows' run's every
/// checkpoint (`flows::RUN_PAGES`: its share of a project's flows, none ever cut).
/// `shot.js` takes the same.
pub fn pages_budget(opts: &crate::ports::ShotOptions) -> usize {
    if opts.pages_only { crate::flows::RUN_PAGES } else { crate::settings::MAX_PAGES }
}

/// The pages a screenshot run takes of those `opts` asks for (the ones roll checks), and those
/// past its [`pages_budget`]: said (`skipped`), never dropped quietly.
pub fn shot_pages(opts: &crate::ports::ShotOptions) -> (Vec<&String>, Vec<String>) {
    let wanted: Vec<&String> = opts
        .pages
        .iter()
        .filter(|p| crate::settings::page_path_ok(p) || crate::settings::width_entry(p).is_some() || crate::settings::state_entry(p).is_some() || crate::flows::flow_entry(p).is_some() || crate::settings::mode_entry(p).is_some())
        .collect();
    let cut = wanted.iter().skip(pages_budget(opts)).map(|p| p.to_string()).collect();
    (wanted.into_iter().take(pages_budget(opts)).collect(), cut)
}

fn page_shots<'a>(asked: &[&String], said: &str, pngs: impl Iterator<Item = &'a str>) -> Vec<crate::ports::PageShot> {
    use base64::Engine as _;
    #[derive(serde::Deserialize)]
    struct Said {
        path: String,
        #[serde(default)]
        errors: u32,
        #[serde(default)]
        a11y: Option<serde_json::Value>,
        #[serde(default)]
        seo: Option<serde_json::Value>,
        #[serde(default)]
        links: Option<serde_json::Value>,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        unstable: bool,
        #[serde(default)]
        step: Option<String>,
        #[serde(default)]
        step_at: Option<u32>,
        #[serde(default)]
        timing: bool,
        #[serde(default)]
        sent_elsewhere: Vec<String>,
        #[serde(default)]
        signin: bool,
        #[serde(default)]
        step_ms: Option<f64>,
    }
    let said: Vec<Said> = serde_json::from_str(said.trim()).unwrap_or_default();
    let mut out: Vec<crate::ports::PageShot> = Vec::new();
    for (s, b64) in said.into_iter().zip(pngs).take(asked.len()) {
        let Ok(png) = base64::engine::general_purpose::STANDARD.decode(b64.trim()) else { continue };
        if png.starts_with(b"\x89PNG") && png.len() <= SCREENSHOT_MAX && asked.iter().any(|a| **a == s.path) && !out.iter().any(|p| p.path == s.path) {
            // A flow's step its replay failed at: one of its 30, only with what it said.
            let step_at = s.step_at.filter(|n| (1..=crate::flows::MAX_FLOW_STEPS as u32).contains(n)).filter(|_| s.step.is_some());
            // Read as the first page's are (the same bounds), from what this page's run wrote.
            let report = crate::PageReport {
                a11y: s.a11y.and_then(|a| crate::PageA11y::parse(&serde_json::json!({ "a11y": a, "seo": s.seo }).to_string())),
                links: s.links.and_then(|l| crate::PageLinks::parse(&serde_json::json!({ "links": l }).to_string())),
                text: s.text.and_then(|t| crate::page_text(&serde_json::json!({ "text": t }).to_string())),
                unstable: s.unstable,
                // A state's step that found nothing (the page's own words in it: one bounded line).
                step: s.step.map(|t| t.chars().filter(|c| !c.is_control()).take(crate::flows::WHY_MAX).collect()),
                // Its failure was timing (as the browser saw the page): only with one.
                timing: s.timing && step_at.is_some(),
                // It failed at a page that asked to sign in: only with a failure.
                signin: s.signin && step_at.is_some(),
                step_at,
                retried: None,
                // Hosts the browser saw it write to (a host name's characters only), 5 at most.
                sent_elsewhere: s.sent_elsewhere.into_iter().filter(|h| !h.is_empty() && h.len() <= 253 && h.bytes().all(|b| b.is_ascii_alphanumeric() || b"-.:[]_".contains(&b))).take(5).collect(),
                // The page's own number: one that could be a time (a minute at most).
                step_ms: s.step_ms.filter(|m| m.is_finite() && (0.0..=60_000.0).contains(m)).map(|m| m.round() as u32),
                play: None,
                play_error: None,
                play_step: None,
                flow: None,
            };
            out.push(crate::ports::PageShot { path: s.path, png, errors: s.errors.min(10_000), report });
        }
    }
    out
}

/// Middleware for the API listener: requests for a preview service's host go to it, the rest
/// pass through.
pub async fn route(State(rt): State<Arc<Runtime>>, req: Request, next: Next) -> Response {
    if let Some(label) = oauth_host(&rt, &req) {
        return oauth_callback(&rt, &label, &req);
    }
    match named(&rt, &req) {
        Ok(Some((preview, service))) => serve_named(rt, preview, service, req).await,
        Err(e) => unread_host(&e),
        Ok(None) => match gone_host(&rt, &req) {
            Some(g) => gone(&rt, g, req).await,
            None => next.run(req).await,
        },
    }
}

/// The label of a project's OAuth callback host under roll's preview domain
/// (`oauth--<project>`, [`crate::oauth`]) a request names, if it names one.
fn oauth_host(rt: &Runtime, req: &Request) -> Option<String> {
    let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).map(str::to_string).or_else(|| req.uri().host().map(str::to_string))?;
    let host = host.rsplit_once(':').filter(|(_, p)| p.bytes().all(|b| b.is_ascii_digit())).map_or(host.as_str(), |(h, _)| h);
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let label = host.strip_suffix(&rt.cfg.domain)?.strip_suffix('.')?;
    (label.starts_with(crate::oauth::LABEL_PREFIX) && !label.contains('.')).then(|| label.to_string())
}

/// A provider's answer on a project's callback host: on to the preview whose redirect started the
/// sign-in, at its own host (read by the signed preview id, never from the request), or a plain
/// 400 saying why, never a redirect. Nothing else is served there.
fn oauth_callback(rt: &Runtime, label: &str, req: &Request) -> Response {
    if req.uri().path() != crate::oauth::CALLBACK_PATH {
        return no_preview();
    }
    let answer = match req.method() {
        &axum::http::Method::GET | &axum::http::Method::HEAD => crate::oauth::callback(&rt.store, label, req.uri().query()),
        _ => Err("roll takes a provider's answer in the URL only: ask the provider for response_mode=query (not form_post).".into()),
    };
    let mut r = match answer.map(|to| HeaderValue::from_str(&to)) {
        Ok(Ok(to)) => {
            let mut r = StatusCode::FOUND.into_response();
            r.headers_mut().insert(header::LOCATION, to);
            r
        }
        Ok(Err(_)) => roll_page(StatusCode::BAD_REQUEST, "This sign-in can't go on", "<p>The provider's answer can't be handed on as a URL.</p>"),
        Err(why) => roll_page(StatusCode::BAD_REQUEST, "This sign-in can't go on", &format!("<p>{}</p>", escape(&why))),
    };
    // The provider's code is in the URL: kept out of caches and of the next page's Referer.
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r.headers_mut().insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    r.headers_mut().insert(header::HeaderName::from_static("x-robots-tag"), header::HeaderValue::from_static("noindex"));
    r
}

/// A trusted preview's redirect to a provider's authorize URL naming the project's callback: its
/// `state` swapped for roll's signed wrapper ([`crate::oauth::wrap_redirect`]). Nothing else in
/// the answer changes, and any other answer, or a fork's, passes as it came.
fn oauth_wrap(rt: &Runtime, preview: &str, service: &str, resp: &mut Response) {
    if !resp.status().is_redirection() {
        return;
    }
    let Some(location) = resp.headers().get(header::LOCATION).and_then(|l| l.to_str().ok()) else { return };
    if let Some(to) = crate::oauth::wrap_redirect(&rt.store, &rt.cfg.domain, preview, service, location).and_then(|to| HeaderValue::from_str(&to).ok()) {
        resp.headers_mut().insert(header::LOCATION, to);
    }
}

/// A sign-in a trusted preview's page starts in the browser (a single-page app's authorize URL):
/// a 302 to the authorize URL in `?to=`, its `state` wrapped as [`oauth_wrap`] wraps a service's
/// redirect ([`crate::oauth::start_for`]), or a plain 400 saying why, never a `Location`. The
/// caller is through the preview's gate already, and comes from the preview's own page
/// ([`crate::oauth::from_own_page`]).
fn oauth_start(rt: &Runtime, preview: &str, service: &str, req: &Request) -> Response {
    let answer = (|| {
        if !matches!(req.method(), &axum::http::Method::GET | &axum::http::Method::HEAD) {
            return Err("Send the browser here with a GET.".to_string());
        }
        if !crate::oauth::from_own_page(req.headers()) {
            return Err("Start the sign-in from the preview's own page.".to_string());
        }
        let to = crate::oauth::start_for(&rt.store, &rt.cfg.domain, rt.cfg.scheme == "http", preview, service, req.uri().query())?;
        HeaderValue::from_str(&to).map_err(|_| "to can't be sent on as a URL.".to_string())
    })();
    let mut r = match answer {
        Ok(to) => {
            let mut r = StatusCode::FOUND.into_response();
            r.headers_mut().insert(header::LOCATION, to);
            r
        }
        Err(why) => roll_page(StatusCode::BAD_REQUEST, "This sign-in can't start", &format!("<p>{}</p>", escape(&why))),
    };
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r.headers_mut().insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    r
}

/// The earlier push a request's host was, if its preview no longer keeps it.
fn gone_host(rt: &Runtime, req: &Request) -> Option<crate::store::GonePush> {
    let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).map(str::to_string).or_else(|| req.uri().host().map(str::to_string))?;
    rt.gone_for_host(&host)
}

/// An earlier push its preview no longer keeps: a page saying so (410), with the way to the
/// current one, rather than a 404 that reads as a broken preview. It names no more than the link
/// did (the service and its push), and the current link is the preview's own, behind its gate.
/// A trusted, private preview's page also starts it again on demand ([`START_PUSH_PATH`]): a GET
/// through the preview's own gate (where the link's token or roll's sign-in sets its cookie) is a
/// page that asks, and only its own form's POST (this host's origin), from a visitor in by the
/// link's cookie or a session of a person signed in to roll (not a share link, not the CI
/// bypass), starts it, at most once a minute a preview. A link scanner or another site's link
/// changes nothing.
async fn gone(rt: &Arc<Runtime>, g: crate::store::GonePush, mut req: Request) -> Response {
    let trusted = rt.store.row(&g.preview).is_ok_and(|r| r.trusted);
    let private = rt.store.access(&g.preview).ok().flatten().is_some_and(|a| a.required());
    let startable = trusted && private;
    if req.uri().path() == START_PUSH_PATH && startable {
        if let Some(r) = rt.gate(&g.preview, &g.service, &mut req).await {
            return r;
        }
        if req.extensions().get::<ThroughRoll>().is_none() {
            return roll_page(StatusCode::FORBIDDEN, "This push can't start again from here", "<p>Open the preview's own link first: a share link doesn't start its earlier pushes.</p>");
        }
        if req.method() == axum::http::Method::GET {
            return roll_page(StatusCode::OK, "Start this push again?", &format!("<p>It runs on the preview's data now, and the oldest push of <code>{}</code> it keeps goes in its place.</p><form method=\"post\" action=\"{START_PUSH_PATH}\"><button type=\"submit\">Start it</button></form>", escape(&g.service)));
        }
        let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("").to_string();
        let origin = req.headers().get(header::ORIGIN).and_then(|h| h.to_str().ok()).unwrap_or("");
        if req.method() != axum::http::Method::POST || origin.split_once("://").map(|(_, h)| h) != Some(host.as_str()) {
            return (StatusCode::FORBIDDEN, "started from this page's own form only").into_response();
        }
        let Ok(engine) = rt.engine() else { return (StatusCode::SERVICE_UNAVAILABLE, "try again").into_response() };
        return match engine.restart_push(&g, "a visitor", "from its link").await {
            Ok(_) => {
                let mut r = StatusCode::SEE_OTHER.into_response();
                r.headers_mut().insert(header::LOCATION, HeaderValue::from_static("/"));
                r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                r
            }
            Err(e) => roll_page(StatusCode::CONFLICT, "This push can't start again", &format!("<p>{}</p>", escape(&e.to_string()))),
        };
    }
    let short: String = g.revision.strip_prefix("cs_").unwrap_or(&g.revision).chars().take(10).collect();
    let now = g.current_url.as_ref().map_or_else(|| "<p>The preview no longer runs this service.</p>".to_string(), |u| format!("<p><a href=\"{}\">Open the latest push</a>.</p>", escape(u)));
    // The link's own query rides along: a token it carried lets its visitor in to start it.
    let query = req.uri().query().map(|q| format!("?{q}")).unwrap_or_default();
    let again = if startable { format!("<p><a href=\"{START_PUSH_PATH}{}\">Start this push again</a>.</p>", escape(&query)) } else { String::new() };
    let mut r = roll_page(
        StatusCode::GONE,
        "This push isn't kept any more",
        &format!("<p>This link was <code>{}</code> at an earlier push (<code>{}</code>). A preview keeps the last {} pushes of each service; this one was replaced since.</p>{now}{again}", escape(&g.service), escape(&short), crate::store::PINNED_KEEP),
    );
    r.headers_mut().insert(header::HeaderName::from_static("x-robots-tag"), header::HeaderValue::from_static("noindex"));
    r
}

/// A request roll apps' ingress hands on (a name under a project's own preview domain that no
/// `pv-` environment holds): the preview service it names, or a 404.
pub async fn serve_host(rt: Arc<Runtime>, req: Request) -> Response {
    match named(&rt, &req) {
        Ok(Some((preview, service))) => serve_named(rt, preview, service, req).await,
        Err(e) => unread_host(&e),
        Ok(None) => match gone_host(&rt, &req) {
            Some(g) => gone(&rt, g, req).await,
            None => no_preview(),
        },
    }
}

/// The preview and service a request's Host names.
fn named(rt: &Runtime, req: &Request) -> crate::Result<Option<(String, String)>> {
    let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).map(str::to_string).or_else(|| req.uri().host().map(str::to_string));
    Ok(host.map(|h| rt.service_for_host(&h)).transpose()?.flatten())
}

/// What a host names can't be told just now.
fn unread_host(e: &crate::Error) -> Response {
    tracing::warn!(error = %e, "looking a preview's host up");
    let mut r = roll_page(StatusCode::SERVICE_UNAVAILABLE, "Try again in a moment", "<p>roll can't look this preview up just now.</p>");
    r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("3"));
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

async fn serve_named(rt: Arc<Runtime>, preview: String, service: String, req: Request) -> Response {
    if let Some(no) = roll_cluster::kept_for_nodes(&req) {
        return no;
    }
    // A deleted preview's hosts, until its rows go: the 404 of a host that names nothing, before
    // its gate too (a 401 would say a private one was there).
    if rt.store.row(&preview).is_ok_and(|r| r.desired == crate::Desired::Deleted) {
        return no_preview();
    }
    // Let in by the node that took it, which answers the visitor: proxied here as it decided,
    // never gated (its gate took roll's cookies off) or wrapped again.
    if let Some((service, feedback)) = let_in_elsewhere(&req, &preview) {
        return held(&rt, preview, service, req, feedback).await;
    }
    let mut resp = serve(rt.clone(), preview.clone(), service.clone(), req).await;
    oauth_wrap(&rt, &preview, &service, &mut resp);
    // Kept out of search engines, whatever the service says (as Vercel's previews are): a public
    // preview, a share link or an earlier push's URL is never what a search should land on.
    resp.headers_mut().insert(header::HeaderName::from_static("x-robots-tag"), header::HeaderValue::from_static("noindex"));
    if let Some(csp) = fork_policy(&rt, &preview) {
        resp.headers_mut().append(header::CONTENT_SECURITY_POLICY, csp);
    }
    resp
}

/// A fork's preview (code from someone who can't push, that a writer approved to run on the
/// repo's data): its pages may load from and send to only the preview's own hosts, so its code
/// can't carry what a reviewer's page shows to another site from their browser (its server's
/// reach is `egress_forks`'). Inline scripts, `eval`, `data:` and `blob:` stay allowed, so its
/// pages run as they did; a policy of the page's own still applies too (a browser keeps both).
/// A navigation away isn't something a policy can stop.
fn fork_policy(rt: &Runtime, preview: &str) -> Option<HeaderValue> {
    match rt.store.row(preview) {
        Ok(r) if r.trusted => return None,
        Err(crate::Error::NotFound(_)) => return None,
        // (Whose it is can't be told: as a fork's.)
        Ok(_) | Err(_) => {}
    }
    let own = rt.service_origins(preview).join(" ");
    HeaderValue::from_str(&format!("default-src 'self' {own} 'unsafe-inline' 'unsafe-eval' data: blob:; form-action 'self' {own}; base-uri 'self'")).ok()
}

/// roll's word on an answer its proxy served on a preview's own host (docs/previews.md, "One row a
/// request"): `Server-Timing: roll;desc="<id>"`, the id of the request's line ([`RequestLine::id`],
/// random), so the page's browser can say which line its timing of the request is; and
/// `Timing-Allow-Origin` naming the preview's own hosts (`own`, never `*`), so a page on one of
/// them reads that and the phases of its requests to the others. Both appended: an app's own
/// `Server-Timing` and `Timing-Allow-Origin` stay as it sent them, but any `roll` entry of its own
/// (an app could echo another visitor's line's id, and the page show that visitor's line): only
/// roll's reaches the browser.
///
/// [`RequestLine::id`]: crate::RequestLine::id
fn timed_by_roll(headers: &mut axum::http::HeaderMap, id: &str, own: &[String]) {
    let name = HeaderName::from_static("server-timing");
    let app: Vec<HeaderValue> = headers.get_all(&name).iter().cloned().collect();
    if app.iter().any(|v| server_timing_entries(v.as_bytes()).iter().any(|e| roll_entry(e))) {
        headers.remove(&name);
        for v in app {
            let kept: Vec<&[u8]> = server_timing_entries(v.as_bytes()).into_iter().filter(|e| !roll_entry(e)).collect();
            if let Ok(v) = HeaderValue::from_bytes(&kept.join(&b", "[..])) && !kept.is_empty() {
                headers.append(name.clone(), v);
            }
        }
    }
    if let Ok(v) = HeaderValue::from_str(&format!("roll;desc=\"{id}\"")) {
        headers.append(HeaderName::from_static("server-timing"), v);
    }
    if !own.is_empty()
        && let Ok(v) = HeaderValue::from_str(&own.join(", "))
    {
        headers.append(HeaderName::from_static("timing-allow-origin"), v);
    }
}

/// A `Server-Timing` value's entries (split at commas outside quoted strings), each trimmed.
fn server_timing_entries(v: &[u8]) -> Vec<&[u8]> {
    let (mut out, mut from, mut quoted, mut escaped) = (Vec::new(), 0, false, false);
    for (i, b) in v.iter().enumerate() {
        match (*b, quoted, escaped) {
            (_, true, true) => escaped = false,
            (b'\\', true, false) => escaped = true,
            (b'"', _, false) => quoted = !quoted,
            (b',', false, _) => {
                out.push(v[from..i].trim_ascii());
                from = i + 1;
            }
            _ => {}
        }
    }
    out.push(v[from..].trim_ascii());
    out.retain(|e| !e.is_empty());
    out
}

/// Whether a `Server-Timing` entry is named `roll` (in any case).
fn roll_entry(e: &[u8]) -> bool {
    e.split(|b| *b == b';').next().is_some_and(|n| n.trim_ascii().eq_ignore_ascii_case(b"roll"))
}

/// A URL's scheme and host (and port), when it's a plain one.
pub(crate) fn origin_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    let plain = matches!(scheme, "http" | "https") && !host.is_empty() && host.bytes().all(|b| b.is_ascii_alphanumeric() || b"-.:".contains(&b));
    plain.then(|| format!("{scheme}://{host}"))
}

/// A request for a preview's service: through its gate, then to the service.
async fn serve(rt: Arc<Runtime>, preview: String, service: String, mut req: Request) -> Response {
    // The team's own snapshots: by the project's bypass secret only, whatever the preview's
    // access (a public preview's too), never through its gate.
    if req.uri().path() == SNAPSHOT_PATH {
        return rt.snapshot(&preview, req).await;
    }
    if let Some(r) = rt.gate(&preview, &service, &mut req).await {
        return r;
    }
    // A sign-in the page starts in the browser: roll's, never the service's to answer.
    if req.uri().path() == crate::oauth::START_PATH {
        return oauth_start(&rt, &preview, &service, &req);
    }
    // The feedback button: its script, and pages (a browser's GET for HTML) that load it.
    let target = rt.feedback_target(&preview, &req);
    // The link's token is roll's: the app never sees it, whichever way they came in. Nor a share
    // link's: the preview's code (a fork's too) never holds a working outside link. Nor the mark
    // that their access was handed on to the preview's other hosts, nor a session's. By the old
    // names too, which browsers still send until they end.
    for name in [format!("roll_access_{preview}"), format!("roll_share_{preview}"), pass_cookie(&preview), crate::visit::cookie(&preview)] {
        take_cookies(&mut req, &rt.host_only(name.clone()));
        take_cookies(&mut req, &name);
    }
    if rt.cfg.scheme == "https" {
        for old in [own_cookie(&preview), format!("{FLAGS_COOKIE}_{preview}"), FLAGS_COOKIE.to_string(), SKEW_COOKIE.to_string()] {
            take_cookies(&mut req, &old);
        }
    }
    // Whose requests these are, for a note they may leave (a visitor with the button only): the
    // id of their visit, which the app never sees either. A page load without one starts one.
    let own_name = rt.host_only(own_cookie(&preview));
    let known = OwnVisit::of(&own_name, &mut req).filter(|_| target.is_some());
    let started = (known.is_none() && target.is_some() && req.method() == axum::http::Method::GET && is_page_load(&req)).then(OwnVisit::new);
    let own = known.or_else(|| started.as_ref().map(|(_, kept)| kept.clone()));
    if let Some(own) = &own {
        req.extensions_mut().insert(own.clone());
    }
    // A reviewer's own flags (the toolbar's cookie): what the project's rule names, as a header,
    // and only that (a header a visitor sent is dropped).
    let chosen = take_cookies(&mut req, &rt.host_only(format!("{FLAGS_COOKIE}_{preview}"))).pop();
    req.headers_mut().remove(FLAGS_HEADER);
    if let Some(h) = chosen.and_then(|c| rt.flags_header(&preview, &c)).and_then(|h| HeaderValue::from_str(&h).ok()) {
        req.headers_mut().insert(FLAGS_HEADER, h);
    }
    if req.uri().path() == FEEDBACK_PATH
        && let Some(t) = &target
    {
        // "Attach my screen" on a trusted preview's pages only: the capture runs in the page, so
        // a fork's code would be the one taking it (the upload refuses it too).
        let own_screen = rt.store.row(&preview).is_ok_and(|r| r.trusted);
        let (record, draft) = (rt.store.keeps_recordings(), rt.store.keeps_drafts());
        let canvas = rt.store.row(&preview).and_then(|r| rt.store.settings(&r.project_id)).is_ok_and(|s| s.replay_canvas);
        // A signed-in team visitor's sessions, where the project keeps them.
        let sessions = match (req.extensions().get::<SignedIn>(), rt.engine(), rt.store.row(&preview)) {
            (Some(_), Ok(e), Ok(r)) => e.session_days(&r).ok().flatten(),
            _ => None,
        };
        return match t {
            Feedback::Team(url) => feedback_script(url, false, own_screen, record.then_some(sessions.unwrap_or(0)), canvas, draft, &rt.flags_of(&preview), &rt.host_only(format!("{FLAGS_COOKIE}_{preview}"))),
            Feedback::Guest(_) => feedback_script("", true, own_screen, record.then_some(0), canvas, draft, &rt.flags_of(&preview), &rt.host_only(format!("{FLAGS_COOKIE}_{preview}"))),
        };
    }
    // A team reviewer's note waits here for roll's window, and only whether it was posted goes
    // back out. A guest posts from the page (`GUEST_NOTE_PATH`); never the service's to answer.
    if req.uri().path() == DRAFT_PATH {
        if !matches!(&target, Some(Feedback::Team(_))) {
            return (StatusCode::NOT_FOUND, "a note's draft is its team's, read in roll").into_response();
        }
        return rt.note_draft(&preview, own.as_ref(), req).await;
    }
    // A note's session replay comes in here with the note, and nothing of one goes out: it's
    // read in roll, by whoever reads the note. Never the service's to answer either.
    if req.uri().path() == RECORDING_PATH {
        let guest = match &target {
            Some(Feedback::Guest(share)) if req.method() == axum::http::Method::POST => Some(share.clone()),
            Some(Feedback::Team(_)) if req.method() == axum::http::Method::POST => None,
            _ => return (StatusCode::NOT_FOUND, "a note's session replay is read in roll").into_response(),
        };
        return rt.own_recording(&preview, &service, guest.as_ref(), own.as_ref(), req).await;
    }
    // A team visitor's session comes in here, only theirs (a person roll let in by a live team
    // session), and nothing of one goes out: it's read in roll. Never the service's to answer.
    if req.uri().path() == SESSION_PATH {
        return match (&target, req.extensions().get::<SignedIn>().cloned()) {
            (Some(Feedback::Team(_)), Some(SignedIn(user))) if req.method() == axum::http::Method::POST => rt.own_session(&preview, &service, &user, own.as_ref(), req).await,
            _ => (StatusCode::NOT_FOUND, "sessions are kept for the team, and read in roll").into_response(),
        };
    }
    if req.uri().path() == FEEDBACK_NOTES_PATH
        && let Some(t) = &target
    {
        let path = req.uri().query().unwrap_or("").split('&').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == "path").map(|(_, v)| percent_decode(v)).unwrap_or_default();
        return match t {
            Feedback::Team(_) => rt.feedback_notes(&preview, &path).await,
            Feedback::Guest(share) => rt.guest_notes(&preview, &share.id, &path).await,
        };
    }
    if req.uri().path() == MAIN_PAGE_PATH
        && let Some(Feedback::Team(_)) = &target
    {
        let path = req.uri().query().unwrap_or("").split('&').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == "path").map(|(_, v)| percent_decode(v)).unwrap_or_default();
        return rt.main_page(&preview, &service, &path).await;
    }
    // The toolbar's Review: a team visitor's only (a guest, a public preview's visitor: nothing,
    // and never the service's to answer).
    if req.uri().path() == REVIEW_PATH || req.uri().path() == REVIEW_PICTURE_PATH {
        if !matches!(&target, Some(Feedback::Team(_))) {
            return (StatusCode::NOT_FOUND, "the page's review is for its team, in roll").into_response();
        }
        let query = req.uri().query().unwrap_or("").to_string();
        let param = |k: &str| query.split('&').filter_map(|kv| kv.split_once('=')).find(|(n, _)| *n == k).map(|(_, v)| percent_decode(v)).unwrap_or_default();
        return if req.uri().path() == REVIEW_PATH { rt.page_review(&preview, &service, &param("path")).await } else { rt.page_review_picture(&preview, &param("page"), &param("pic")).await };
    }
    if req.uri().path() == SCREEN_PATH
        && req.method() == axum::http::Method::POST
        && let Some(t) = &target
    {
        let guest = match t {
            Feedback::Guest(share) => Some(share.clone()),
            Feedback::Team(_) => None,
        };
        return rt.own_screen(&preview, guest.as_ref(), own.as_ref(), req).await;
    }
    if req.uri().path() == OWN_REQUESTS_PATH
        && req.method() == axum::http::Method::POST
        && let Some(t) = &target
    {
        let guest = match t {
            Feedback::Guest(share) => Some(share.clone()),
            Feedback::Team(_) => None,
        };
        let host = req.headers().get(header::HOST).and_then(|h| h.to_str().ok()).unwrap_or("");
        let origin = req.headers().get(header::ORIGIN).and_then(|h| h.to_str().ok()).unwrap_or("");
        let own_origin = origin.split_once("://").map(|(_, h)| h) == Some(host);
        return rt.own_requests(&preview, guest.as_ref(), own.as_ref(), own_origin).await;
    }
    if req.uri().path() == GUEST_NOTE_PATH
        && req.method() == axum::http::Method::POST
        && let Some(Feedback::Guest(share)) = &target
    {
        let share = share.clone();
        return rt.guest_note(&preview, &share, req).await;
    }
    let feedback = target.is_some() && req.method() == axum::http::Method::GET && is_page_load(&req);
    let (service, skew_cookie) = rt.skew(&preview, service, &mut req);
    let resp = held(&rt, preview, service, req, feedback).await;
    let mut resp = with_skew_cookie(resp, skew_cookie, &rt.host_only(SKEW_COOKIE.into()), rt.cfg.scheme == "https");
    // A visit that started with this page: its id, for the browser's session, on this host only.
    if let Some((id, _)) = started
        && let Ok(v) = HeaderValue::from_str(&format!("{}={id}; Path=/; HttpOnly; SameSite=Lax{}", own_name, if rt.cfg.scheme == "https" { "; Secure" } else { "" }))
    {
        resp.headers_mut().append(header::SET_COOKIE, v);
    }
    resp
}

/// The start of the mark ([`roll_cluster::Mark`]) on a request this node let in through a
/// preview's gate, for the node that holds the preview: `previews <preview> <service> <0|1>`.
const LET_IN: &str = "previews";

/// `req`, let in through `preview`'s gate, proxied where the preview is held: here, or forwarded
/// to its holder marked with what this node decided (the service, an earlier push's by its skew
/// cookie, and whether pages get the feedback button), signed by the hop. The gate took roll's
/// cookies off it, so the holder proxies it as decided ([`let_in_elsewhere`]) rather than gating
/// it again; this node answers the visitor (`serve_named`: the OAuth wrapper, roll's headers).
async fn held(rt: &Arc<Runtime>, preview: String, service: String, mut req: Request, feedback: bool) -> Response {
    let Some(cluster) = rt.cluster.get().cloned() else {
        return rt.proxy(&preview, &service, req, feedback).await;
    };
    req.extensions_mut().insert(roll_cluster::Mark(format!("{LET_IN} {preview} {service} {}", u8::from(feedback))));
    req.extensions_mut().insert(roll_cluster::Visitor);
    let rt2 = rt.clone();
    cluster
        .dispatch_waiting_with(&crate::engine::preview_key(&preview.clone()), req, move |req, guard| async move {
            let resp = roll_cluster::ran(rt2.proxy(&preview, &service, req, feedback).await);
            let resp = rt2.sending.lock().entry(preview).or_default().count(resp);
            // (A node that stops stays in the cluster until the answer is sent: another may be passing it on.)
            guard.let_go().until_sent(resp)
        })
        .await
}

/// What another node of the cluster decided for a request it let in through `preview`'s gate
/// and forwarded here ([`held`]): the service and whether pages get the feedback button. Read
/// only from a verified hop's signed mark (a client can't send one), and only for the preview
/// the request's host names.
fn let_in_elsewhere(req: &Request, preview: &str) -> Option<(String, bool)> {
    let mark = req.extensions().get::<roll_cluster::Forwarded>()?.mark.as_deref()?;
    let mut parts = mark.strip_prefix(LET_IN)?.strip_prefix(' ')?.split(' ');
    let (p, service, feedback) = (parts.next()?, parts.next()?, parts.next()?);
    (p == preview && !service.is_empty() && parts.next().is_none()).then(|| (service.to_string(), feedback == "1"))
}

/// Whether `service` is a replay's run on a copy of its preview's data (`<name>@replay-…`).
fn replay_run(service: &str) -> bool {
    service.split_once('@').is_some_and(|(_, tag)| tag.starts_with("replay-"))
}

/// A service's answer as roll reads a page: its status, the headers worth seeing, and its body
/// up to `most` bytes.
async fn read_answer(resp: Response, most: usize) -> crate::ports::Fetched {
    let status = resp.status().as_u16();
    const SHOWN: [&str; 4] = ["content-type", "location", "cache-control", "content-length"];
    let headers = SHOWN.iter().filter_map(|h| resp.headers().get(*h).and_then(|v| v.to_str().ok()).map(|v| (h.to_string(), v.chars().take(500).collect()))).collect();
    let mut body = Vec::new();
    let mut truncated = false;
    let mut stream = resp.into_body().into_data_stream();
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else { break };
        let room = most - body.len();
        if chunk.len() > room {
            body.extend_from_slice(&chunk[..room]);
            truncated = true;
            break;
        }
        body.extend_from_slice(&chunk);
    }
    crate::ports::Fetched { status, headers, body, truncated }
}

/// The app's sign-in a screenshot run's browsers take first (`checks.login`, a trusted preview's,
/// its variables in place; checked again), as the first line of their container's stdin, which
/// its shell writes to a file of the container's own that the browser's script reads and
/// removes: never a command line, an environment variable or the record. An empty line for none.
fn login_line(opts: &crate::ports::ShotOptions) -> anyhow::Result<Vec<u8>> {
    login_json(opts.login.as_ref())
}

/// [`login_line`] for one sign-in (`try`'s too).
fn login_json(login: Option<&crate::ports::Login>) -> anyhow::Result<Vec<u8>> {
    let login = login.filter(|l| crate::settings::page_path_ok(&l.page) && !l.steps.is_empty() && l.steps.len() <= crate::settings::MAX_STEPS && l.steps.iter().all(crate::settings::step_ok));
    let mut line = login.map(serde_json::to_vec).transpose()?.unwrap_or_default();
    line.push(b'\n');
    Ok(line)
}

/// The notes' elements Chromium's run crops ($CROPS), checked again (they come from the preview's
/// code): as their reviewers saw them, viewport and steps (each step's selector checked), the
/// other engines' left to the other browsers' run.
fn crops_env(asks: &[crate::ports::CropAsk]) -> Vec<serde_json::Value> {
    let steps_ok = |c: &crate::ports::CropAsk| {
        c.steps.iter().all(|s| match s {
            crate::settings::Step::Click(sel) => crate::settings::selector_ok(sel),
            // Typing only as roll writes it for a note: `x`s as many as theirs, never words.
            crate::settings::Step::Type(sel, text) => crate::settings::selector_ok(sel) && (1..=200).contains(&text.len()) && text.bytes().all(|b| b == b'x'),
            crate::settings::Step::Choose(sel, n) => crate::settings::selector_ok(sel) && (1..=crate::settings::MAX_OPTION).contains(n),
            crate::settings::Step::Press(k) => matches!(k.as_str(), "Enter" | "Escape"),
            _ => false,
        })
    };
    asks.iter()
        .filter(|c| c.browser.is_none() && crate::settings::page_path_ok(&c.path) && crate::settings::selector_ok(&c.selector) && !c.note.is_empty() && c.note.len() <= 64)
        .take(crate::store::CROPS_PER_RUN)
        .map(|c| {
            let steps: &[crate::settings::Step] = if steps_ok(c) { &c.steps[..c.steps.len().min(10)] } else { &[] };
            serde_json::json!({ "note": c.note, "path": c.path, "selector": c.selector, "width": c.width, "height": c.height, "steps": steps })
        })
        .collect()
}

/// The cookie a skew-protected service's page load gets: the push that answered it.
const SKEW_COOKIE: &str = "__roll_dpl";

/// The push a request that isn't a page load names: `x-deployment-id`, a `dpl` query parameter,
/// or the cookie its page load got (the app's `ROLL_DEPLOYMENT`, as roll apps').
fn skew_asked(req: &Request, cookie: Option<String>) -> Option<String> {
    let ok = |s: &str| (!s.is_empty() && s.len() <= 100 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')).then(|| s.to_string());
    if let Some(d) = req.headers().get("x-deployment-id").and_then(|v| v.to_str().ok()) {
        return ok(d);
    }
    if let Some(q) = req.uri().query()
        && let Some((_, d)) = url::form_urlencoded::parse(q.as_bytes()).find(|(k, _)| k == "dpl")
    {
        return ok(&d);
    }
    cookie.as_deref().and_then(ok)
}

fn with_skew_cookie(mut resp: Response, push: Option<String>, name: &str, secure: bool) -> Response {
    if let Some(v) = push.and_then(|p| HeaderValue::from_str(&format!("{name}={p}; Path=/; HttpOnly; SameSite=Lax{}", if secure { "; Secure" } else { "" })).ok()) {
        resp.headers_mut().append(header::SET_COOKIE, v);
    }
    resp
}

#[cfg(test)]
mod tests {
    /// A preview's own network takes a /26 of previews' range, never one of Docker's shared pools
    /// (about 30 networks for the whole host): internal when its project limits egress, with a
    /// route out otherwise. Needs Docker; skipped without.
    #[tokio::test]
    async fn a_previews_network_takes_a_slash_26_of_its_range() {
        if code_preview::docker::docker(&["version", "-f", "{{.Server.Version}}"]).await.is_err() {
            eprintln!("no Docker here: skipped");
            return;
        }
        for closed in [true, false] {
            let preview = format!("pv_roll-test-net{}", &crate::store::new_token()[..10]);
            let net = code_preview::docker::preview_network(&preview, super::NETWORKS, closed).await.unwrap();
            let said = code_preview::docker::docker(&["network", "inspect", "-f", "{{.Internal}} {{range .IPAM.Config}}{{.Subnet}}{{end}}", &net.name]).await;
            code_preview::docker::remove_preview_networks(&preview).await;
            let said = said.unwrap();
            let (internal, subnet) = said.split_once(' ').unwrap();
            assert_eq!(internal, closed.to_string(), "{}", net.name);
            assert!(subnet.starts_with("10.253.") && subnet.ends_with("/26"), "{subnet}");
            assert!(net.gateway.starts_with("10.253.") && net.closed == closed, "{}", net.gateway);
            assert!(code_preview::docker::docker(&["network", "inspect", &net.name]).await.is_err(), "removed with its preview");
        }
    }

    /// A closed preview's egress proxy is on its preview's network and on the proxies' way out,
    /// never Docker's default network (where any container on the host could use it, and the
    /// keys it swaps in), with forwarding off; it and the network go with the preview. Needs
    /// Docker and the proxy's image; skipped without.
    #[tokio::test]
    async fn an_egress_proxy_takes_its_way_out_off_dockers_default_network() {
        use code_preview::docker::docker;
        if docker(&["image", "inspect", "-f", "ok", super::SCREENSHOT_IMAGE]).await.is_err() {
            eprintln!("no Docker or {} here: skipped", super::SCREENSHOT_IMAGE);
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&code_sql::Target::Sqlite(dir.path().join("p.db")), Default::default()).unwrap());
        let rt = Runtime::new(RuntimeConfig::default(), Arc::new(code_preview::docker::Docker), Arc::new(NoTrees), store);
        let preview = format!("pv_roll-test-eg{}", &crate::store::new_token()[..10]);
        let net = code_preview::docker::preview_network(&preview, super::NETWORKS, true).await.unwrap();
        let made = rt.egress_proxy(&preview, &net.name, &["example.com".to_string()]).await;
        let said = docker(&["inspect", "-f", "{{range $n, $c := .NetworkSettings.Networks}}{{$n}} {{end}}|{{json .HostConfig.Sysctls}}", &egress_name(&preview)]).await;
        rt.drop_network(&preview).await;
        made.unwrap();
        let said = said.unwrap();
        let (nets, sysctls) = said.split_once('|').unwrap();
        let mut nets: Vec<&str> = nets.split_whitespace().collect();
        nets.sort_unstable();
        let mut wanted = [net.name.as_str(), code_preview::docker::WAY_OUT];
        wanted.sort_unstable();
        assert_eq!(nets, wanted, "its preview's network and the way out, not `bridge`");
        assert!(sysctls.contains("\"net.ipv4.ip_forward\":\"0\""), "{sysctls}");
        assert!(docker(&["inspect", "-f", "{{.Name}}", &egress_name(&preview)]).await.is_err() && docker(&["network", "inspect", "-f", "{{.Name}}", &net.name]).await.is_err(), "gone with the preview");
    }

    /// A shut-in job on Docker (a replay's run on a copy: no host listed) shares its preview's
    /// closed network and leaves the preview's egress proxy as it is, so the preview's own
    /// services keep their listed hosts; one of the preview's own with none listed any more takes
    /// it away. Needs Docker and the proxy's image; skipped without.
    #[tokio::test]
    async fn a_copys_start_on_docker_leaves_its_previews_egress_proxy() {
        use code_preview::docker::docker;
        if docker(&["image", "inspect", "-f", "ok", super::SCREENSHOT_IMAGE]).await.is_err() {
            eprintln!("no Docker or {} here: skipped", super::SCREENSHOT_IMAGE);
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&code_sql::Target::Sqlite(dir.path().join("p.db")), Default::default()).unwrap());
        let rt = Runtime::new(RuntimeConfig::default(), Arc::new(code_preview::docker::Docker), Arc::new(NoTrees), store);
        let preview = format!("pv_roll-test-cp{}", &crate::store::new_token()[..10]);
        let net = code_preview::docker::preview_network(&preview, super::NETWORKS, true).await.unwrap();
        let job = |name: &str| code_preview::isolation::Job {
            kind: code_preview::isolation::Kind::Preview,
            name: name.into(),
            image: "node:22".into(),
            run: String::new(),
            env: Vec::new(),
            memory_mb: 256,
            cpus: 1.0,
            port: Some(3000),
            change: Some(preview.clone()),
            deadline: Duration::from_secs(60),
            cache: None,
            network: Some(net.clone()),
            hardened: false,
            disk_bytes: None,
            keep: false,
            own_image: false,
            watch: None,
        };
        let proxy_name = egress_name(&preview);
        let running = ["inspect", "-f", "{{.State.Running}}", proxy_name.as_str()];
        let made = rt.egress_proxy(&preview, &net.name, &["api.stripe.com".to_string()]).await;
        let mut copy = job("copy");
        let copys = rt.egress_way_out(&preview, true, &[], &mut copy).await;
        let after_copy = docker(&running).await;
        let mut own = job("own");
        let owns = rt.egress_way_out(&preview, false, &[], &mut own).await;
        let after_own = docker(&running).await;
        rt.drop_network(&preview).await;
        made.unwrap();
        copys.unwrap();
        owns.unwrap();
        assert_eq!(after_copy.ok().as_deref().map(str::trim), Some("true"), "the copy's start leaves the preview's proxy");
        assert!(!copy.env.iter().any(|(k, _)| k.eq_ignore_ascii_case("https_proxy")), "and isn't told of it: {:?}", copy.env);
        assert!(after_own.is_err(), "a list emptied for the preview's own takes it away");
    }

    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    struct NoTrees;

    #[async_trait]
    impl Trees for NoTrees {
        async fn prepare(&self, _: &dyn Isolation, _: &Job, _: &str, _: &str, _: Option<&str>) -> anyhow::Result<()> {
            anyhow::bail!("not in this test")
        }
        async fn run(&self, _: &Arc<dyn Isolation>, _: &code_preview::config::CheckSpec, _: &str, _: &str, _: &[(String, String)], _: Option<code_preview::isolation::Network>, _: Option<code_preview::docker::Watch>) -> anyhow::Result<code_preview::runner::RunOutput> {
            anyhow::bail!("not in this test")
        }
    }

    /// An answer roll's proxy served on a preview's host names its request line's id in a
    /// `Server-Timing` appended after the app's own, and lets the preview's own hosts (and only
    /// them, never `*`) read its timing; an answer that isn't the proxy's has neither.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_proxy_names_its_line_in_server_timing_for_the_previews_own_hosts() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&code_sql::Target::Sqlite(dir.path().join("p.db")), Default::default()).unwrap());
        let new = |key: &str, number: i64| crate::store::New {
            project_id: "prj_1".into(),
            key: key.into(),
            project_name: "shop".into(),
            repo: "acme/web".into(),
            change_id: Some(format!("chg_{number}")),
            branch: None,
            number: Some(number),
            title: "t".into(),
            github_pr: Some(number),
            head: "cs_1".into(),
            trusted: true,
            state: crate::State::Ready,
            expires_at: None,
            created_by: "roll".into(),
        };
        let (row, _) = store.create(&new("pr1", 1)).unwrap();
        let (other, _) = store.create(&new("pr2", 2)).unwrap();
        for (id, service) in [(&row.id, "web"), (&row.id, "api"), (&other.id, "web")] {
            store.want_service(id, service, "acme/web", "cs_1", 512, &|h| format!("http://{h}.preview.test")).unwrap();
        }
        let rt = Runtime::new(RuntimeConfig { domain: "preview.test".into(), ..RuntimeConfig::default() }, Arc::new(code_preview::docker::Docker), Arc::new(NoTrees), store);
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up = upstream.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = upstream.accept().await else { return };
                tokio::spawn(async move {
                    let _ = s.read(&mut [0u8; 4096]).await;
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nServer-Timing: db;dur=5\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").await;
                });
            }
        });
        rt.pretend_running(&row.id, "web", up);
        let app = axum::Router::new().fallback(|| async { "api" }).layer(axum::middleware::from_fn_with_state(rt.clone(), route));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let token = rt.store.access(&row.id).unwrap().unwrap().token;
        let get = |host: &str, cookie: String| {
            let head = format!("GET /hello HTTP/1.1\r\nHost: {host}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n");
            async move {
                let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
                s.write_all(head.as_bytes()).await.unwrap();
                let mut out = String::new();
                s.read_to_string(&mut out).await.unwrap();
                out.to_ascii_lowercase()
            }
        };
        let out = get("web-pr1-shop.preview.test", format!("roll_access_{}={token}", row.id)).await;
        assert!(out.starts_with("http/1.1 200") && out.contains("server-timing: db;dur=5\r\n"), "the app's own, as it sent it: {out}");
        let id = rt.requests.lock()[&row.id].back().and_then(|(l, _)| l.id.clone()).unwrap();
        assert!(out.contains(&format!("server-timing: roll;desc=\"{id}\"\r\n")), "{out}");
        let allowed: Vec<&str> = out.lines().filter_map(|l| l.strip_prefix("timing-allow-origin: ")).collect();
        assert_eq!(allowed, ["http://api-pr1-shop.preview.test, http://web-pr1-shop.preview.test"], "the preview's own hosts only: {out}");
        // Not the proxy's answers: roll's gate's, and another host's.
        for out in [get("web-pr1-shop.preview.test", String::new()).await, get("roll.test", String::new()).await] {
            assert!(!out.contains("server-timing") && !out.contains("timing-allow-origin"), "{out}");
        }
    }

    /// Sign in with Google in a preview (docs/previews.md, "OAuth callbacks"): a trusted
    /// preview's redirect to an authorize URL naming the project's stable callback gets roll's
    /// signed `state`, and the callback sends the provider's answer on to that preview's own host
    /// with the app's `state` back. A redirect naming another `redirect_uri` passes untouched. A
    /// tampered, expired or other project's `state` is a 400 with no `Location`, and so is one
    /// naming a fork's preview, whose redirects are never wrapped.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_oauth_answer_comes_back_to_the_trusted_preview_that_asked() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&code_sql::Target::Sqlite(dir.path().join("p.db")), Default::default()).unwrap());
        let (row, _) = store
            .create(&crate::store::New {
                project_id: "prj_1".into(),
                key: "pr1".into(),
                project_name: "shop".into(),
                repo: "acme/web".into(),
                change_id: Some("chg_1".into()),
                branch: None,
                number: Some(1),
                title: "t".into(),
                github_pr: Some(1),
                head: "cs_1".into(),
                trusted: true,
                state: crate::State::Ready,
                expires_at: None,
                created_by: "roll".into(),
            })
            .unwrap();
        store.want_service(&row.id, "web", "acme/web", "cs_1", 512, &|h| format!("http://{h}.preview.test")).unwrap();
        let rt = Runtime::new(RuntimeConfig { domain: "preview.test".into(), ..RuntimeConfig::default() }, Arc::new(code_preview::docker::Docker), Arc::new(NoTrees), store);
        let callback = "http%3A%2F%2Foauth--prj-1.preview.test%3A7070%2F_roll%2Foauth%2Fcallback";
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up = upstream.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = upstream.accept().await else { return };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..n]).to_string();
                    let to = match head.split_whitespace().nth(1).unwrap_or("") {
                        "/login" => format!("https://accounts.google.com/o/oauth2/v2/auth?client_id=c&redirect_uri={callback}&response_type=code&scope=openid%20email&state=app%2Fstate-1#x"),
                        _ => "https://accounts.google.com/o/oauth2/v2/auth?client_id=c&redirect_uri=https%3A%2F%2Fshop.example%2Fcb&state=keep".into(),
                    };
                    let _ = s.write_all(format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await;
                });
            }
        });
        rt.pretend_running(&row.id, "web", up);
        let app = axum::Router::new().fallback(|| async { "api" }).layer(axum::middleware::from_fn_with_state(rt.clone(), route));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let token = rt.store.access(&row.id).unwrap().unwrap().token;
        let ask = |method: &'static str, host: &'static str, path: String| {
            let cookie = format!("roll_access_{}={token}", row.id);
            async move {
                let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
                s.write_all(format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nCookie: {cookie}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
                let mut out = String::new();
                s.read_to_string(&mut out).await.unwrap();
                let location = out.lines().find_map(|l| l.strip_prefix("location: ")).map(str::to_string);
                (out.split_whitespace().nth(1).unwrap_or("").to_string(), location, out)
            }
        };
        // The app's redirect: everything as it sent it but `state`, which is roll's.
        let (status, location, out) = ask("GET", "web-pr1-shop.preview.test", "/login".into()).await;
        let location = location.unwrap_or_else(|| panic!("{out}"));
        let prefix = format!("https://accounts.google.com/o/oauth2/v2/auth?client_id=c&redirect_uri={callback}&response_type=code&scope=openid%20email&state=roll1.");
        assert!(status == "302" && location.starts_with(&prefix) && location.ends_with("#x"), "{location}");
        let state = location[prefix.len() - "roll1.".len()..location.len() - 2].to_string();
        // The provider's answer: on to the preview's own host, at the app's callback path, its
        // query as the provider sent it with the app's `state` back.
        let (status, location, out) = ask("GET", "oauth--prj-1.preview.test:7070", format!("/_roll/oauth/callback?code=4%2F0Ab&state={state}&scope=email")).await;
        assert_eq!((status.as_str(), location.as_deref()), ("302", Some("http://web-pr1-shop.preview.test/api/auth/callback/google?code=4%2F0Ab&state=app%2Fstate-1&scope=email")), "{out}");
        // Any other redirect_uri: untouched.
        let (_, location, _) = ask("GET", "web-pr1-shop.preview.test", "/other".into()).await;
        assert_eq!(location.as_deref(), Some("https://accounts.google.com/o/oauth2/v2/auth?client_id=c&redirect_uri=https%3A%2F%2Fshop.example%2Fcb&state=keep"));
        // Refused, never a redirect: a changed state, an expired one, another project's callback
        // host, a state for another project naming this one's preview, a form post.
        let now = rt.store.now_ms().unwrap();
        let mut tampered = state.clone().into_bytes();
        tampered[10] = if tampered[10] == b'A' { b'B' } else { b'A' };
        let tampered = String::from_utf8(tampered).unwrap();
        let expired = crate::oauth::sign(&rt.store, &row.id, "prj_1", "web", "s", now - 1);
        let theirs = crate::oauth::sign(&rt.store, &row.id, "prj_2", "web", "s", now + 60_000);
        // A state that reads well (this project, this preview, in time) under another state's MAC.
        let good = crate::oauth::sign(&rt.store, &row.id, "prj_1", "web", "s", now + 60_000);
        let forged = format!("{}.{}", good.rsplit_once('.').unwrap().0, expired.rsplit_once('.').unwrap().1);
        for (host, state, why) in [
            ("oauth--prj-1.preview.test", tampered.as_str(), "isn't one roll signed"),
            ("oauth--prj-1.preview.test", forged.as_str(), "isn't one roll signed"),
            ("oauth--prj-1.preview.test", expired.as_str(), "longer than 10 minutes"),
            ("oauth--prj-2.preview.test", state.as_str(), "another project"),
            ("oauth--prj-2.preview.test", theirs.as_str(), "names a preview of another project"),
        ] {
            let (status, location, out) = ask("GET", host, format!("/_roll/oauth/callback?code=c&state={state}")).await;
            assert!(status == "400" && location.is_none() && out.contains(why), "{why}: {out}");
        }
        let (status, location, _) = ask("POST", "oauth--prj-1.preview.test", format!("/_roll/oauth/callback?code=c&state={state}")).await;
        assert!(status == "400" && location.is_none());
        assert_eq!(ask("GET", "oauth--prj-1.preview.test", "/".into()).await.0, "404", "nothing else on the callback host");
        // A fork's preview: its redirect passes as the app sent it, and the state signed while it
        // was trusted no longer takes it there.
        rt.store.update(&row.id, |r| r.trusted = false).unwrap();
        let (_, location, _) = ask("GET", "web-pr1-shop.preview.test", "/login".into()).await;
        assert!(location.as_deref().is_some_and(|l| l.ends_with("&state=app%2Fstate-1#x")), "{location:?}");
        let (status, location, out) = ask("GET", "oauth--prj-1.preview.test", format!("/_roll/oauth/callback?code=c&state={state}")).await;
        assert!(status == "400" && location.is_none() && out.contains("from a fork"), "{out}");
    }

    /// Sign-ins with several providers on one preview (docs/previews.md, "OAuth callbacks"): each
    /// provider's answer comes back to its own path on the app, Auth.js's for a well-known host
    /// unless the project's rules name another. A single-page app's authorize URL, sent through
    /// `/_roll/oauth/start` on the preview's own host (behind its gate), is wrapped the same way;
    /// a `to` that names another `redirect_uri`, two of them, isn't a URL, is on a provider the
    /// project didn't name, or comes from a fork's preview is a 400 with no `Location`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn each_providers_sign_in_comes_back_to_its_own_path_and_a_page_can_start_one() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&code_sql::Target::Sqlite(dir.path().join("p.db")), Default::default()).unwrap());
        let (row, _) = store
            .create(&crate::store::New {
                project_id: "prj_1".into(),
                key: "pr1".into(),
                project_name: "shop".into(),
                repo: "acme/web".into(),
                change_id: Some("chg_1".into()),
                branch: None,
                number: Some(1),
                title: "t".into(),
                github_pr: Some(1),
                head: "cs_1".into(),
                trusted: true,
                state: crate::State::Ready,
                expires_at: None,
                created_by: "roll".into(),
            })
            .unwrap();
        store.want_service(&row.id, "web", "acme/web", "cs_1", 512, &|h| format!("http://{h}.preview.test")).unwrap();
        let mut settings = store.settings("prj_1").unwrap();
        settings.oauth_callback_paths.insert("github.com".into(), "/auth/github/done".into());
        settings.oauth_callback_paths.insert("login.acme-auth.test".into(), "/sso/back".into());
        store.put_settings("prj_1", &settings).unwrap();
        let rt = Runtime::new(RuntimeConfig { domain: "preview.test".into(), ..RuntimeConfig::default() }, Arc::new(code_preview::docker::Docker), Arc::new(NoTrees), store);
        let callback = "http%3A%2F%2Foauth--prj-1.preview.test%2F_roll%2Foauth%2Fcallback";
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up = upstream.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = upstream.accept().await else { return };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..n]).to_string();
                    let to = match head.split_whitespace().nth(1).unwrap_or("") {
                        "/login/google" => "https://accounts.google.com/o/oauth2/v2/auth",
                        "/login/github" => "https://github.com/login/oauth/authorize",
                        _ => "https://gitlab.com/oauth/authorize",
                    };
                    let _ = s.write_all(format!("HTTP/1.1 302 Found\r\nLocation: {to}?client_id=c&redirect_uri={callback}&state=app-1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await;
                });
            }
        });
        rt.pretend_running(&row.id, "web", up);
        let app = axum::Router::new().fallback(|| async { "api" }).layer(axum::middleware::from_fn_with_state(rt.clone(), route));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let token = rt.store.access(&row.id).unwrap().unwrap().token;
        // `from`: the request's `Sec-Fetch-Site` and `Referer` lines (the page's own, by default).
        let ask_from = |host: &'static str, path: String, signed: bool, from: &'static str| {
            let cookie = if signed { format!("Cookie: roll_access_{}={token}\r\n", row.id) } else { String::new() };
            async move {
                let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
                s.write_all(format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n{cookie}{from}Content-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
                let mut out = String::new();
                s.read_to_string(&mut out).await.unwrap();
                let location = out.lines().find_map(|l| l.strip_prefix("location: ")).map(str::to_string);
                (out.split_whitespace().nth(1).unwrap_or("").to_string(), location, out)
            }
        };
        let ask = |host: &'static str, path: String, signed: bool| ask_from(host, path, signed, "Sec-Fetch-Site: same-origin\r\n");
        // Through the provider and back: where roll's callback sends the browser.
        let back = |location: Option<String>| async move {
            let location = location.expect("a redirect to the provider");
            let state = location.split('&').find_map(|kv| kv.strip_prefix("state=")).filter(|s| s.starts_with("roll1.")).unwrap_or_else(|| panic!("not wrapped: {location}")).to_string();
            let (status, to, out) = ask("oauth--prj-1.preview.test", format!("/_roll/oauth/callback?code=c1&state={state}"), false).await;
            assert_eq!(status, "302", "{out}");
            to.unwrap()
        };
        for (login, app_path) in [("/login/google", "/api/auth/callback/google"), ("/login/gitlab", "/api/auth/callback/gitlab"), ("/login/github", "/auth/github/done")] {
            let (_, location, _) = ask("web-pr1-shop.preview.test", login.into(), true).await;
            assert_eq!(back(location).await, format!("http://web-pr1-shop.preview.test{app_path}?code=c1&state=app-1"), "{login}");
        }
        // A page's own authorize URL, started through roll: a well-known provider, and one the
        // project named.
        let start = |to: &str| format!("{}?to={}", crate::oauth::START_PATH, crate::oauth::encode(to));
        for (to, app_path) in [
            (format!("https://discord.com/api/oauth2/authorize?client_id=c&redirect_uri={callback}&state=spa-1"), "/api/auth/callback/discord"),
            (format!("https://login.acme-auth.test/authorize?redirect_uri={callback}&client_id=c&state=spa-1"), "/sso/back"),
        ] {
            let (status, location, out) = ask("web-pr1-shop.preview.test", start(&to), true).await;
            assert_eq!(status, "302", "{out}");
            assert!(out.contains("cache-control: no-store") && out.contains("referrer-policy: no-referrer"), "{out}");
            let location = location.unwrap();
            assert!(location.starts_with(to.split("state=").next().unwrap()) && location.contains("&state=roll1."), "{location}");
            assert_eq!(back(Some(location)).await, format!("http://web-pr1-shop.preview.test{app_path}?code=c1&state=spa-1"));
        }
        // Behind the preview's gate like any of its pages.
        let ok = format!("https://discord.com/api/oauth2/authorize?client_id=c&redirect_uri={callback}&state=spa-1");
        let (_, location, _) = ask("web-pr1-shop.preview.test", start(&ok), false).await;
        assert!(!location.is_some_and(|l| l.starts_with("https://discord.com")));
        // Only from the preview's own page (or a typed URL): another site's link or page sending
        // its visitor through roll to a provider is the 400 page; a browser that says nothing of
        // where it came from needs a Referer on the preview's own host.
        for (from, started) in [
            ("Sec-Fetch-Site: none\r\n", true),
            ("Referer: http://web-pr1-shop.preview.test/app\r\n", true),
            ("Sec-Fetch-Site: cross-site\r\n", false),
            ("Sec-Fetch-Site: same-site\r\nReferer: http://web-pr1-shop.preview.test/app\r\n", false),
            ("Referer: http://evil.example/\r\n", false),
            ("", false),
        ] {
            let (status, location, out) = ask_from("web-pr1-shop.preview.test", start(&ok), true, from).await;
            if started {
                assert!(status == "302" && location.is_some_and(|l| l.starts_with("https://discord.com")), "{from}: {out}");
            } else {
                assert!(status == "400" && location.is_none() && out.contains("preview's own page"), "{from}: {out}");
            }
        }
        // Refused: another redirect_uri, two, a `to` that isn't a URL, a provider the project
        // didn't name, no `to`.
        for (path, why) in [
            (start("https://discord.com/api/oauth2/authorize?redirect_uri=https%3A%2F%2Fevil.example%2Fcb&state=s"), "isn't the project's callback"),
            (start(&format!("https://discord.com/api/oauth2/authorize?redirect_uri={callback}&redirect_uri=https%3A%2F%2Fevil.example%2Fcb")), "exactly one redirect_uri"),
            (start("javascript:alert(1)"), "absolute https"),
            (start(&format!("https://evil.example\\@discord.com/api/oauth2/authorize?redirect_uri={callback}")), "absolute https"),
            (start(&format!("https://evil.example/authorize?redirect_uri={callback}")), "isn't a provider roll knows"),
            (crate::oauth::START_PATH.to_string(), "one to"),
        ] {
            let (status, location, out) = ask("web-pr1-shop.preview.test", path, true).await;
            assert!(status == "400" && location.is_none() && out.contains(why), "{why}: {out}");
        }
        // A fork's preview never starts one.
        rt.store.update(&row.id, |r| r.trusted = false).unwrap();
        let (status, location, out) = ask("web-pr1-shop.preview.test", start(&ok), true).await;
        assert!(status == "400" && location.is_none() && out.contains("from a fork"), "{out}");
    }

    /// Sign in with Google on a cluster (docs/previews.md, "OAuth callbacks"): a visitor of a
    /// private preview whose request reaches the node that doesn't hold it gets in (that node's
    /// gate lets them in and the holder proxies the hop as it decided, never gating it again
    /// without roll's cookies), and the app's redirect comes back with one roll `state` holding
    /// the app's own (never wrapped twice, or the callback would hand the app roll's wrapper
    /// instead of its `state`). The provider's answer can come back to any node: the one that
    /// doesn't hold the preview sends it on to the preview's own host with the app's `state`.
    /// (Here, not in `tests/cluster.rs`: a running service is `pretend_running`.)
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_sign_in_through_the_node_that_doesnt_hold_a_private_preview_gets_in_wrapped_once() {
        use base64::Engine as _;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&code_sql::Target::Sqlite(dir.path().join("p.db")), Default::default()).unwrap());
        let (row, _) = store
            .create(&crate::store::New {
                project_id: "prj_1".into(),
                key: "pr1".into(),
                project_name: "shop".into(),
                repo: "acme/web".into(),
                change_id: Some("chg_1".into()),
                branch: None,
                number: Some(1),
                title: "t".into(),
                github_pr: Some(1),
                head: "cs_1".into(),
                trusted: true,
                state: crate::State::Ready,
                expires_at: None,
                created_by: "roll".into(),
            })
            .unwrap();
        store.want_service(&row.id, "web", "acme/web", "cs_1", 512, &|h| format!("http://{h}.preview.test")).unwrap();
        let callback = "http%3A%2F%2Foauth--prj-1.preview.test%2F_roll%2Foauth%2Fcallback";
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up = upstream.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = upstream.accept().await else { return };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let _ = s.read(&mut buf).await;
                    let to = format!("https://accounts.google.com/o/oauth2/v2/auth?client_id=c&redirect_uri={callback}&response_type=code&state=app%2Fstate-1");
                    let _ = s.write_all(format!("HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await;
                });
            }
        });

        let (_, other, _) = two_nodes(&store, &row.id, up, None).await;
        let token = store.access(&row.id).unwrap().unwrap().token;
        let ask = |addr: SocketAddr, host: &'static str, path: String| {
            let cookie = format!("roll_access_{}={token}", row.id);
            async move {
                let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
                s.write_all(format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nCookie: {cookie}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
                let mut out = String::new();
                s.read_to_string(&mut out).await.unwrap();
                let location = out.lines().find_map(|l| l.strip_prefix("location: ")).map(str::to_string);
                (out.split_whitespace().nth(1).unwrap_or("").to_string(), location, out)
            }
        };

        // The app's redirect, asked of the node that doesn't hold the preview: one roll state,
        // holding the app's own.
        let (status, location, out) = ask(other, "web-pr1-shop.preview.test", "/login".into()).await;
        let location = location.unwrap_or_else(|| panic!("{out}"));
        let prefix = format!("https://accounts.google.com/o/oauth2/v2/auth?client_id=c&redirect_uri={callback}&response_type=code&state=roll1.");
        assert!(status == "302" && location.starts_with(&prefix), "{location}");
        let state = location[prefix.len() - "roll1.".len()..].to_string();
        assert_eq!(location.matches("roll1.").count(), 1, "{location}");
        let payload = state.strip_prefix("roll1.").and_then(|s| s.split_once('.')).unwrap().0;
        let wrapped: serde_json::Value = serde_json::from_slice(&base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload).unwrap()).unwrap();
        assert_eq!(wrapped["s"], "app/state-1", "wrapped once: {wrapped}");

        // The provider's answer, to the node that doesn't hold the preview: on to its own host.
        let (status, location, out) = ask(other, "oauth--prj-1.preview.test", format!("/_roll/oauth/callback?code=4%2F0Ab&state={state}")).await;
        assert_eq!((status.as_str(), location.as_deref()), ("302", Some("http://web-pr1-shop.preview.test/api/auth/callback/google?code=4%2F0Ab&state=app%2Fstate-1")), "{out}");
    }

    /// Two nodes on one previews database: `preview`'s lease on its preferred node (where
    /// rebalancing leaves it), whose runtime runs its `web` at `up`, each node's API behind
    /// `route` and `accept_forwarded` as rolld serves it. The holder's address and the other's.
    async fn two_nodes(store: &Arc<Store>, preview: &str, up: SocketAddr, container: Option<&str>) -> (SocketAddr, SocketAddr, Arc<roll_cluster::Cluster>) {
        use roll_cluster::{Cluster, ClusterConfig, Memory, MemoryStore};
        let listeners = [tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap(), tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap()];
        let backend = MemoryStore::new();
        let nodes: Vec<Arc<Cluster>> = ["a", "b"]
            .iter()
            .zip(&listeners)
            .map(|(id, l)| {
                let mut c = ClusterConfig::for_tests(*id, format!("http://{}", l.local_addr().unwrap()), "0123456789abcdef0123");
                c.handoff_timeout = Duration::from_secs(20);
                Cluster::join(Box::new(Memory::new(backend.clone())), c).unwrap()
            })
            .collect();
        let end = Instant::now() + Duration::from_secs(10);
        while nodes.iter().any(|n| n.nodes().len() < 2) && Instant::now() < end {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let key = crate::engine::preview_key(preview);
        let preferred = nodes[0].preferred(&key).expect("a preferred node").id;
        let (holder, other) = if preferred == "a" { (0, 1) } else { (1, 0) };
        nodes[holder].acquire(&key).unwrap().expect("the holder takes the preview's lease");
        let mut addrs = Vec::new();
        for (i, (l, node)) in listeners.into_iter().zip(&nodes).enumerate() {
            let rt = Runtime::new(RuntimeConfig { domain: "preview.test".into(), ..RuntimeConfig::default() }, Arc::new(code_preview::docker::Docker), Arc::new(NoTrees), store.clone());
            rt.set_cluster(node.clone());
            if i == holder {
                rt.pretend_running(preview, "web", up);
                *rt.live(preview, "web").container.lock() = container.map(str::to_string);
            }
            let app = axum::Router::new()
                .fallback(|| async { "api" })
                .layer(axum::middleware::from_fn_with_state(rt, route))
                .layer(axum::middleware::from_fn_with_state(node.clone(), roll_cluster::accept_forwarded));
            addrs.push(l.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        }
        (addrs[holder], addrs[other], nodes[holder].clone())
    }

    /// A visitor's request that reaches the node that doesn't hold the preview gets in, forwarded
    /// to the holder, and the app gets none of roll's headers: not the hop's signature
    /// (`x-roll-code-*`: the app could replay it to the API host within its minute, to any
    /// `/internal` route), nor one a visitor sent by roll's names. Nor does the app's answer speak
    /// for roll: its `x-roll-code-unavailable` doesn't have the forwarding node send a write again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_app_behind_another_node_gets_no_cluster_signature_and_cant_answer_as_a_node() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&code_sql::Target::Sqlite(dir.path().join("p.db")), Default::default()).unwrap());
        let (row, _) = store
            .create(&crate::store::New {
                project_id: "prj_1".into(),
                key: "pr1".into(),
                project_name: "shop".into(),
                repo: "acme/web".into(),
                change_id: Some("chg_1".into()),
                branch: None,
                number: Some(1),
                title: "t".into(),
                github_pr: Some(1),
                head: "cs_1".into(),
                trusted: false,
                state: crate::State::Ready,
                expires_at: None,
                created_by: "roll".into(),
            })
            .unwrap();
        store.want_service(&row.id, "web", "acme/web", "cs_1", 512, &|h| format!("http://{h}.preview.test")).unwrap();
        // The app: what it was sent, and on /busy a 503 that looks like a node's "route again".
        let heads: Arc<Mutex<Vec<String>>> = Arc::default();
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up = upstream.local_addr().unwrap();
        let seen = heads.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = upstream.accept().await else { return };
                let seen = seen.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        match s.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        }
                    }
                    let head = String::from_utf8_lossy(&buf).to_string();
                    let busy = head.split_whitespace().nth(1) == Some("/busy");
                    seen.lock().push(head);
                    let answer = if busy { "HTTP/1.1 503 Service Unavailable\r\nx-roll-code-unavailable: 1\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbusy" } else { "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nin" };
                    let _ = s.write_all(answer.as_bytes()).await;
                });
            }
        });
        let (_, other, _) = two_nodes(&store, &row.id, up, None).await;
        let token = store.access(&row.id).unwrap().unwrap().token;
        let post = |path: &'static str| {
            let cookie = format!("roll_access_{}={token}", row.id);
            async move {
                let mut s = tokio::net::TcpStream::connect(other).await.unwrap();
                let req = format!("POST {path} HTTP/1.1\r\nHost: web-pr1-shop.preview.test\r\nCookie: {cookie}\r\nx-roll-visitor: someone-else\r\nx-roll-preview-key: guessed\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}");
                s.write_all(req.as_bytes()).await.unwrap();
                let mut out = String::new();
                s.read_to_string(&mut out).await.unwrap();
                out
            }
        };
        let sent = |path: &str| heads.lock().iter().filter(|h| h.split_whitespace().nth(1) == Some(path)).cloned().collect::<Vec<_>>();

        let out = post("/internal/code/repos/r/events").await;
        assert!(out.starts_with("HTTP/1.1 200") && out.ends_with("in"), "the visitor gets in: {out}");
        let got = sent("/internal/code/repos/r/events");
        assert_eq!(got.len(), 1, "{got:?}");
        let roll: Vec<&str> = got[0].lines().filter(|l| l.to_ascii_lowercase().starts_with("x-roll-")).collect();
        assert!(roll.is_empty(), "none of roll's headers reach the app: {roll:?}");

        let out = post("/busy").await;
        assert!(out.starts_with("HTTP/1.1 503") && !out.to_ascii_lowercase().contains("x-roll-code-unavailable"), "the app's 503 is the app's: {out}");
        assert_eq!(sent("/busy").len(), 1, "a write the app answered isn't sent again");
    }

    /// A visitor who comes while the preview changes nodes waits until it has one again, through
    /// whichever node, and is let in there. (What ran here was stopped with the move, and nothing can
    /// be built in this test: the preview says so.)
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_visitor_waits_while_the_preview_moves() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&code_sql::Target::Sqlite(dir.path().join("p.db")), Default::default()).unwrap());
        let (row, _) = store
            .create(&crate::store::New {
                project_id: "prj_1".into(),
                key: "pr1".into(),
                project_name: "shop".into(),
                repo: "acme/web".into(),
                change_id: Some("chg_1".into()),
                branch: None,
                number: Some(1),
                title: "t".into(),
                github_pr: Some(1),
                head: "cs_1".into(),
                trusted: false,
                state: crate::State::Ready,
                expires_at: None,
                created_by: "roll".into(),
            })
            .unwrap();
        store.want_service(&row.id, "web", "acme/web", "cs_1", 512, &|h| format!("http://{h}.preview.test")).unwrap();
        let up = "127.0.0.1:9".parse().unwrap();
        let (holder, other, holds) = two_nodes(&store, &row.id, up, None).await;
        let key = crate::engine::preview_key(&row.id);
        let Ok(roll_cluster::Route::Local(running)) = holds.route_async(&key).await else { panic!("the holder doesn't have it") };
        // (It's placed here, so it comes back.)
        assert!(holds.handoff(&key));
        let cookie = format!("roll_access_{}={}", row.id, store.access(&row.id).unwrap().unwrap().token);
        let visits: Vec<_> = [holder, other]
            .map(|at| {
                let r = reqwest::Client::new().post(format!("http://{at}/")).header("host", "web-pr1-shop.preview.test").header("cookie", &cookie).body("{}");
                tokio::spawn(async move {
                    let r = r.send().await.unwrap();
                    (r.status().as_u16(), r.text().await.unwrap())
                })
            })
            .into();
        // Longer than a node asks again for by itself.
        tokio::time::sleep(Duration::from_secs(1)).await;
        let early = visits.iter().filter(|v| v.is_finished()).count();
        drop(running);
        for v in visits {
            let (status, page) = tokio::time::timeout(Duration::from_secs(20), v).await.expect("the visit ends").unwrap();
            assert!(early == 0 && status == 502 && page.contains("The preview didn't start"), "{early} of them early, {status}: {page}");
        }
    }

    /// An answer that is still on its way to a visitor on another node when the preview's holder
    /// stops: the preview moves at once, and the holder leaves only once the answer is sent.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_holder_that_stops_stays_for_the_answer_it_sends() {
        if !std::process::Command::new("docker").arg("info").output().is_ok_and(|o| o.status.success()) {
            assert!(std::env::var_os("ROLL_CODE_DOCKER_REQUIRED").is_none(), "docker isn't available");
            eprintln!("skipped: docker isn't available");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&code_sql::Target::Sqlite(dir.path().join("p.db")), Default::default()).unwrap());
        let (row, _) = store
            .create(&crate::store::New {
                project_id: "prj_1".into(),
                key: "pr1".into(),
                project_name: "shop".into(),
                repo: "acme/web".into(),
                change_id: Some("chg_1".into()),
                branch: None,
                number: Some(1),
                title: "t".into(),
                github_pr: Some(1),
                head: "cs_1".into(),
                trusted: false,
                state: crate::State::Ready,
                expires_at: None,
                created_by: "roll".into(),
            })
            .unwrap();
        store.want_service(&row.id, "web", "acme/web", "cs_1", 512, &|h| format!("http://{h}.preview.test")).unwrap();
        // Its container, which cuts what it sends when it's stopped: half of its answer, and the other half five seconds later.
        let docker = async |args: &[&str]| {
            let o = tokio::process::Command::new("docker").args(args).output().await.unwrap();
            assert!(o.status.success(), "docker {args:?}: {}", String::from_utf8_lossy(&o.stderr));
            String::from_utf8_lossy(&o.stdout).trim().to_string()
        };
        let name = super::container_name("web-pr1-shop");
        code_preview::docker::remove(&name).await;
        let slow = r#"mkdir -p /tmp/w/cgi-bin; printf '#!/bin/sh\necho "Content-Length: 10"; echo; printf first; sleep 5; printf " last"\n' > /tmp/w/cgi-bin/slow; chmod +x /tmp/w/cgi-bin/slow; httpd -f -p 8080 -h /tmp/w"#;
        docker(&["run", "-d", "--rm", "--name", &name, "-p", "127.0.0.1::8080", "busybox:1.37@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec", "sh", "-c", slow]).await;
        let up: SocketAddr = docker(&["port", &name, "8080/tcp"]).await.lines().next().unwrap().parse().unwrap();
        while !super::answers(up).await {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let (_, other, holder) = two_nodes(&store, &row.id, up, Some(&name)).await;
        let token = store.access(&row.id).unwrap().unwrap().token;
        let mut visitor = tokio::net::TcpStream::connect(other).await.unwrap();
        visitor.write_all(format!("GET /cgi-bin/slow HTTP/1.1\r\nHost: web-pr1-shop.preview.test\r\nCookie: roll_access_{}={token}\r\nConnection: close\r\n\r\n", row.id).as_bytes()).await.unwrap();
        let mut got = Vec::new();
        while !got.windows(5).any(|w| w == b"first") {
            let n = tokio::time::timeout(Duration::from_secs(20), visitor.read_buf(&mut got)).await.expect("the first half").unwrap();
            assert!(n > 0, "{}", String::from_utf8_lossy(&got));
        }

        let key = crate::engine::preview_key(&row.id);
        let mut drain = tokio::spawn({
            let holder = holder.clone();
            async move { holder.drain(Duration::from_secs(20)).await }
        });
        let began = Instant::now();
        while holder.owns(&key) {
            assert!(began.elapsed() < Duration::from_secs(10), "the preview moves at once");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(tokio::time::timeout(Duration::from_secs(1), &mut drain).await.is_err(), "it left with half an answer sent");
        visitor.read_to_end(&mut got).await.unwrap();
        assert!(got.ends_with(b"last"), "{}", String::from_utf8_lossy(&got));
        tokio::time::timeout(Duration::from_secs(10), drain).await.expect("it leaves once the answer is sent").unwrap();
        while code_preview::docker::running(&name).await {
            assert!(began.elapsed() < Duration::from_secs(18), "the container stops once the answer is sent");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// An app's own `roll` entries in its `Server-Timing` (another visitor's line's id, echoed)
    /// never reach the browser: only roll's does, after the app's other entries.
    #[test]
    fn an_apps_own_roll_server_timing_is_dropped() {
        let mut h = axum::http::HeaderMap::new();
        h.append("server-timing", HeaderValue::from_static("db;dur=5, roll;desc=\"bbbbbbbbbbbbbbbb\", cache;desc=\"a, b\""));
        h.append("server-timing", HeaderValue::from_static("Roll;desc=\"cccccccccccccccc\""));
        super::timed_by_roll(&mut h, "aaaaaaaaaaaaaaaa", &[]);
        let got: Vec<&str> = h.get_all("server-timing").iter().map(|v| v.to_str().unwrap()).collect();
        assert_eq!(got, ["db;dur=5, cache;desc=\"a, b\"", "roll;desc=\"aaaaaaaaaaaaaaaa\""]);
    }

    /// A preview service's host reaches its container; other hosts reach the API.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn service_hosts_reach_their_containers() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&code_sql::Target::Sqlite(dir.path().join("p.db")), Default::default()).unwrap());
        let (row, _) = store
            .create(&crate::store::New {
                project_id: "prj_1".into(),
                key: "pr1".into(),
                project_name: "shop".into(),
                repo: "acme/web".into(),
                change_id: Some("chg_1".into()),
                branch: None,
                number: Some(1),
                title: "t".into(),
                github_pr: Some(1),
                head: "cs_1".into(),
                trusted: true,
                state: crate::State::Ready,
                expires_at: None,
                created_by: "roll".into(),
            })
            .unwrap();
        store.want_service(&row.id, "web", "acme/web", "cs_1", 512, &|h| format!("http://{h}.preview.test")).unwrap();
        let rt = Runtime::new(
            RuntimeConfig { domain: "preview.test".into(), dashboard: Some("https://roll.test".into()), ..RuntimeConfig::default() },
            Arc::new(code_preview::docker::Docker),
            Arc::new(NoTrees),
            store,
        );
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up = upstream.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = upstream.accept().await else { return };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..n]).to_string();
                    let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                    let secret = if head.to_ascii_lowercase().contains("x-roll-preview-bypass") { " and the bypass secret" } else { "" };
                    let (kind, body) = match path.as_str() {
                        "/page" => ("text/html", format!("<html><BODY><p>asked for {}</p></BODY></html>", if head.to_ascii_lowercase().contains("accept-encoding: identity") { "identity" } else { "any" })),
                        _ => ("text/plain", format!("service saw {path}{secret}")),
                    };
                    let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
                });
            }
        });
        rt.pretend_running(&row.id, "web", up);
        let app = axum::Router::new().fallback(|| async { "api" }).layer(axum::middleware::from_fn_with_state(rt.clone(), route));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let get = |host: &'static str| async move {
            let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
            s.write_all(format!("GET /hello HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).await.unwrap();
            out
        };
        // Link access (the default): no token, no preview; the link's token turns into a cookie.
        let locked = get("web-pr1-shop.preview.test:7070").await;
        assert!(locked.starts_with("HTTP/1.1 401") && locked.contains("x-robots-tag: noindex"), "{locked}");
        let token = rt.store.access(&row.id).unwrap().unwrap().token;
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        s.write_all(format!("GET /hello?roll_access={token}&x=1 HTTP/1.1\r\nHost: web-pr1-shop.preview.test\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        assert!(out.starts_with("HTTP/1.1 302") && out.contains("location: /hello?x=1"), "{out}");
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        s.write_all(format!("GET /hello HTTP/1.1\r\nHost: web-pr1-shop.preview.test\r\nCookie: a=b; roll_access_{}={token}\r\nConnection: close\r\n\r\n", row.id).as_bytes()).await.unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        assert!(out.ends_with("service saw /hello"), "{out}");
        assert!(out.contains("x-robots-tag: noindex"), "never indexed, whatever the service says: {out}");
        assert!(!out.contains("content-security-policy"), "a trusted preview's pages keep only their own policy: {out}");
        // A fork's: its pages may load from and send to only the preview's own hosts.
        rt.store.update(&row.id, |r| r.trusted = false).unwrap();
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        s.write_all(format!("GET /hello HTTP/1.1\r\nHost: web-pr1-shop.preview.test\r\nCookie: roll_access_{}={token}\r\nConnection: close\r\n\r\n", row.id).as_bytes()).await.unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        assert!(out.ends_with("service saw /hello") && out.contains("content-security-policy: default-src 'self' http://web-pr1-shop.preview.test 'unsafe-inline'"), "{out}");
        rt.store.update(&row.id, |r| r.trusted = true).unwrap();
        // Automation: the project's bypass secret in a header, which the service never sees.
        let raw = |head: String| async move {
            let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
            s.write_all(head.as_bytes()).await.unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).await.unwrap();
            out
        };
        let with = |secret: &str| format!("GET /hello HTTP/1.1\r\nHost: web-pr1-shop.preview.test\r\nX-Roll-Preview-Bypass: {secret}\r\nConnection: close\r\n\r\n");
        // The feedback button: on a page a visitor through roll asked for as HTML (asked for whole),
        // its script from the preview's own host; nothing for anyone else.
        let page = |accept: &str| format!("GET /page HTTP/1.1\r\nHost: web-pr1-shop.preview.test\r\nAccept: {accept}\r\nCookie: roll_access_{}={token}\r\nConnection: close\r\n\r\n", row.id);
        let html = raw(page("text/html,*/*")).await;
        assert!(html.contains(r#"<p>asked for identity</p><script src="/__roll/feedback.js" defer></script></BODY></html>"#), "{html}");
        assert!(html.to_ascii_lowercase().contains("cache-control: private"), "only this visitor's page: {html}");
        assert!(raw(page("application/json")).await.ends_with("<p>asked for any</p></BODY></html>"), "only a browser's page");
        let framed = format!("GET /page HTTP/1.1\r\nHost: web-pr1-shop.preview.test\r\nAccept: text/html\r\nSec-Fetch-Dest: iframe\r\nCookie: roll_access_{}={token}\r\nConnection: close\r\n\r\n", row.id);
        assert!(!raw(framed).await.contains("feedback.js"), "not in an iframe or a fragment");
        let script = raw(format!("GET /__roll/feedback.js HTTP/1.1\r\nHost: web-pr1-shop.preview.test\r\nCookie: roll_access_{}={token}\r\nConnection: close\r\n\r\n", row.id)).await;
        assert!(script.contains("text/javascript") && script.contains(&format!(r#""https://roll.test/dashboard/projects/prj_1/previews?preview={}""#, row.id)), "{script}");
        assert!(raw("GET /__roll/feedback.js HTTP/1.1\r\nHost: web-pr1-shop.preview.test\r\nConnection: close\r\n\r\n".into()).await.starts_with("HTTP/1.1 401"));
        // A share link: in through its token (a cookie of its own, only for its life), out once
        // it's revoked.
        let (share, stoken) = rt.store.create_share(&row.id, rt.store.now_ms().unwrap() + 3_600_000, "ada", None, "", false).unwrap();
        let entered = raw(format!("GET /hello?roll_share={stoken} HTTP/1.1\r\nHost: web-pr1-shop.preview.test\r\nConnection: close\r\n\r\n")).await;
        assert!(entered.starts_with("HTTP/1.1 302") && entered.contains(&format!("roll_share_{}={stoken}", row.id)) && entered.contains("Max-Age=3"), "{entered}");
        let with_share = format!("GET /hello HTTP/1.1\r\nHost: web-pr1-shop.preview.test\r\nCookie: roll_share_{}={stoken}\r\nConnection: close\r\n\r\n", row.id);
        assert!(raw(with_share.clone()).await.ends_with("service saw /hello"));
        assert!(!raw(format!("GET /__roll/feedback.js HTTP/1.1\r\nHost: web-pr1-shop.preview.test\r\nCookie: roll_share_{}={stoken}\r\nConnection: close\r\n\r\n", row.id)).await.contains("GUEST"), "a link that takes no notes gives no button");
        // A link that takes notes: its guest gets the button in its own mode (posting from the
        // page), and a note only from the page's own origin.
        let (_, gtoken) = rt.store.create_share(&row.id, rt.store.now_ms().unwrap() + 3_600_000, "ada", None, "Acme's review", true).unwrap();
        let guest_script = raw(format!("GET /__roll/feedback.js HTTP/1.1\r\nHost: web-pr1-shop.preview.test\r\nCookie: roll_share_{}={gtoken}\r\nConnection: close\r\n\r\n", row.id)).await;
        assert!(guest_script.contains("const GUEST = true;"), "{guest_script}");
        let post = |origin: &str| {
            let body = r#"{"name":"Ada","path":"/","note":"Too small"}"#;
            format!("POST /__roll/notes HTTP/1.1\r\nHost: web-pr1-shop.preview.test\r\nOrigin: {origin}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCookie: roll_share_{}={gtoken}\r\nConnection: close\r\n\r\n{body}", body.len(), row.id)
        };
        assert!(raw(post("https://evil.example")).await.starts_with("HTTP/1.1 403"), "another site's page posts nothing");
        rt.store.revoke_share(&row.id, &share.id).unwrap();
        assert!(raw(with_share).await.starts_with("HTTP/1.1 401"), "revoked: out at once");
        // An earlier push past the last three: its link says it's gone and offers to start it
        // again, which only a visitor the preview's gate lets in may ask.
        let url = |h: &str| format!("http://{h}.preview.test");
        rt.store.pin(&row.id, "web", "cs_old", &url).unwrap();
        let old_host = rt.store.pinned(&row.id).unwrap().into_iter().find(|p| p.revision == "cs_old").unwrap().url.split("://").nth(1).unwrap().to_string();
        for rev in ["cs_p1", "cs_p2", "cs_p3"] {
            rt.store.pin(&row.id, "web", rev, &url).unwrap();
        }
        let gone_page = raw(format!("GET / HTTP/1.1\r\nHost: {old_host}\r\nConnection: close\r\n\r\n")).await;
        assert!(gone_page.starts_with("HTTP/1.1 410") && gone_page.contains("/__roll/start-push"), "{gone_page}");
        assert!(raw(format!("GET /__roll/start-push HTTP/1.1\r\nHost: {old_host}\r\nConnection: close\r\n\r\n")).await.starts_with("HTTP/1.1 401"), "not without the preview's access");
        // Through the link's cookie, a GET only asks (a link scanner changes nothing), and a POST
        // from another origin is refused.
        let ask = raw(format!("GET /__roll/start-push HTTP/1.1\r\nHost: {old_host}\r\nCookie: roll_access_{}={token}\r\nConnection: close\r\n\r\n", row.id)).await;
        assert!(ask.starts_with("HTTP/1.1 200") && ask.contains("method=\"post\""), "{ask}");
        let forged = raw(format!("POST /__roll/start-push HTTP/1.1\r\nHost: {old_host}\r\nOrigin: https://evil.example\r\nCookie: roll_access_{}={token}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", row.id)).await;
        assert!(forged.starts_with("HTTP/1.1 403"), "{forged}");
        // A webhook URL: its one path only, the service never seeing its token, no cookie; it
        // isn't a share link, and it's out at once when revoked.
        let (hook, htoken) = rt.store.create_webhook(&row.id, "web", "/hooks/stripe", "ada", None, "Stripe").unwrap();
        let post_hook = format!("POST /hooks/stripe?roll_hook={htoken}&x=1 HTTP/1.1\r\nHost: web-pr1-shop.preview.test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        let hooked = raw(post_hook.clone()).await;
        assert!(hooked.ends_with("service saw /hooks/stripe?x=1") && !hooked.to_ascii_lowercase().contains("set-cookie"), "{hooked}");
        assert!(raw(format!("GET /hello?roll_hook={htoken} HTTP/1.1\r\nHost: web-pr1-shop.preview.test\r\nConnection: close\r\n\r\n")).await.starts_with("HTTP/1.1 401"), "another path");
        assert!(raw(format!("GET /hello?roll_share={htoken} HTTP/1.1\r\nHost: web-pr1-shop.preview.test\r\nConnection: close\r\n\r\n")).await.starts_with("HTTP/1.1 401"), "not a share link");
        assert_eq!(rt.store.webhooks(&row.id).unwrap()[0].hits, 1);
        assert!(rt.store.webhook_live(&row.id, &htoken, "api", "/hooks/stripe").unwrap().is_none(), "its own service's path only");
        rt.store.revoke_webhook(&row.id, &hook.id).unwrap();
        assert!(raw(post_hook).await.starts_with("HTTP/1.1 401"), "revoked: out at once");
        // The notes already left on a page: for the same visitors only.
        let notes = raw(format!("GET /__roll/feedback.json?path=%2F HTTP/1.1\r\nHost: web-pr1-shop.preview.test\r\nCookie: roll_access_{}={token}\r\nConnection: close\r\n\r\n", row.id)).await;
        assert!(notes.contains("application/json") && notes.ends_with("[]"), "{notes}");
        assert!(raw("GET /__roll/feedback.json?path=%2F HTTP/1.1\r\nHost: web-pr1-shop.preview.test\r\nConnection: close\r\n\r\n".into()).await.starts_with("HTTP/1.1 401"));
        rt.store.put_settings("prj_1", &crate::Settings { feedback: false, ..Default::default() }).unwrap();
        assert!(raw(page("text/html")).await.ends_with("<p>asked for any</p></BODY></html>"), "the rule turns it off");
        let (secret, _) = rt.store.rotate_bypass("prj_1", "operator", None).unwrap();
        assert!(raw(with(&secret)).await.ends_with("service saw /hello"));
        // The team's snapshots: the project's secret only (not the link's cookie), never reaching
        // the service; past it, the engine keeps the picture (engine.rs, the_teams_snapshots_…).
        let snap = |head: &str| format!("POST /__roll/snapshot?name=checkout HTTP/1.1\r\nHost: web-pr1-shop.preview.test\r\n{head}Content-Type: image/png\r\nContent-Length: 8\r\nConnection: close\r\n\r\n\u{89}PNG\r\n\u{1a}\n");
        assert!(raw(snap(&format!("Cookie: roll_access_{}={token}\r\n", row.id))).await.starts_with("HTTP/1.1 401"), "a visitor can't send one");
        let past = raw(snap(&format!("X-Roll-Preview-Bypass: {secret}\r\n"))).await;
        assert!(!past.starts_with("HTTP/1.1 401") && !past.contains("service saw"), "{past}");
        assert!(raw(with("rpb_wrong")).await.starts_with("HTTP/1.1 401"));
        rt.store.rotate_bypass("prj_1", "operator", None).unwrap();
        assert!(raw(with(&secret)).await.starts_with("HTTP/1.1 401"), "a rotated secret stops working");
        let (secret, _) = rt.store.rotate_bypass("prj_1", "operator", None).unwrap();
        rt.store.update(&row.id, |r| r.trusted = false).unwrap();
        assert!(raw(with(&secret)).await.starts_with("HTTP/1.1 401"), "a fork's preview never opens to the secret");
        rt.store.update(&row.id, |r| r.trusted = true).unwrap();
        rt.store.put_settings("prj_1", &crate::Settings { access: crate::settings::Access::Public, ..Default::default() }).unwrap();
        assert!(get("web-pr1-shop.preview.test:7070").await.ends_with("service saw /hello"), "public previews need no link");
        assert!(get("localhost").await.ends_with("api"));
        assert!(get("nope-pr1-shop.preview.test").await.ends_with("api"), "an unknown label isn't a preview");
        // An earlier push no longer kept: its host says so (410, the latest linked), however the
        // Host header writes it (a port, a final dot, capitals); nothing else answers for it.
        let url = |h: &str| format!("http://{h}.preview.test");
        let mut evicted = Vec::new();
        for rev in ["cs_a1", "cs_a2", "cs_a3", "cs_a4"] {
            evicted.extend(rt.store.pin(&row.id, "web", rev, &url).unwrap());
        }
        let short = evicted[0].strip_prefix("web@cs_").unwrap().to_ascii_uppercase();
        let host: &'static str = Box::leak(format!("WEB-{short}-PR1-SHOP.preview.test.:7070").into_boxed_str());
        let gone = get(host).await;
        assert!(gone.starts_with("HTTP/1.1 410") && gone.contains("http://web-pr1-shop.preview.test") && gone.contains("x-robots-tag: noindex"), "{gone}");
    }

    /// A preview, its runtime (dashboard `https://roll.test`, no engine: a start fails at once) and
    /// a raw HTTP/1.1 client through [`route`], for the pages roll answers on a preview's host.
    async fn visitor_pages(trusted: bool, state: crate::State) -> (Arc<Runtime>, crate::store::Row, impl Fn(String) -> std::pin::Pin<Box<dyn std::future::Future<Output = String> + Send>>, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&code_sql::Target::Sqlite(dir.path().join("p.db")), Default::default()).unwrap());
        let (row, _) = store
            .create(&crate::store::New {
                project_id: "prj_1".into(),
                key: "pr1".into(),
                project_name: "shop".into(),
                repo: "acme/web".into(),
                change_id: Some("chg_1".into()),
                branch: None,
                number: Some(1),
                title: "t".into(),
                github_pr: Some(1),
                head: "cs_1".into(),
                trusted,
                state,
                expires_at: None,
                created_by: "roll".into(),
            })
            .unwrap();
        store.want_service(&row.id, "web", "acme/web", "cs_1", 512, &|h| format!("http://{h}.preview.test")).unwrap();
        let rt = Runtime::new(RuntimeConfig { domain: "preview.test".into(), dashboard: Some("https://roll.test".into()), ..RuntimeConfig::default() }, Arc::new(code_preview::docker::Docker), Arc::new(NoTrees), store);
        let app = axum::Router::new().fallback(|| async { "api" }).layer(axum::middleware::from_fn_with_state(rt.clone(), route));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let raw = move |head: String| -> std::pin::Pin<Box<dyn std::future::Future<Output = String> + Send>> {
            Box::pin(async move {
                let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
                s.write_all(head.as_bytes()).await.unwrap();
                let mut out = String::new();
                s.read_to_string(&mut out).await.unwrap();
                out
            })
        };
        (rt, row, raw, dir)
    }

    /// A fork's preview waiting for a writer's approval says so, naming nobody, and starts
    /// nothing; but only to a visitor its gate lets in (anyone else gets the private page), and a
    /// deleted preview's page is the 404 of a host that names none, header for header.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_preview_waiting_for_approval_says_so_only_past_its_gate() {
        let (rt, row, raw, _dir) = visitor_pages(false, crate::State::AwaitingApproval).await;
        let token = rt.store.access(&row.id).unwrap().unwrap().token;
        let get = |cookie: &str| format!("GET / HTTP/1.1\r\nHost: web-pr1-shop.preview.test\r\n{cookie}Connection: close\r\n\r\n");
        let outside = raw(get("")).await;
        assert!(outside.starts_with("HTTP/1.1 401") && !outside.to_ascii_lowercase().contains("approv"), "{outside}");
        let cookie = format!("Cookie: roll_access_{}={token}\r\n", row.id);
        let waiting = raw(get(&cookie)).await;
        assert!(waiting.starts_with("HTTP/1.1 503") && waiting.contains("Waiting for approval") && waiting.contains("a writer of the repo approves it on the change"), "{waiting}");
        assert!(waiting.contains("<svg") && waiting.contains("retry-after: 30"), "the mark, and it looks again by itself: {waiting}");
        assert!(rt.live.lock().is_empty(), "nothing of it starts");
        rt.store.update(&row.id, |r| r.desired = crate::Desired::Deleted).unwrap();
        let deleted = raw(get(&cookie)).await;
        assert!(deleted.starts_with("HTTP/1.1 404") && !deleted.to_ascii_lowercase().contains("approv"), "{deleted}");
        assert_eq!(raw(get("")).await.split_once("\r\n\r\n").map(|(_, b)| b.to_string()), deleted.split_once("\r\n\r\n").map(|(_, b)| b.to_string()), "with its access or without");
        let unknown = serve_host(rt.clone(), Request::builder().uri("/").header(header::HOST, "nope.preview.test").body(Body::empty()).unwrap()).await;
        let unknown_headers: Vec<String> = unknown.headers().iter().map(|(k, v)| format!("{k}: {}", v.to_str().unwrap())).collect();
        let unknown_body = String::from_utf8(axum::body::to_bytes(unknown.into_body(), 1 << 20).await.unwrap().to_vec()).unwrap();
        let (head, body) = deleted.split_once("\r\n\r\n").unwrap();
        let headers: Vec<&str> = head.lines().skip(1).filter(|l| !l.starts_with("date:") && !l.starts_with("connection:") && !l.starts_with("content-length:")).collect();
        assert_eq!(body, unknown_body);
        assert_eq!(headers.iter().map(|h| h.to_string()).collect::<Vec<_>>(), unknown_headers.into_iter().filter(|h| !h.starts_with("content-length:")).collect::<Vec<_>>());
    }

    /// A service that didn't start says which and at what step, never its error; a person signed
    /// in to roll who may open the project's previews gets the way to its sheet (its logs), any
    /// other visitor doesn't.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_previews_page_links_its_sheet_only_for_a_signed_in_member() {
        let (rt, row, raw, _dir) = visitor_pages(true, crate::State::Failed).await;
        for step in ["start", "data", "setup", "deploy"] {
            rt.store.mark_step(&row.id, "cs_1", step).unwrap();
        }
        rt.store.put_settings("prj_1", &crate::Settings { access: crate::settings::Access::Team, ..Default::default() }).unwrap();
        let now = rt.store.now_ms().unwrap();
        assert!(rt.store.put_visit_ticket(&crate::store::bypass_hash("rlv_f"), &row.id, "prj_1", "usr_1", "", "ses_1", now + 60_000, None).unwrap());
        assert!(rt.store.open_visit_session(&crate::store::bypass_hash("rlv_f"), &crate::store::bypass_hash("rls_f"), &row.id, now + 60_000, now).unwrap().is_some());
        let get = |cookie: &str| format!("GET / HTTP/1.1\r\nHost: web-pr1-shop.preview.test\r\n{cookie}Connection: close\r\n\r\n");
        let member = raw(get(&format!("Cookie: {}=rls_f\r\n", crate::visit::cookie(&row.id)))).await;
        assert!(member.starts_with("HTTP/1.1 502") && member.contains("<code>web</code> didn't start") && member.contains("stopped at its health check"), "{member}");
        assert!(member.contains(&format!("href=\"https://roll.test/dashboard/projects/prj_1/previews?preview={}\"", row.id)), "{member}");
        assert!(!member.contains("attached"), "its error stays in its logs: {member}");
        rt.store.put_settings("prj_1", &crate::Settings { access: crate::settings::Access::Public, ..Default::default() }).unwrap();
        let anyone = raw(get("")).await;
        assert!(anyone.starts_with("HTTP/1.1 502") && anyone.contains("<code>web</code> didn't start") && !anyone.contains("roll.test/dashboard"), "{anyone}");
    }

    /// A preview asleep for its project's spent budget (`budget_action: "sleep"`) says so to a
    /// visitor, plainly and never as a failure, and starts nothing; once someone who can write
    /// the project woke it, or the budget holds no longer, a visit starts it as any preview's
    /// does.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_preview_asleep_for_a_spent_budget_says_so_and_starts_nothing() {
        let (rt, row, raw, _dir) = visitor_pages(true, crate::State::Sleeping).await;
        rt.store.put_settings("prj_1", &crate::Settings { access: crate::settings::Access::Public, ..Default::default() }).unwrap();
        let get = || "GET / HTTP/1.1\r\nHost: web-pr1-shop.preview.test\r\nConnection: close\r\n\r\n".to_string();
        assert!(rt.store.begin_budget_sleep("prj_1", 0, 10.0).unwrap());
        let hold = rt.store.budget_sleep("prj_1").unwrap().unwrap();
        let slept = |woken: bool| serde_json::json!({ "month": hold.month, "at": hold.at, "head": "cs_1", "woken": woken });
        rt.store.set_runtime_fact(&row.id, "budget_slept", Some(&slept(false))).unwrap();
        let asleep = raw(get()).await;
        assert!(asleep.starts_with("HTTP/1.1 503") && asleep.contains("This preview is asleep") && asleep.contains("preview budget for this month is spent"), "{asleep}");
        assert!(asleep.contains("Its owners and admins can raise the budget") && !asleep.contains("didn't start") && !asleep.contains("roll.test/dashboard"), "who can, and no failure: {asleep}");
        assert!(rt.live.lock().is_empty(), "nothing of it starts");
        rt.store.set_runtime_fact(&row.id, "budget_slept", Some(&slept(true))).unwrap();
        let woken = raw(get()).await;
        assert!(!woken.contains("This preview is asleep") && !rt.live.lock().is_empty(), "woken by someone who can: a visit starts it: {woken}");
        // The budget raised before the preview's next converge: its own fact decides nothing.
        rt.store.set_runtime_fact(&row.id, "budget_slept", Some(&slept(false))).unwrap();
        assert!(raw(get()).await.contains("This preview is asleep"));
        assert!(rt.store.lift_budget_sleep("prj_1", 0).unwrap());
        assert!(!raw(get()).await.contains("This preview is asleep"), "lifted: a visit starts it");
    }

    /// A private preview's services reach each other: one calls another through the gate with the
    /// preview's key (no other preview's, none after a rebuild, none for a fork whose server
    /// reaches nothing outside); a page's preflight to a sibling is answered by roll, never the
    /// app; a visitor in at one host is handed on to the others, each with its own cookie; and
    /// their cookie lets in what the preview's own pages ask, never what another preview's do.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_private_previews_services_reach_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&code_sql::Target::Sqlite(dir.path().join("p.db")), Default::default()).unwrap());
        let new = |n: i64| crate::store::New {
            project_id: "prj_1".into(),
            key: format!("pr{n}"),
            project_name: "shop".into(),
            repo: "acme/web".into(),
            change_id: Some(format!("chg_{n}")),
            branch: None,
            number: Some(n),
            title: "t".into(),
            github_pr: Some(n),
            head: "cs_1".into(),
            trusted: true,
            state: crate::State::Ready,
            expires_at: None,
            created_by: "roll".into(),
        };
        let (row, _) = store.create(&new(1)).unwrap();
        let (other, _) = store.create(&new(2)).unwrap();
        let url = |h: &str| format!("http://{h}.preview.test");
        for (id, name) in [(&row.id, "web"), (&row.id, "api"), (&other.id, "web")] {
            store.want_service(id, name, "acme/web", "cs_1", 512, &url).unwrap();
        }
        let rt = Runtime::new(RuntimeConfig { domain: "preview.test".into(), ..RuntimeConfig::default() }, Arc::new(code_preview::docker::Docker), Arc::new(NoTrees), store);
        // Every service says what it saw of roll's own: nothing, ever.
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up = upstream.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = upstream.accept().await else { return };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
                    let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                    let roll = ["x-roll-preview-key", "roll_access", "roll_share", "roll_pass_", "roll_browser_"].iter().any(|own| head.contains(own));
                    let body = format!("service saw {path}{}", if roll { " and what is roll's" } else { "" });
                    let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
                });
            }
        });
        for (id, name) in [(&row.id, "web"), (&row.id, "api"), (&other.id, "web")] {
            rt.pretend_running(id, name, up);
        }
        let app = axum::Router::new().fallback(|| async { "api" }).layer(axum::middleware::from_fn_with_state(rt.clone(), route));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let raw = |head: String| async move {
            let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
            s.write_all(head.as_bytes()).await.unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).await.unwrap();
            out
        };
        let ask = |method: &str, host: &str, path: &str, headers: &str| format!("{method} {path} HTTP/1.1\r\nHost: {host}.preview.test\r\n{headers}Connection: close\r\n\r\n");
        let with_key = |host: &str, key: &str| ask("GET", host, "/hello", &format!("X-Roll-Preview-Key: {key}\r\n"));

        // One service calling another: the preview's key in a header, which the service never sees.
        let key = rt.store.service_key(&row.id).unwrap().unwrap();
        assert!(raw(ask("GET", "api-pr1-shop", "/hello", "")).await.starts_with("HTTP/1.1 401"), "private without it");
        let called = raw(with_key("api-pr1-shop", &key)).await;
        assert!(called.ends_with("service saw /hello") && !called.to_ascii_lowercase().contains("set-cookie"), "{called}");
        // Only its own preview's: neither way round.
        assert!(raw(with_key("web-pr2-shop", &key)).await.starts_with("HTTP/1.1 401"), "another preview refuses it");
        let others_key = rt.store.service_key(&other.id).unwrap().unwrap();
        assert!(key != others_key && raw(with_key("api-pr1-shop", &others_key)).await.starts_with("HTTP/1.1 401"), "nor does another's open this one");
        // A rebuild's services start with a new one, and the old one stops at once.
        rt.store.add_rebuild(&row.id).unwrap();
        let rebuilt = rt.store.service_key(&row.id).unwrap().unwrap();
        assert!(raw(with_key("api-pr1-shop", &key)).await.starts_with("HTTP/1.1 401"), "the key from before a rebuild");
        assert!(raw(with_key("api-pr1-shop", &rebuilt)).await.ends_with("service saw /hello"));
        // A fork's preview whose server reaches nothing outside roll (the default) holds none: its
        // code could otherwise be talked to from outside by whoever wrote it.
        rt.store.update(&row.id, |r| r.trusted = false).unwrap();
        assert!(rt.store.service_key(&row.id).unwrap().is_none());
        assert!(raw(with_key("api-pr1-shop", &rebuilt)).await.starts_with("HTTP/1.1 401"), "a fork's preview opens to no key");
        rt.store.put_settings("prj_1", &crate::Settings { egress_forks: crate::settings::EgressRule::Open, ..Default::default() }).unwrap();
        let forks = rt.store.service_key(&row.id).unwrap().unwrap();
        assert!(forks != rebuilt, "nor is it the key the repo's own code had");
        assert!(raw(with_key("api-pr1-shop", &forks)).await.ends_with("service saw /hello"), "one whose code reaches anything anyway has its own");
        assert!(raw(with_key("web-pr2-shop", &forks)).await.starts_with("HTTP/1.1 401"), "a fork's key never opens the project's own preview");
        // Nor does a fork's code register a service worker, which would read the tokens in its
        // host's navigations; the team's own code may.
        let worker = |key: &str| ask("GET", "api-pr1-shop", "/sw.js", &format!("Service-Worker: script\r\nX-Roll-Preview-Key: {key}\r\n"));
        assert!(raw(worker(&forks)).await.starts_with("HTTP/1.1 403"), "a fork's service worker");
        rt.store.put_settings("prj_1", &crate::Settings::default()).unwrap();
        rt.store.update(&row.id, |r| r.trusted = true).unwrap();
        assert!(raw(worker(&rebuilt)).await.ends_with("service saw /sw.js"));

        // roll's browser, where it's a task of its own, comes in with a run's key as a cookie
        // (docs/previews.md, "Checks on the fleet"): this preview's pages, for its minutes, reads
        // only unless the run signs in, and the service never sees it.
        let now = rt.store.now_ms().unwrap();
        let cookie = |of: &str, key: &str| format!("Cookie: a=b; roll_browser_{of}={key}\r\n");
        let browser = |method: &str, host: &str, of: &str, key: &str| ask(method, host, "/hello", &cookie(of, key));
        let mint = |writes: bool| rt.store.browser_key(&row.id, now + 60_000, writes).unwrap();
        let reads = mint(false).unwrap();
        assert!(raw(browser("GET", "api-pr1-shop", &row.id, &reads)).await.ends_with("service saw /hello"), "a page, and nothing of roll's with it");
        assert!(raw(browser("POST", "api-pr1-shop", &row.id, &reads)).await.starts_with("HTTP/1.1 401"), "a key that reads writes nothing");
        let writes = mint(true).unwrap();
        assert!(raw(browser("POST", "api-pr1-shop", &row.id, &writes)).await.ends_with("service saw /hello"), "a run that signs in may");
        assert!(raw(browser("GET", "web-pr2-shop", &other.id, &reads)).await.starts_with("HTTP/1.1 401"), "another preview refuses it");
        // A cookie's request, checked as a visitor's is: another site's page in the same browser
        // (another preview's) makes none of this one's requests with it; its own pages do.
        let from = |origin: &str| ask("GET", "api-pr1-shop", "/hello", &format!("{}Origin: {origin}\r\n", cookie(&row.id, &reads)));
        assert!(raw(from("http://web-pr2-shop.preview.test")).await.starts_with("HTTP/1.1 403"), "another preview's page");
        assert!(raw(from("http://web-pr1-shop.preview.test")).await.ends_with("service saw /hello"), "the preview's own sibling");
        // Minutes: one whose time is over opens nothing, and none is made for longer than a run's.
        let over = rt.store.browser_key(&row.id, now - 1, false).unwrap().unwrap();
        assert!(raw(browser("GET", "api-pr1-shop", &row.id, &over)).await.starts_with("HTTP/1.1 401"), "a key past its time");
        let long = rt.store.browser_key(&row.id, now + 86_400_000, false).unwrap().unwrap();
        let until: i64 = long.trim_start_matches("rpb_r").split('_').next().unwrap().parse().unwrap();
        assert!(until - now <= crate::store::BROWSER_KEY_MS + 1000, "{long}");
        // Its run over, a key stops at once, with time left: only its nonce's hash was kept.
        let ended = mint(false).unwrap();
        assert!(raw(browser("GET", "api-pr1-shop", &row.id, &ended)).await.ends_with("service saw /hello"));
        rt.store.end_browser_key(&ended);
        assert!(raw(browser("GET", "api-pr1-shop", &row.id, &ended)).await.starts_with("HTTP/1.1 401"), "a finished run's key");
        assert!(raw(browser("GET", "api-pr1-shop", &row.id, &reads)).await.ends_with("service saw /hello"), "another run's is its own");
        // A roll.toml check on the preview (`preview = true`) comes in with its run's key where
        // the bypass secret goes: this preview only, its writes too, until its run ends. It's
        // no cookie, a browser run's key is no header, and a preview of code from outside the
        // repo is given none.
        let check = |method: &str, host: &str, key: &str| ask(method, host, "/hello", &format!("{BYPASS_HEADER}: {key}\r\n"));
        let key = rt.store.check_key(&row.id, now + 60_000).unwrap().unwrap();
        assert!(raw(check("POST", "api-pr1-shop", &key)).await.ends_with("service saw /hello"), "the check's tests, as a person using it");
        assert!(raw(check("GET", "web-pr2-shop", &key)).await.starts_with("HTTP/1.1 401"), "another preview refuses it");
        assert!(raw(browser("GET", "api-pr1-shop", &row.id, &key)).await.starts_with("HTTP/1.1 401"), "a check's key is no cookie");
        assert!(raw(check("GET", "api-pr1-shop", &reads)).await.starts_with("HTTP/1.1 401"), "nor a browser run's key a header");
        rt.store.end_browser_key(&key);
        assert!(raw(check("GET", "api-pr1-shop", &key)).await.starts_with("HTTP/1.1 401"), "a finished run's key");
        rt.store.update(&row.id, |r| r.trusted = false).unwrap();
        assert!(rt.store.check_key(&row.id, now + 60_000).unwrap().is_none(), "a fork's preview gets no key");
        rt.store.update(&row.id, |r| r.trusted = true).unwrap();
        // A key from before a rebuild opens nothing after it (its run's nonce still kept).
        rt.store.add_rebuild(&row.id).unwrap();
        assert!(raw(browser("GET", "api-pr1-shop", &row.id, &reads)).await.starts_with("HTTP/1.1 401"), "the key from before a rebuild");
        // Nor does one made for the repo's own code once the preview is a fork's, or the other
        // way round (the forks' rule set open here, so it's the key itself that's refused).
        rt.store.put_settings("prj_1", &crate::Settings { egress_forks: crate::settings::EgressRule::Open, ..Default::default() }).unwrap();
        let own = mint(false).unwrap();
        rt.store.update(&row.id, |r| r.trusted = false).unwrap();
        assert!(raw(browser("GET", "api-pr1-shop", &row.id, &own)).await.starts_with("HTTP/1.1 401"), "the repo's own key on a fork's preview");
        let forks = mint(false).unwrap();
        assert!(raw(browser("GET", "api-pr1-shop", &row.id, &forks)).await.ends_with("service saw /hello"), "a fork whose rules let its code out");
        rt.store.update(&row.id, |r| r.trusted = true).unwrap();
        assert!(raw(browser("GET", "api-pr1-shop", &row.id, &forks)).await.starts_with("HTTP/1.1 401"), "a fork's key on the repo's own preview");
        // Never a preview whose code is held to roll's products: a browser task has the
        // internet. A fork's under the default, and the repo's own under `egress: "roll"`; a key
        // made before the rule closed stops with it.
        rt.store.update(&row.id, |r| r.trusted = false).unwrap();
        rt.store.put_settings("prj_1", &crate::Settings::default()).unwrap();
        assert!(mint(false).is_none());
        assert!(raw(browser("GET", "api-pr1-shop", &row.id, &forks)).await.starts_with("HTTP/1.1 401"), "its rules closed again, its key ends");
        rt.store.update(&row.id, |r| r.trusted = true).unwrap();
        let open = mint(false).unwrap();
        rt.store.put_settings("prj_1", &crate::Settings { egress: crate::settings::EgressRule::Roll, ..Default::default() }).unwrap();
        assert!(mint(false).is_none(), "the repo's own code held to roll's products gets none either");
        assert!(raw(browser("GET", "api-pr1-shop", &row.id, &open)).await.starts_with("HTTP/1.1 401"), "and one made before stops");
        // A public preview needs no key, and its app still never sees one a run was given.
        rt.store.put_settings("prj_1", &crate::Settings { access: crate::settings::Access::Public, ..Default::default() }).unwrap();
        assert!(raw(ask("GET", "api-pr1-shop", "/hello", "")).await.ends_with("service saw /hello"), "public");
        for key in [mint(false).unwrap(), "junk".to_string()] {
            let said = raw(browser("GET", "api-pr1-shop", &row.id, &key)).await;
            assert!(said.ends_with("service saw /hello"), "taken off a public preview's requests too: {said}");
        }
        rt.store.put_settings("prj_1", &crate::Settings::default()).unwrap();

        // A page's preflight to a sibling service: roll's answer, for the preview's own origin
        // only, and the service never asked.
        let preflight = |origin: &str| ask("OPTIONS", "api-pr1-shop", "/hello", &format!("Origin: {origin}\r\nAccess-Control-Request-Method: POST\r\nAccess-Control-Request-Headers: content-type, authorization\r\n"));
        let cleared = raw(preflight("http://web-pr1-shop.preview.test")).await;
        assert!(cleared.starts_with("HTTP/1.1 204") && !cleared.contains("service saw"), "{cleared}");
        for said in ["access-control-allow-origin: http://web-pr1-shop.preview.test", "access-control-allow-credentials: true", "access-control-allow-methods: POST", "access-control-allow-headers: content-type, authorization"] {
            assert!(cleared.contains(said), "{said}: {cleared}");
        }
        for origin in ["http://web-pr2-shop.preview.test", "https://evil.example"] {
            let refused = raw(preflight(origin)).await;
            assert!(refused.starts_with("HTTP/1.1 401") && !refused.contains("access-control-allow-origin"), "{origin}: {refused}");
        }
        // The request it clears still meets the gate: without the visitor's cookie for this host,
        // a 401 the page's code can read.
        let fetched = raw(ask("GET", "api-pr1-shop", "/hello", "Origin: http://web-pr1-shop.preview.test\r\n")).await;
        assert!(fetched.starts_with("HTTP/1.1 401") && fetched.contains("access-control-allow-origin: http://web-pr1-shop.preview.test") && fetched.contains("credentials"), "{fetched}");

        // A visitor in at the front end by the link's cookie: their first page load goes by the
        // API's host and back, which leaves that host a cookie of its own.
        let token = rt.store.access(&row.id).unwrap().unwrap().token;
        let cookie = format!("roll_access_{}={token}", row.id);
        let page = |cookies: &str| ask("GET", "web-pr1-shop", "/cart?x=1", &format!("Accept: text/html\r\nSec-Fetch-Dest: document\r\nCookie: {cookies}\r\n"));
        // The link followed again by someone already in: its token is off the URL before the app.
        let again = raw(ask("GET", "web-pr1-shop", &format!("/cart?roll_access={token}&x=1&roll_share=rsh_any"), &format!("Cookie: {cookie}\r\n"))).await;
        assert!(again.ends_with("service saw /cart?x=1"), "{again}");
        // Only a browser's own navigation: a script sending the cookie (it may keep none of the
        // round's) gets its page, never a redirect in circles.
        assert!(raw(ask("GET", "web-pr1-shop", "/cart?x=1", &format!("Accept: text/html\r\nCookie: {cookie}\r\n"))).await.ends_with("service saw /cart?x=1"));
        let sent = raw(page(&cookie)).await;
        let on = format!("location: http://api-pr1-shop.preview.test/__roll/pass?roll_access={token}&from=web&to=%2Fcart%3Fx%3D1");
        assert!(sent.starts_with("HTTP/1.1 302") && sent.contains(&on), "{sent}");
        let mark = sent.split(&format!("roll_pass_{}=", row.id)).nth(1).and_then(|rest| rest.split(';').next()).expect("the round is remembered").to_string();
        let landed = raw(ask("GET", "api-pr1-shop", &format!("/__roll/pass?roll_access={token}&from=web&to=%2Fcart%3Fx%3D1"), "")).await;
        assert!(landed.starts_with("HTTP/1.1 302") && landed.contains("location: http://web-pr1-shop.preview.test/cart?x=1") && landed.contains(&format!("set-cookie: {cookie}; Path=/; Max-Age=2592000; HttpOnly; SameSite=Lax")), "{landed}");
        // A share link's guest is handed on the same way, on a cookie that ends with the link.
        let (_, stoken) = rt.store.create_share(&row.id, rt.store.now_ms().unwrap() + 3_600_000, "ada", None, "", false).unwrap();
        let guest = raw(ask("GET", "api-pr1-shop", &format!("/__roll/pass?roll_share={stoken}&from=web&to=%2F"), "")).await;
        assert!(guest.contains(&format!("set-cookie: roll_share_{}={stoken}; Path=/; Max-Age=3", row.id)), "an hour, not a session's twelve: {guest}");
        assert!(rt.store.activity(&row.id).unwrap().iter().any(|a| a.message == "a share link opened it"), "followed here as at its first host");
        // Back on the page, once: the round isn't made again, and the app sees none of it.
        let back = raw(page(&format!("{cookie}; roll_pass_{}={mark}", row.id))).await;
        assert!(back.ends_with("service saw /cart?x=1"), "{back}");
        let fetched = raw(ask("GET", "api-pr1-shop", "/hello", &format!("Origin: http://web-pr1-shop.preview.test\r\nCookie: {cookie}\r\n"))).await;
        assert!(fetched.ends_with("service saw /hello"), "the page's request with credentials: {fetched}");
        // Another preview's page is the same site, so the browser sends the cookie with its
        // requests too: turned away by where they say they come from. This host's own pages aren't.
        let order = |origin: &str, site: &str| ask("POST", "api-pr1-shop", "/orders", &format!("Origin: {origin}\r\nSec-Fetch-Site: {site}\r\nCookie: {cookie}\r\nContent-Length: 0\r\n"));
        for origin in ["http://web-pr2-shop.preview.test", "https://evil.example", "null"] {
            let foreign = raw(order(origin, "same-site")).await;
            assert!(foreign.starts_with("HTTP/1.1 403") && !foreign.contains("service saw") && !foreign.contains("access-control-allow-origin"), "{origin}: {foreign}");
        }
        // A form this host's own page posts under `Referrer-Policy: no-referrer` names no origin.
        for origin in ["http://api-pr1-shop.preview.test", "null"] {
            assert!(raw(order(origin, "same-origin")).await.ends_with("service saw /orders"), "{origin}");
        }
        // A `<script src>` names no origin, and the cookie comes with it all the same. What the
        // browser says of it decides: from a page of the preview's own it goes on; from another
        // preview's it never reaches the service, whether that page names itself or leaves
        // `Referer` out (any page can), since the answer would run in it. An image nobody can
        // read goes on without one, and so does a link followed from anywhere.
        let element = |dest: &str, mode: &str, site: &str, page: &str| {
            let referer = if page.is_empty() { String::new() } else { format!("Referer: {page}\r\n") };
            ask("GET", "api-pr1-shop", "/me.js", &format!("{referer}Sec-Fetch-Site: {site}\r\nSec-Fetch-Mode: {mode}\r\nSec-Fetch-Dest: {dest}\r\nCookie: {cookie}\r\n"))
        };
        for (dest, page) in [("script", "http://web-pr2-shop.preview.test/"), ("script", ""), ("style", ""), ("image", "http://web-pr2-shop.preview.test/")] {
            let foreign = raw(element(dest, "no-cors", "same-site", page)).await;
            assert!(foreign.starts_with("HTTP/1.1 403") && !foreign.contains("service saw"), "{dest} from {page:?}: {foreign}");
        }
        for (dest, mode, site, page) in [
            ("script", "no-cors", "same-site", "http://web-pr1-shop.preview.test/cart?x=1"),
            ("script", "no-cors", "same-origin", ""),
            ("image", "no-cors", "same-site", ""),
            ("iframe", "navigate", "same-site", "http://web-pr2-shop.preview.test/"),
        ] {
            assert!(raw(element(dest, mode, site, page)).await.ends_with("service saw /me.js"), "{dest} {mode} {site} from {page:?}");
        }
        // Nothing is handed on for a token that isn't the link's, or to anywhere but the
        // preview's own hosts.
        let wrong = raw(ask("GET", "api-pr1-shop", "/__roll/pass?roll_access=nope&from=web&to=%2F%2Fevil.example", "")).await;
        assert!(wrong.starts_with("HTTP/1.1 302") && wrong.contains("location: http://web-pr1-shop.preview.test/evil.example") && !wrong.to_ascii_lowercase().contains("set-cookie"), "{wrong}");
        assert!(raw(ask("GET", "api-pr1-shop", &format!("/__roll/pass?roll_access={token}&from=nope&to=%2F"), "")).await.starts_with("HTTP/1.1 401"));

        // A signed-in person's session handed on by a one-use ticket: the next host's session
        // ends when the one it came from does, so going from host to host renews nothing.
        rt.store.put_settings("prj_1", &crate::Settings { access: crate::settings::Access::Team, ..Default::default() }).unwrap();
        let until = rt.store.now_ms().unwrap() + 90_000;
        assert!(rt.store.put_visit_ticket(&crate::store::bypass_hash("rlv_t"), &row.id, "prj_1", "usr_1", "", "ses_1", until - 30_000, Some(until)).unwrap());
        let handed = raw(ask("GET", "api-pr1-shop", "/__roll/pass?ticket=rlv_t&from=web&to=%2F", "")).await;
        let session = handed.split(&format!("{}=", crate::visit::cookie(&row.id))).nth(1).and_then(|rest| rest.split(';').next()).unwrap_or_else(|| panic!("a session of this host's: {handed}"));
        assert_eq!(rt.store.visit_session(&crate::store::bypass_hash(session), &row.id).unwrap().map(|s| s.expires_at), Some(until), "{handed}");

        // On HTTPS: a way in that says who the visitor is (a hand-on, a dashboard's ticket, a share
        // link) takes only a browser's own top-level navigation, so an image or a script on any page
        // of the preview domain signs nobody in; and every cookie of roll's is `__Host-`, so one a
        // sibling host set on the parent domain under the old name lets nobody in.
        rt.store.put_settings("prj_1", &crate::Settings::default()).unwrap();
        // Back to the link: a new token (leaving `link` gave the preview one).
        let token = rt.store.access(&row.id).unwrap().unwrap().token;
        let secure = Runtime::new(RuntimeConfig { domain: "preview.test".into(), scheme: "https".into(), ..RuntimeConfig::default() }, Arc::new(code_preview::docker::Docker), Arc::new(NoTrees), rt.store.clone());
        for name in ["web", "api"] {
            secure.pretend_running(&row.id, name, up);
        }
        let app = axum::Router::new().fallback(|| async { "api" }).layer(axum::middleware::from_fn_with_state(secure.clone(), route));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let https = |head: String| async move {
            let mut s = tokio::net::TcpStream::connect(at).await.unwrap();
            s.write_all(head.as_bytes()).await.unwrap();
            let mut out = String::new();
            s.read_to_string(&mut out).await.unwrap();
            out
        };
        const IMAGE: &str = "Sec-Fetch-Site: same-site\r\nSec-Fetch-Mode: no-cors\r\nSec-Fetch-Dest: image\r\n";
        const PAGE: &str = "Sec-Fetch-Site: cross-site\r\nSec-Fetch-Mode: navigate\r\nSec-Fetch-Dest: document\r\n";
        let set = |out: &str| out.to_ascii_lowercase().contains("set-cookie");
        let pass = format!("/__roll/pass?roll_share={stoken}&from=web&to=%2F");
        for headers in [IMAGE, ""] {
            let planted = https(ask("GET", "api-pr1-shop", &pass, headers)).await;
            assert!(planted.starts_with("HTTP/1.1 403") && !set(&planted), "{headers:?}: {planted}");
            for entry in [format!("/cart?roll_share={stoken}"), format!("/cart?roll_access={token}")] {
                let entered = https(ask("GET", "api-pr1-shop", &entry, headers)).await;
                assert!(entered.starts_with("HTTP/1.1 403") && !set(&entered) && !entered.contains("service saw"), "{entry} {headers:?}: {entered}");
            }
        }
        let passed = https(ask("GET", "api-pr1-shop", &pass, PAGE)).await;
        assert!(passed.starts_with("HTTP/1.1 302") && passed.contains(&format!("set-cookie: __Host-roll_share_{}={stoken}; Path=/; Max-Age=", row.id)) && passed.contains("; Secure"), "{passed}");
        let entered = https(ask("GET", "api-pr1-shop", &format!("/cart?roll_share={stoken}"), PAGE)).await;
        assert!(entered.contains(&format!("set-cookie: __Host-roll_share_{}={stoken};", row.id)), "{entered}");
        let entered = https(ask("GET", "api-pr1-shop", &format!("/cart?roll_access={token}"), PAGE)).await;
        assert!(entered.contains(&format!("set-cookie: __Host-roll_access_{}={token};", row.id)), "{entered}");
        let planted = https(ask("GET", "api-pr1-shop", "/hello", &format!("Cookie: roll_share_{}={stoken}\r\n", row.id))).await;
        assert!(!planted.contains("service saw"), "the old name, which any host under the domain can set: {planted}");
        let kept = https(ask("GET", "api-pr1-shop", "/hello", &format!("Cookie: __Host-roll_share_{}={stoken}; roll_access_{}={token}\r\n", row.id, row.id))).await;
        assert!(kept.ends_with("service saw /hello"), "neither reaches the app: {kept}");
        rt.store.put_settings("prj_1", &crate::Settings { access: crate::settings::Access::Team, ..Default::default() }).unwrap();
        assert!(rt.store.put_visit_ticket(&crate::store::bypass_hash("rlv_s"), &row.id, "prj_1", "usr_1", "", "ses_1", until - 30_000, Some(until)).unwrap());
        let ticket = format!("{}?ticket=rlv_s&to=%2F", crate::visit::PATH);
        let planted = https(ask("GET", "api-pr1-shop", &ticket, IMAGE)).await;
        assert!(planted.starts_with("HTTP/1.1 403") && !set(&planted), "{planted}");
        let landed = https(ask("GET", "api-pr1-shop", &ticket, PAGE)).await;
        assert!(landed.starts_with("HTTP/1.1 302") && landed.contains(&format!("set-cookie: __Host-{}=", crate::visit::cookie(&row.id))), "{landed}");
    }

    /// A service swapped for a laptop's process (`roll preview swap`) gets its requests over the
    /// laptop's HTTP/2 connection, roll's own cookie and secret taken out; given back, its
    /// container answers again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_swapped_service_is_answered_by_the_laptop_until_given_back() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&code_sql::Target::Sqlite(dir.path().join("p.db")), Default::default()).unwrap());
        let new = crate::store::New {
            project_id: "prj_1".into(),
            key: "pr1".into(),
            project_name: "shop".into(),
            repo: "acme/web".into(),
            change_id: Some("chg_1".into()),
            branch: None,
            number: Some(1),
            title: "t".into(),
            github_pr: Some(1),
            head: "cs_1".into(),
            trusted: true,
            state: crate::State::Ready,
            expires_at: None,
            created_by: "roll".into(),
        };
        let (row, _) = store.create(&new).unwrap();
        store.want_service(&row.id, "web", "acme/web", "cs_1", 512, &|h| format!("http://{h}.preview.test")).unwrap();
        let (secret, _) = store.rotate_bypass("prj_1", "operator", None).unwrap();
        let rt = Runtime::new(RuntimeConfig { domain: "preview.test".into(), ..RuntimeConfig::default() }, Arc::new(code_preview::docker::Docker), Arc::new(NoTrees), store);
        // The container.
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        rt.pretend_running(&row.id, "web", upstream.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = upstream.accept().await else { return };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let _ = s.read(&mut buf).await;
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\ncontainer").await;
                });
            }
        });
        // The laptop: an HTTP/2 server on one end of a pipe, saying what it was asked.
        let (ours, theirs) = tokio::io::duplex(64 << 10);
        tokio::spawn(async move {
            let svc = hyper::service::service_fn(|r: hyper::Request<hyper::body::Incoming>| async move {
                let said = format!("laptop saw {} {} bypass={}", r.uri().path(), r.headers().get("x-forwarded-host").and_then(|h| h.to_str().ok()).unwrap_or(""), r.headers().contains_key(BYPASS_HEADER));
                Ok::<_, std::convert::Infallible>(hyper::Response::new(axum::body::Body::from(said)))
            });
            let _ = hyper::server::conn::http2::Builder::new(hyper_util::rt::TokioExecutor::new()).serve_connection(hyper_util::rt::TokioIo::new(theirs), svc).await;
        });
        let (laptop, conn) = hyper::client::conn::http2::handshake(hyper_util::rt::TokioExecutor::new(), hyper_util::rt::TokioIo::new(ours)).await.unwrap();
        tokio::spawn(conn);
        let app = axum::Router::new().fallback(|| async { "api" }).layer(axum::middleware::from_fn_with_state(rt.clone(), route));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
        let get = || {
            let req = format!("GET /cart HTTP/1.1\r\nHost: web-pr1-shop.preview.test\r\nx-roll-preview-bypass: {secret}\r\nConnection: close\r\n\r\n");
            async move {
                let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
                s.write_all(req.as_bytes()).await.unwrap();
                let mut out = String::new();
                s.read_to_string(&mut out).await.unwrap();
                out
            }
        };
        assert!(get().await.ends_with("\r\n\r\ncontainer"));
        rt.swap(&row.id, "web", Some(laptop));
        let swapped = get().await;
        assert!(swapped.ends_with("laptop saw /cart web-pr1-shop.preview.test bypass=false"), "{swapped}");
        rt.swap(&row.id, "web", None);
        assert!(get().await.ends_with("\r\n\r\ncontainer"), "given back");
    }

    /// A page read through roll's own way in (`GET …/fetch`): past the preview's gate (no token
    /// asked), only the headers worth seeing, the body cut at its cap and said so.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_page_read_through_roll_passes_the_gate_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&code_sql::Target::Sqlite(dir.path().join("p.db")), Default::default()).unwrap());
        let new = crate::store::New {
            project_id: "prj_1".into(),
            key: "pr1".into(),
            project_name: "shop".into(),
            repo: "acme/web".into(),
            change_id: Some("chg_1".into()),
            branch: None,
            number: Some(1),
            title: "t".into(),
            github_pr: Some(1),
            head: "cs_1".into(),
            trusted: true,
            state: crate::State::Ready,
            expires_at: None,
            created_by: "roll".into(),
        };
        let (row, _) = store.create(&new).unwrap();
        store.want_service(&row.id, "web", "acme/web", "cs_1", 512, &|h| format!("http://{h}.preview.test")).unwrap();
        let rt = Runtime::new(RuntimeConfig { domain: "preview.test".into(), ..RuntimeConfig::default() }, Arc::new(code_preview::docker::Docker), Arc::new(NoTrees), store);
        let upstream = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        rt.pretend_running(&row.id, "web", upstream.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = upstream.accept().await else { return };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let big = String::from_utf8_lossy(&buf[..n]).contains("GET /big ");
                    let body = if big { "x".repeat(crate::ports::FETCH_MAX + 10) } else { "<h1>Cart</h1>".to_string() };
                    let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nSet-Cookie: s=1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
                });
            }
        });
        // Link access (the default): a visitor without the token gets a 401; roll reads the page.
        let page = rt.fetch(&row.id, "web", "", None, "/cart", false, crate::ports::FETCH_MAX).await.unwrap().unwrap();
        assert_eq!((page.status, String::from_utf8_lossy(&page.body).to_string(), page.truncated), (200, "<h1>Cart</h1>".to_string(), false));
        assert!(page.headers.iter().any(|(k, v)| k == "content-type" && v == "text/html") && !page.headers.iter().any(|(k, _)| k == "set-cookie"), "{:?}", page.headers);
        let big = rt.fetch(&row.id, "web", "", None, "/big", false, crate::ports::FETCH_MAX).await.unwrap().unwrap();
        assert_eq!((big.body.len(), big.truncated), (crate::ports::FETCH_MAX, true));
    }

    /// A screenshot run's sign-in goes to its browsers as one line of stdin (an empty one for
    /// none), checked again first: a page off the service's origin, or no steps, sends nothing.
    #[test]
    fn a_sign_in_is_one_line_checked_again() {
        use crate::settings::Step;
        let with = |page: &str, steps: Vec<Step>| crate::ports::ShotOptions { login: Some(crate::ports::Login { page: page.into(), steps }), ..Default::default() };
        let line = login_line(&with("/login", vec![Step::Type("#pw".into(), "hunter2".into()), Step::Press("Enter".into())])).unwrap();
        assert_eq!(String::from_utf8(line).unwrap(), "{\"page\":\"/login\",\"steps\":[{\"type\":[\"#pw\",\"hunter2\"]},{\"press\":\"Enter\"}]}\n");
        assert_eq!(login_line(&with("//evil.example/login", vec![Step::Press("Enter".into())])).unwrap(), b"\n");
        assert_eq!(login_line(&with("/login", vec![])).unwrap(), b"\n");
        assert_eq!(login_line(&crate::ports::ShotOptions::default()).unwrap(), b"\n");
    }

    /// A run's answer is the preview's code's: a PNG only within the cap, one printable line for
    /// the step, the text's own line breaks kept, 20 lines of errors.
    #[test]
    fn a_runs_answer_is_bounded() {
        use base64::Engine as _;
        let png = base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\n...");
        let errors: Vec<String> = (0..30).map(|i| format!("e{i}\u{1b}[31m")).collect();
        let said = serde_json::json!({ "status": 404, "step_failed": "click #x:\nnothing", "text": "Cart\nTotal 3\u{7}", "errors": errors });
        let t = tried(&format!("{png}\n{said}"));
        assert!(t.png.is_some() && t.status == 404 && t.step_failed.as_deref() == Some("click #x:nothing") && t.text == "Cart\nTotal 3" && t.errors.len() == 20 && t.errors[0] == "e0[31m", "{t:?}");
        assert!(tried(&format!("bm90IGEgcG5n\n{said}")).png.is_none(), "not a PNG");
    }

    #[test]
    fn the_feedback_tag_goes_in_as_the_page_streams() {
        let run = |chunks: &[&str]| {
            let mut t = Tagger::new();
            let mut out: Vec<u8> = chunks.iter().flat_map(|c| t.push(c.as_bytes())).collect();
            out.extend(t.finish());
            String::from_utf8(out).unwrap()
        };
        let tag = std::str::from_utf8(FEEDBACK_TAG).unwrap();
        assert_eq!(run(&["<p>a</p></bo", "dy></html>"]), format!("<p>a</p>{tag}</body></html>"));
        assert_eq!(run(&["<p>a</p>", "</BODY>", "<script>late()</script></body>"]), format!("<p>a</p>{tag}</BODY><script>late()</script></body>"));
        assert_eq!(run(&["<p>fragment</p>"]), format!("<p>fragment</p>{tag}"));
        assert_eq!(run(&["a", "b", "c"]), format!("abc{tag}"));
    }

}
