//! roll CI's runner for an owner's own machine (`roll ci runner up`; docs/code/ci-runners.md,
//! the design in docs/code/ci-agent.md, phase P1).
//!
//! - **The link.** One outbound WebSocket to `/v1/code/ci/connect`, opened with the runner's
//!   token (`rlci_…`): `hello`, then offers of the owner's jobs that a manager enabled this runner
//!   for. Nothing listens on the machine; roll never dials it. Jittered reconnects; a refused
//!   token stops it for good.
//! - **A job.** Claimed by its attempt (the fencing token roll checks on every call), its tree
//!   fetched with the attempt's own grant (once for all the jobs of a push, and only what
//!   changed since the last one held: [`trees`]), run as one container of the machine's Docker hardened
//!   exactly as roll's nodes harden a check's ([`docker::Hardening`]), its output sent as it
//!   comes, its lease renewed, its end (from Docker, never the job) reported, everything made for
//!   it removed. A lease it can't renew for a whole lease kills the job: roll has given it up.
//! - **Restarts.** Every container a previous process of this runner left is removed when roll
//!   welcomes it (they carry `sh.roll.ci-runner=<runner id>`), and so is its job directory.
//!
//! The runner needs the Docker CLI and a daemon it may use (the `docker` group, or rootless
//! Docker), never root itself. Its token never reaches `docker` or a job ([`docker::TOKEN_ENV`]).

pub mod actions;
pub mod container;
pub mod docker;
mod hosted;
mod job;
mod trees;
mod wire;

use agent_proto::ci::{CI_PROTOCOL, LinkFrame, RunnerFrame, RunnerHello};
use futures_util::{SinkExt, StreamExt};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, mpsc};
use tokio_tungstenite::tungstenite::{self, Message, client::IntoClientRequest, protocol::WebSocketConfig};

/// Largest link frame taken from roll (offers and notices are small).
const MAX_FRAME: usize = 256 << 10;
const SILENCE: Duration = Duration::from_secs(60);
const WELCOME_WAIT: Duration = Duration::from_secs(30);
// roll refuses a runner's links closer together than 2 s (429): start there.
const BACKOFF_MIN: Duration = Duration::from_secs(2);
const BACKOFF_MAX: Duration = Duration::from_secs(60);

/// What runs a job's container.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    /// The machine's Docker.
    Docker,
    /// Tests only (`ROLL_CI_RUNNER_FAKE=1`): nothing runs. The job "prints" its command with
    /// `$NAME`s replaced by its environment's values and exits with the code of a trailing
    /// `exit N` (0 without one).
    Fake,
}

/// Where roll is and who this runner is.
#[derive(Clone)]
pub struct Config {
    /// The roll API (`https://api.roll.sh`, `http://127.0.0.1:7070`).
    pub api: String,
    /// The runner's token (`rlci_…`).
    pub token: String,
    /// Jobs at once.
    pub slots: u32,
    /// Where jobs' trees go while they run (removed with them, and at every start).
    pub state: PathBuf,
    /// The `roll` this is.
    pub version: String,
    pub engine: Engine,
    /// Record what a passing job used, when roll asks for it.
    pub watch: bool,
    /// The machine this is, of roll's own (`ROLL_CI_MACHINE`, set where roll makes them): its
    /// link and its jobs go by [`hosted`]. Its Docker is on the same disk there, so jobs get layers
    /// over their tree (Docker makes the mount), not copies.
    pub machine: Option<String>,
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config").field("api", &self.api).field("slots", &self.slots).field("state", &self.state).finish_non_exhaustive()
    }
}

/// What happened, for the runner's log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Connecting,
    Connected { runner: String, name: String, owner: String },
    Disconnected { error: String, retry: Duration },
    Notice { message: String },
    /// A job started, or ended and how.
    Job { repo: String, check: String, job: String, said: String },
}

/// Why the runner stopped for good.
#[derive(Debug, thiserror::Error)]
pub enum Stop {
    #[error("roll refused this runner's token (it was revoked, or never existed): register the runner again")]
    Revoked,
    #[error("roll doesn't speak this protocol: {0}")]
    Protocol(String),
    #[error("another `roll ci runner up` with this runner's token connected to roll: one process per runner")]
    Replaced,
    #[error("{0}")]
    Config(String),
}

/// The WebSocket address of an address of the API's.
fn ws_url(at: &str) -> Result<String, Stop> {
    match (at.strip_prefix("https://"), at.strip_prefix("http://")) {
        (Some(r), _) => Ok(format!("wss://{r}")),
        (_, Some(r)) => Ok(format!("ws://{r}")),
        _ => Err(Stop::Config(format!("{at:?} isn't an http(s):// URL"))),
    }
}

/// TLS with the system's roots (and ring, or the FIPS provider a FIPS build installs).
fn tls() -> Result<Arc<tokio_rustls::rustls::ClientConfig>, Stop> {
    use tokio_rustls::rustls;
    let mut roots = rustls::RootCertStore::empty();
    for cert in rustls_native_certs::load_native_certs().certs {
        let _ = roots.add(cert);
    }
    if roots.is_empty() {
        return Err(Stop::Config("no system root certificates found for wss://".into()));
    }
    let provider = roll_tls::provider(rustls::crypto::ring::default_provider);
    let cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| Stop::Config(e.to_string()))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

type Ws = tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// A few hundred milliseconds of jitter either way, from the system's randomness.
fn jitter(d: Duration) -> Duration {
    let mut b = [0u8; 2];
    let _ = getrandom::fill(&mut b);
    let spread = d.as_millis() as u64 / 4;
    let r = u16::from_le_bytes(b) as u64 % (spread * 2 + 1);
    Duration::from_millis(d.as_millis() as u64 - spread + r)
}

/// What the link and its jobs share.
pub(crate) struct Shared {
    pub cfg: Config,
    pub http: reqwest::Client,
    pub on: Box<dyn Fn(Event) + Send + Sync>,
    /// Jobs going: their container's name, removed if the runner stops.
    pub running: Mutex<HashMap<String, String>>,
    /// Attempts already claimed by this process: an offer of one again is ignored.
    pub claimed: Mutex<HashSet<(String, u32)>>,
    /// The runner's id, once welcomed.
    pub runner: std::sync::OnceLock<String>,
    /// The key this process made when it started (never written anywhere): an attempt's values
    /// come sealed to its public half, which each claim carries.
    pub seal: (zeroize::Zeroizing<[u8; 32]>, String),
    pub trees: trees::Trees,
    /// On roll's own machine: what its jobs send, and when its link was last up.
    pub wire: wire::Wire,
    pub linked: std::sync::Mutex<std::time::Instant>,
    /// The lock on this runner's state in `--state`, held while the process runs.
    pub lock: std::sync::Mutex<Option<std::fs::File>>,
}

impl Shared {
    /// Where this runner's jobs' trees go while they run: under its id, so runners sharing a
    /// `--state` never touch each other's.
    pub(crate) fn jobs(&self) -> PathBuf {
        self.cfg.state.join(self.runner.get().map(String::as_str).unwrap_or("unwelcomed")).join("jobs")
    }
}

/// Run until `stop` resolves (Ctrl-C, SIGTERM) or roll refuses the token. Jobs going when it
/// stops are torn down: roll gives their attempts up when their leases lapse, and retries them.
pub async fn up(cfg: Config, on: impl Fn(Event) + Send + Sync + 'static, stop: impl std::future::Future<Output = ()>) -> Result<(), Stop> {
    if cfg.token.trim().is_empty() {
        return Err(Stop::Config("no runner token".into()));
    }
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| Stop::Config(e.to_string()))?;
    let shared = Arc::new(Shared {
        cfg,
        http,
        on: Box::new(on),
        running: Mutex::new(HashMap::new()),
        claimed: Mutex::new(HashSet::new()),
        runner: std::sync::OnceLock::new(),
        seal: agent_proto::seal::key_pair(),
        trees: trees::Trees::default(),
        wire: wire::Wire::default(),
        linked: std::sync::Mutex::new(std::time::Instant::now()),
        lock: std::sync::Mutex::new(None),
    });
    let links = async {
        match shared.cfg.machine.clone() {
            Some(machine) => hosted::links(shared.clone(), machine).await,
            None => links(shared.clone()).await,
        }
    };
    let result = tokio::select! {
        r = links => r,
        // Trees no job uses any more go by themselves, not only when the next job comes.
        _ = async { loop { tokio::time::sleep(Duration::from_secs(60)).await; shared.trees.sweep() } } => Ok(()),
        _ = stop => Ok(()),
    };
    let names: Vec<String> = shared.running.lock().await.values().cloned().collect();
    for name in names {
        if shared.cfg.engine == Engine::Docker {
            container::remove(&name).await;
        }
    }
    if shared.runner.get().is_some() {
        let _ = std::fs::remove_dir_all(shared.jobs());
    }
    result
}

async fn links(shared: Arc<Shared>) -> Result<(), Stop> {
    let mut backoff = BACKOFF_MIN;
    loop {
        (shared.on)(Event::Connecting);
        let error = match link(&shared).await {
            Ok(welcomed) => {
                if welcomed {
                    backoff = BACKOFF_MIN;
                }
                "the link closed".to_string()
            }
            Err(LinkEnd::Stop(s)) => return Err(s),
            Err(LinkEnd::Retry(e)) => e,
        };
        let retry = jitter(backoff);
        (shared.on)(Event::Disconnected { error, retry });
        tokio::time::sleep(retry).await;
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

enum LinkEnd {
    Retry(String),
    Stop(Stop),
}

async fn open(cfg: &Config) -> Result<Ws, LinkEnd> {
    connect(cfg, &format!("{}/v1/code/ci/connect", cfg.api.trim().trim_end_matches('/')), MAX_FRAME).await
}

/// A link to `at`, an address of the API's, opened with the runner's token.
async fn connect(cfg: &Config, at: &str, max: usize) -> Result<Ws, LinkEnd> {
    let url = ws_url(at).map_err(LinkEnd::Stop)?;
    let mut req = url.as_str().into_client_request().map_err(|e| LinkEnd::Stop(Stop::Config(format!("{url}: {e}"))))?;
    let auth = format!("Bearer {}", cfg.token).parse().map_err(|_| LinkEnd::Stop(Stop::Config("the runner token isn't a valid header".into())))?;
    req.headers_mut().insert("authorization", auth);
    let connector = if url.starts_with("wss://") { Some(tokio_tungstenite::Connector::Rustls(tls().map_err(LinkEnd::Stop)?)) } else { None };
    let ws_config = WebSocketConfig::default().max_message_size(Some(max)).max_frame_size(Some(max));
    match tokio_tungstenite::connect_async_tls_with_config(req, Some(ws_config), false, connector).await {
        Ok((ws, _)) => Ok(ws),
        Err(tungstenite::Error::Http(r)) if r.status() == 401 => Err(LinkEnd::Stop(Stop::Revoked)),
        Err(e) => Err(LinkEnd::Retry(format!("connecting to {url}: {e}"))),
    }
}

async fn hello(cfg: &Config) -> RunnerHello {
    let (cpus, memory_mb, docker, docker_error) = match cfg.engine {
        Engine::Fake => (4.0, 8192, Some("fake".to_string()), None),
        Engine::Docker => match container::machine().await {
            Ok((c, m, v)) => (c, m, Some(v), None),
            Err(e) => (0.0, 0, None, Some(format!("{e:#}"))),
        },
    };
    RunnerHello {
        protocol: CI_PROTOCOL,
        version: cfg.version.clone(),
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        slots: cfg.slots,
        cpus,
        memory_mb,
        docker,
        docker_error,
        seal_key: None,
        jobs: Vec::new(),
    }
}

fn text(f: &RunnerFrame) -> Message {
    Message::Text(serde_json::to_string(f).unwrap_or_default().into())
}

/// One connection: whether roll welcomed it, or why it ended.
async fn link(shared: &Arc<Shared>) -> Result<bool, LinkEnd> {
    let mut ws = open(&shared.cfg).await?;
    let h = hello(&shared.cfg).await;
    ws.send(text(&RunnerFrame::Hello(h))).await.map_err(|e| LinkEnd::Retry(e.to_string()))?;
    let welcome = tokio::time::timeout(WELCOME_WAIT, next(&mut ws)).await.map_err(|_| LinkEnd::Retry("no welcome".into()))?;
    let runner = match welcome {
        In::Frame(Ok(LinkFrame::Welcome { runner, name, owner, .. })) => {
            (shared.on)(Event::Connected { runner: runner.clone(), name, owner });
            runner
        }
        In::Frame(Ok(_)) => return Err(LinkEnd::Stop(Stop::Protocol("the first frame wasn't welcome".into()))),
        In::Frame(Err(why)) => return Err(LinkEnd::Retry(why)),
        In::Closed(code) => return Err(closed(code)),
    };
    // The first welcome of this process: this runner's state is locked (one process per runner
    // and `--state`), and what a previous process of it left goes.
    if shared.runner.set(runner.clone()).is_ok() {
        let lock = shared.cfg.state.join(format!("{runner}.lock"));
        let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(&lock).map_err(|e| LinkEnd::Stop(Stop::Config(format!("{}: {e}", lock.display()))))?;
        if file.try_lock().is_err() {
            return Err(LinkEnd::Stop(Stop::Config(format!("another `roll ci runner up` runs as runner {runner} with this --state ({})", lock.display()))));
        }
        *shared.lock.lock().unwrap_or_else(|e| e.into_inner()) = Some(file);
        if shared.cfg.engine == Engine::Docker {
            container::remove_leftovers(&runner).await;
        }
        let _ = std::fs::remove_dir_all(shared.jobs());
    }
    let (done_tx, mut done_rx) = mpsc::channel::<()>(64);
    loop {
        let frame = tokio::select! {
            f = tokio::time::timeout(SILENCE, next(&mut ws)) => f,
            Some(()) = done_rx.recv() => {
                let free = shared.cfg.slots.saturating_sub(shared.running.lock().await.len() as u32);
                ws.send(text(&RunnerFrame::Room { free })).await.map_err(|e| LinkEnd::Retry(e.to_string()))?;
                continue;
            }
        };
        match frame {
            Err(_) => return Err(LinkEnd::Retry("nothing from roll for a minute".into())),
            Ok(In::Closed(None)) => return Ok(true),
            Ok(In::Closed(code)) => return Err(closed(code)),
            // Something this runner doesn't read (a newer roll's): skipped.
            Ok(In::Frame(Err(_))) => {}
            Ok(In::Frame(Ok(LinkFrame::Ping))) => ws.send(text(&RunnerFrame::Pong)).await.map_err(|e| LinkEnd::Retry(e.to_string()))?,
            Ok(In::Frame(Ok(LinkFrame::Notice { message }))) => (shared.on)(Event::Notice { message }),
            // The rest is for roll's own machines.
            Ok(In::Frame(Ok(LinkFrame::Welcome { .. } | LinkFrame::Start(_) | LinkFrame::Stop { .. } | LinkFrame::Took { .. } | LinkFrame::Forget { .. } | LinkFrame::Rest))) => {}
            Ok(In::Frame(Ok(LinkFrame::Offer(offer)))) => {
                {
                    // A claim in flight holds its slot (with no container yet): roll leases a
                    // runner no more jobs than its slots, and a claim it declines is lost.
                    let mut running = shared.running.lock().await;
                    if running.len() as u32 >= shared.cfg.slots || running.contains_key(&offer.job) {
                        continue;
                    }
                    running.insert(offer.job.clone(), String::new());
                }
                {
                    let mut claimed = shared.claimed.lock().await;
                    // Offers of jobs long gone are forgotten (roll fences every attempt anyway).
                    if claimed.len() > 10_000 {
                        claimed.clear();
                    }
                    if !claimed.insert((offer.job.clone(), offer.attempt)) {
                        shared.running.lock().await.remove(&offer.job);
                        continue;
                    }
                }
                let (shared, done) = (shared.clone(), done_tx.clone());
                tokio::spawn(async move {
                    job::run(&shared, offer).await;
                    let _ = done.send(()).await;
                });
            }
        }
    }
}

/// What came from roll: a frame (or why it can't be read), or the end of the socket with its
/// close code.
enum In {
    Frame(Result<LinkFrame, String>),
    Closed(Option<u16>),
}

async fn next(ws: &mut Ws) -> In {
    loop {
        return match ws.next().await {
            Some(Ok(Message::Text(t))) => In::Frame(serde_json::from_str(t.as_str()).map_err(|e| format!("a frame that doesn't parse: {e}"))),
            Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => continue,
            Some(Ok(Message::Binary(_))) => In::Frame(Err("binary frames aren't part of the protocol".into())),
            Some(Ok(Message::Close(c))) => In::Closed(c.map(|c| u16::from(c.code))),
            Some(Err(_)) | None => In::Closed(None),
        };
    }
}

/// A closed link: 4401 means the token no longer works, 4400 a protocol roll doesn't speak.
fn closed(code: Option<u16>) -> LinkEnd {
    match code {
        Some(4401) => LinkEnd::Stop(Stop::Revoked),
        Some(4409) => LinkEnd::Stop(Stop::Replaced),
        Some(4400) => LinkEnd::Stop(Stop::Protocol("roll refused this runner's hello: update roll".into())),
        Some(c) => LinkEnd::Retry(format!("roll closed the link ({c})")),
        None => LinkEnd::Retry("the link closed".into()),
    }
}
