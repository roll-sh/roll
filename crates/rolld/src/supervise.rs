//! `rolld supervise rolld|dashboard`: what a fleet node's two containers run (deploy/cloud/README.md,
//! "Swaps"). It binds the node's shared listeners once and keeps them open, runs rolld (or the
//! dashboard's server) as its child with those sockets inherited (`ROLL_LISTEN_FDS`, listen.rs),
//! and swaps the child for another build without the task being replaced:
//!
//! 1. the fleet's desired release (`fleet/release.json` in the source: `{"image", "serve", "next"}`)
//!    names a build this node doesn't run: its files are fetched from `releases/<tag>/` and checked
//!    against the release's manifest (sha256), unless they're on disk already;
//! 2. it starts beside the running child, in the other slot (rolld: its own home, node id and
//!    `--cluster-listen` port), on the same sockets. It takes no connection until it's ready, and
//!    says so (`ROLL_READY_FILE`);
//! 3. once `serve` names it, the old child gets SIGUSR2 (the handover: it stops accepting at once,
//!    hands its leases over as on SIGTERM, and exits). Both share each socket's accept queue
//!    throughout, so no connection is refused or reset.
//!
//! `next` stages a build on every node before any hands over (deploy.sh waits for every node's
//! report, `fleet/nodes/<node>/<component>.json`); a rollback is `serve` naming the build before,
//! kept on disk. Settings for another image (the task definition moved, or this task is being
//! replaced) are ignored: the image's own build runs. What it runs only ever comes from roll's own
//! build: the release prefixes are written by the deploy role alone (the bucket's policy), and every
//! file is checked against its manifest. The swap's contract with the child is [`PROTOCOL`]: change
//! it, and the release can't be swapped onto a supervisor of the old one (deploy.sh replaces tasks).

use crate::logs::LogFormat;
use anyhow::{Context, anyhow};
use clap::{Parser, ValueEnum};
use pg_storage::{Objects, StorageConfig};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::net::SocketAddr;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::{error, info, warn};

/// The swap's contract between the supervisor and its children: the environment above, SIGUSR2,
/// the ready file. A release's manifest names the one it was built with.
pub const PROTOCOL: &str = "roll-swap-protocol-1";

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Component {
    Rolld,
    Dashboard,
}

impl Component {
    fn name(self) -> &'static str {
        match self {
            Component::Rolld => "rolld",
            Component::Dashboard => "dashboard",
        }
    }

    /// The release file it runs.
    fn file(self) -> &'static str {
        match self {
            Component::Rolld => "rolld",
            Component::Dashboard => "dashboard.tar.gz",
        }
    }
}

#[derive(Parser, Debug)]
#[command(name = "rolld supervise", about = "Run rolld or the dashboard, and swap it for another build without dropping a connection")]
pub struct SuperviseArgs {
    #[arg(value_enum)]
    component: Component,
    /// Releases and the fleet's desired release: `s3://<bucket>[/<prefix>]`, or a directory.
    #[arg(long, env = "ROLL_SWAP_SOURCE")]
    source: String,
    /// The listeners every child shares, bound here once: `[<VARIABLE>=]<address>`. With a
    /// variable (`ROLL_API=0.0.0.0:7070`), the child gets it set to the address bound (port 0 too).
    #[arg(long, env = "ROLL_SWAP_SHARE", value_delimiter = ',', required = true)]
    share: Vec<String>,
    /// Write the shared listeners' addresses here once bound (`{"<variable or address>": "<address>"}`).
    #[arg(long, env = "ROLL_SWAP_ADDR_FILE")]
    addr_file: Option<PathBuf>,
    /// rolld: each slot's own API port (`--cluster-listen`, what `ROLL_ADVERTISE_URL` names).
    #[arg(long, env = "ROLL_SWAP_SLOT_PORTS", value_delimiter = ',', default_value = "7071,7072")]
    slot_ports: Vec<u16>,
    /// Where releases, the slots' homes (rolld) and the ready files go.
    #[arg(long, env = "ROLL_SWAP_HOME", default_value = "/data")]
    home: PathBuf,
    /// The build this image carries (its tag).
    #[arg(long, env = "ROLL_COMMIT", default_value = "")]
    image: String,
    /// The image's own build: rolld's binary (default: this one) or the dashboard's directory.
    #[arg(long, env = "ROLL_SWAP_BUILTIN")]
    builtin: Option<PathBuf>,
    /// This node (reports go under it; rolld's children are `<node>-<slot>`).
    #[arg(long, env = "ROLL_NODE_ID")]
    node: Option<String>,
    /// How often the desired release is read.
    #[arg(long, env = "ROLL_SWAP_POLL_MS", default_value_t = 2000)]
    poll_ms: u64,
    /// How long a new child may take to be ready before it's given up.
    #[arg(long, env = "ROLL_SWAP_READY_TIMEOUT", default_value_t = 180)]
    ready_timeout_s: u64,
    /// No second child unless this much memory is available (MiB; 0: no check).
    #[arg(long, env = "ROLL_SWAP_MIN_MEMORY_MB", default_value_t = 0)]
    min_memory_mb: u64,
    #[arg(long, env = "ROLL_LOG_FORMAT", value_enum, default_value_t)]
    log_format: LogFormat,
}

/// `fleet/release.json`: what the fleet should run. deploy.sh writes it.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Desired {
    /// The task definition's image this is for: a supervisor of another image ignores it.
    pub image: String,
    /// The build every node serves.
    pub serve: String,
    /// A build every node starts beside it, to serve next.
    #[serde(default)]
    pub next: Option<String>,
}

/// `releases/<tag>/manifest.json`, written last when deploy.sh uploads a release.
#[derive(Clone, Debug, Deserialize, Serialize)]
struct Manifest {
    tag: String,
    #[serde(default)]
    committed_at: String,
    protocol: String,
    /// File name → sha256 (hex).
    files: BTreeMap<String, String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Nothing,
    /// Start this build beside the one serving.
    Stage(String),
    /// The staged build serves; the old one hands over.
    Handover,
    /// The staged build isn't wanted any more.
    StopStaged,
}

/// What to do next, from the desired release, this image's tag, the build serving, the staged
/// one (and whether it's ready), and a build that failed to start (not tried again until it
/// expires or the desired release changes).
pub fn decide(desired: Option<&Desired>, image: &str, serving: &str, staged: Option<(&str, bool)>, failed: Option<&str>) -> Action {
    let Some(d) = desired.filter(|d| d.image == image) else {
        return if staged.is_some() { Action::StopStaged } else { Action::Nothing };
    };
    let want = match d.serve != serving {
        true => Some((d.serve.as_str(), true)),
        false => d.next.as_deref().filter(|n| *n != serving).map(|n| (n, false)),
    };
    match (want, staged) {
        (None, None) => Action::Nothing,
        (None, Some(_)) => Action::StopStaged,
        (Some((want, serve)), Some((staged, ready))) if want == staged => match serve && ready {
            true => Action::Handover,
            false => Action::Nothing,
        },
        (Some(_), Some(_)) => Action::StopStaged,
        (Some((want, _)), None) if failed == Some(want) => Action::Nothing,
        (Some((want, _)), None) => Action::Stage(want.to_string()),
    }
}

/// A tag names a directory and object keys: hex commits and the like only.
fn valid_tag(tag: &str) -> bool {
    !tag.is_empty() && tag.len() <= 128 && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) && !tag.starts_with('.')
}

/// Where releases and the desired release are read, and reports written.
struct Source(Objects);

impl Source {
    fn open(spec: &str) -> anyhow::Result<Self> {
        let config = match spec.strip_prefix("s3://") {
            Some(rest) => {
                let (bucket, prefix) = rest.split_once('/').unwrap_or((rest, ""));
                let prefix = prefix.trim_matches('/');
                StorageConfig::S3 {
                    bucket: bucket.to_string(),
                    region: std::env::var("AWS_REGION").ok().filter(|r| !r.is_empty()),
                    endpoint: None,
                    prefix: (!prefix.is_empty()).then(|| prefix.to_string()),
                }
            }
            None => StorageConfig::Local(PathBuf::from(spec)),
        };
        Ok(Source(Objects::new(&config)?))
    }

    async fn desired(&self) -> anyhow::Result<Option<Desired>> {
        let Some(bytes) = self.0.get("fleet/release.json").await? else { return Ok(None) };
        let d: Desired = serde_json::from_slice(&bytes).context("fleet/release.json")?;
        for tag in std::iter::once(&d.serve).chain(d.next.iter()) {
            anyhow::ensure!(valid_tag(tag), "fleet/release.json names {tag:?}");
        }
        Ok(Some(d))
    }

    async fn manifest(&self, tag: &str) -> anyhow::Result<Manifest> {
        let key = format!("releases/{tag}/manifest.json");
        let bytes = self.0.get(&key).await?.ok_or_else(|| anyhow!("{key} isn't there"))?;
        let m: Manifest = serde_json::from_slice(&bytes).with_context(|| key.clone())?;
        anyhow::ensure!(m.tag == tag, "{key} is the manifest of {:?}", m.tag);
        Ok(m)
    }
}

/// A build on disk, ready to run.
#[derive(Clone, Debug)]
struct Release {
    tag: String,
    committed_at: Option<String>,
    /// rolld's binary, or the dashboard's directory.
    path: PathBuf,
}

/// A running child.
struct Child {
    tag: String,
    slot: usize,
    proc: tokio::process::Child,
    ready_file: PathBuf,
    ready: bool,
    started: Instant,
}

impl Child {
    fn signal(&self, sig: libc::c_int) {
        if let Some(pid) = self.proc.id() {
            // SAFETY: kill only sends a signal to our own child's pid.
            unsafe { libc::kill(pid as libc::pid_t, sig) };
        }
    }
}

struct Slot {
    name: &'static str,
    port: u16,
    busy: bool,
}

/// A build that failed to start, and when (tried again after [`RETRY_FAILED`], or once the desired
/// release changes).
struct Failed {
    tag: String,
    error: String,
    at: Instant,
    desired: Option<Desired>,
}

const RETRY_FAILED: Duration = Duration::from_secs(300);

#[derive(Clone, Debug, PartialEq, Serialize)]
struct Report {
    protocol: &'static str,
    node: String,
    component: &'static str,
    image: String,
    serving: String,
    serving_ready: bool,
    staged: Option<String>,
    staged_ready: bool,
    /// Old children still handing over.
    retiring: usize,
    failed: Option<String>,
    error: Option<String>,
    at: u64,
}

/// What stays the same for the supervisor's life: its settings, the source, the shared sockets.
struct Ctx {
    args: SuperviseArgs,
    source: Source,
    /// Kept open for good: the children's listeners.
    _shared: Vec<std::net::TcpListener>,
    fds: Vec<RawFd>,
    listen_fds: String,
    /// Variables the children get set to a shared listener's address.
    share_env: Vec<(String, String)>,
    image: String,
    node: String,
    slots: Vec<Slot>,
}

struct Supervisor {
    ctx: Ctx,
    current: Child,
    staged: Option<Child>,
    previous: Option<String>,
    failed: Option<Failed>,
    desired: Option<Desired>,
    read_at: Option<Instant>,
    retiring: usize,
    freed_tx: mpsc::UnboundedSender<usize>,
    freed: mpsc::UnboundedReceiver<usize>,
    reported: Option<(Report, Instant)>,
}

enum Event {
    Stop,
    CurrentExited(std::io::Result<ExitStatus>),
    StagedExited(std::io::Result<ExitStatus>),
    Freed(usize),
    Tick,
}

/// `rolld supervise …` (`argv` from `supervise` on). Returns the exit code.
pub async fn main(argv: impl Iterator<Item = OsString>) -> anyhow::Result<i32> {
    let args = SuperviseArgs::parse_from(argv);
    crate::logs::init(args.log_format);
    Supervisor::start(args).await?.run().await
}

fn exit_code(s: &std::io::Result<ExitStatus>) -> i32 {
    match s {
        Ok(s) => s.code().unwrap_or_else(|| 128 + s.signal().unwrap_or(0)),
        Err(_) => 1,
    }
}

fn now_s() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// MiB of memory available on this machine, where the kernel says.
fn available_memory_mb() -> Option<u64> {
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = info.lines().find(|l| l.starts_with("MemAvailable:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb / 1024)
}

/// `http://10.0.0.5:7070` with the port `port`.
fn with_port(url: &str, port: u16) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("http", url));
    let host = rest.trim_end_matches('/');
    let host = match host.rsplit_once(':') {
        Some((h, p)) if p.bytes().all(|b| b.is_ascii_digit()) && !h.is_empty() => h,
        _ => host,
    };
    format!("{scheme}://{host}:{port}")
}

async fn sha256_file(path: &Path) -> anyhow::Result<String> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
        let mut f = std::fs::File::open(&path)?;
        let mut h = Sha256::new();
        std::io::copy(&mut f, &mut h)?;
        Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
    })
    .await?
}

async fn remove_dir(path: PathBuf) {
    let p = path.clone();
    match tokio::task::spawn_blocking(move || std::fs::remove_dir_all(&p)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {}
        Ok(Err(e)) => warn!(path = %path.display(), error = %e, "supervise: couldn't remove a directory"),
        Err(e) => warn!(path = %path.display(), error = %e, "supervise: couldn't remove a directory"),
    }
}

impl Supervisor {
    async fn start(args: SuperviseArgs) -> anyhow::Result<Self> {
        let component = args.component;
        let source = Source::open(&args.source)?;
        let (mut shared, mut bound, mut share_env, mut addrs) = (Vec::new(), Vec::new(), Vec::new(), serde_json::Map::new());
        for spec in args.share.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
            let (var, addr) = match spec.split_once('=') {
                Some((v, a)) => (Some(v.to_string()), a),
                None => (None, spec),
            };
            let addr: SocketAddr = addr.parse().with_context(|| format!("ROLL_SWAP_SHARE: {spec:?}"))?;
            let socket = if addr.is_ipv4() { tokio::net::TcpSocket::new_v4() } else { tokio::net::TcpSocket::new_v6() }?;
            socket.set_reuseaddr(true)?;
            socket.bind(addr).with_context(|| format!("bind {addr}"))?;
            let listener = socket.listen(1024)?.into_std()?;
            let actual = listener.local_addr()?;
            addrs.insert(var.clone().unwrap_or_else(|| addr.to_string()), actual.to_string().into());
            if let Some(v) = var {
                share_env.push((v, actual.to_string()));
            }
            bound.push(actual);
            shared.push(listener);
        }
        anyhow::ensure!(!shared.is_empty(), "ROLL_SWAP_SHARE names no listener");
        let fds: Vec<RawFd> = shared.iter().map(|l| l.as_raw_fd()).collect();
        let listen_fds = bound.iter().zip(&fds).map(|(a, fd)| format!("{a}={fd}")).collect::<Vec<_>>().join(",");
        if let Some(path) = &args.addr_file {
            let tmp = path.with_extension("tmp");
            std::fs::write(&tmp, serde_json::to_vec(&addrs)?).and_then(|()| std::fs::rename(&tmp, path)).with_context(|| format!("{}", path.display()))?;
        }
        let ports = match component {
            Component::Rolld => {
                anyhow::ensure!(args.slot_ports.len() == 2, "ROLL_SWAP_SLOT_PORTS: two ports, one per slot");
                args.slot_ports.clone()
            }
            Component::Dashboard => vec![0, 0],
        };
        let slots = vec![Slot { name: "a", port: ports[0], busy: false }, Slot { name: "b", port: ports[1], busy: false }];
        let image = if args.image.is_empty() { "local".to_string() } else { args.image.clone() };
        let node = args.node.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| "local".to_string());
        anyhow::ensure!(valid_tag(&node), "ROLL_NODE_ID {node:?}");
        for dir in [args.home.join("releases").join(component.name()), args.home.join("swap")] {
            tokio::fs::create_dir_all(&dir).await.with_context(|| format!("{}", dir.display()))?;
        }
        let (freed_tx, freed) = mpsc::unbounded_channel();
        info!(component = component.name(), image = %image, node = %node, share = %listen_fds, "supervise: listening");

        // What to run first: the fleet's build, if it's for this image (and fetches), else the
        // image's own.
        let mut desired = None;
        for attempt in 0..5 {
            match tokio::time::timeout(Duration::from_secs(5), source.desired()).await {
                Ok(Ok(d)) => {
                    desired = d;
                    break;
                }
                Ok(Err(e)) => warn!(attempt, error = %format!("{e:#}"), "supervise: couldn't read the desired release"),
                Err(_) => warn!(attempt, "supervise: reading the desired release timed out"),
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        let mut ctx = Ctx { args, source, _shared: shared, fds, listen_fds, share_env, image, node, slots };
        let want = desired.as_ref().filter(|d| d.image == ctx.image).map(|d| d.serve.clone()).unwrap_or_else(|| ctx.image.clone());
        let mut failed = None;
        let release = match ctx.prepare(&want).await {
            Ok(r) => r,
            Err(e) => {
                error!(tag = %want, error = %format!("{e:#}"), "supervise: the fleet's build can't run here; running the image's own");
                failed = Some(Failed { tag: want.clone(), error: format!("{e:#}"), at: Instant::now(), desired: desired.clone() });
                ctx.prepare(&ctx.image.clone()).await?
            }
        };
        // The other slot's home is what a process before this task left.
        if component == Component::Rolld {
            remove_dir(ctx.home_of(1)).await;
        }
        let current = ctx.spawn(&release, 0).await?;
        let mut sup = Supervisor {
            ctx,
            current,
            staged: None,
            previous: None,
            failed,
            desired,
            read_at: Some(Instant::now()),
            retiring: 0,
            freed_tx,
            freed,
            reported: None,
        };
        sup.report().await;
        Ok(sup)
    }
}

impl Ctx {

    fn component(&self) -> Component {
        self.args.component
    }

    fn home_of(&self, slot: usize) -> PathBuf {
        self.args.home.join(self.slots[slot].name)
    }

    fn release_dir(&self, tag: &str) -> PathBuf {
        self.args.home.join("releases").join(self.component().name()).join(tag)
    }

    /// Build `tag` on disk: the image's own, one fetched before, or fetched now and checked.
    async fn prepare(&self, tag: &str) -> anyhow::Result<Release> {
        let c = self.component();
        if tag == self.image {
            let path = match (&self.args.builtin, c) {
                (Some(p), _) => p.clone(),
                (None, Component::Rolld) => std::env::current_exe()?,
                (None, Component::Dashboard) => PathBuf::from("/opt/roll/dashboard"),
            };
            return Ok(Release { tag: tag.to_string(), committed_at: None, path });
        }
        anyhow::ensure!(valid_tag(tag), "release {tag:?}");
        let dir = self.release_dir(tag);
        let run = |dir: &Path| match c {
            Component::Rolld => dir.join("rolld"),
            Component::Dashboard => dir.join("dashboard"),
        };
        if let Ok(bytes) = tokio::fs::read(dir.join("manifest.json")).await {
            let m: Manifest = serde_json::from_slice(&bytes)?;
            return Ok(Release { tag: tag.to_string(), committed_at: Some(m.committed_at).filter(|c| !c.is_empty()), path: run(&dir) });
        }
        let fetch = async {
            let m = self.source.manifest(tag).await?;
            anyhow::ensure!(m.protocol == PROTOCOL, "release {tag} speaks {:?}, this supervisor {PROTOCOL}", m.protocol);
            let want = m.files.get(c.file()).ok_or_else(|| anyhow!("release {tag} has no {}", c.file()))?.clone();
            let tmp = dir.with_extension("tmp");
            remove_dir(tmp.clone()).await;
            tokio::fs::create_dir_all(&tmp).await?;
            let file = tmp.join(c.file());
            let key = format!("releases/{tag}/{}", c.file());
            let started = Instant::now();
            let out = tokio::fs::File::create(&file).await?;
            let bytes = self.source.0.download(&key, out).await.with_context(|| key.clone())?;
            let got = sha256_file(&file).await?;
            anyhow::ensure!(got == want, "{key}: sha256 {got}, its manifest says {want}");
            match c {
                Component::Rolld => {
                    use std::os::unix::fs::PermissionsExt;
                    tokio::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).await?;
                }
                Component::Dashboard => {
                    let to = tmp.join("dashboard");
                    tokio::fs::create_dir_all(&to).await?;
                    let st = tokio::process::Command::new("tar").arg("-xzf").arg(&file).arg("-C").arg(&to).status().await?;
                    anyhow::ensure!(st.success(), "unpacking {key}: tar {st}");
                    tokio::fs::remove_file(&file).await?;
                }
            }
            // The manifest last: a directory with one is complete.
            tokio::fs::write(tmp.join("manifest.json"), serde_json::to_vec(&m)?).await?;
            remove_dir(dir.clone()).await;
            tokio::fs::rename(&tmp, &dir).await?;
            info!(tag, bytes, ms = started.elapsed().as_millis() as u64, "supervise: fetched a release");
            Ok(Release { tag: tag.to_string(), committed_at: Some(m.committed_at).filter(|c| !c.is_empty()), path: run(&dir) })
        };
        tokio::time::timeout(Duration::from_secs(180), fetch).await.map_err(|_| anyhow!("fetching release {tag} timed out"))?
    }

    async fn spawn(&mut self, r: &Release, slot: usize) -> anyhow::Result<Child> {
        let c = self.component();
        let name = self.slots[slot].name;
        let ready_file = self.args.home.join("swap").join(format!("{}-{name}.ready", c.name()));
        let _ = tokio::fs::remove_file(&ready_file).await;
        let mut cmd = match c {
            Component::Rolld => {
                let home = self.home_of(slot);
                tokio::fs::create_dir_all(&home).await?;
                let mut cmd = tokio::process::Command::new(&r.path);
                cmd.env("ROLL_HOME", &home).env("ROLL_CLUSTER_LISTEN", format!("0.0.0.0:{}", self.slots[slot].port));
                if self.args.node.as_deref().is_some_and(|n| !n.is_empty()) {
                    cmd.env("ROLL_NODE_ID", format!("{}-{name}", self.node));
                }
                if let Some(url) = std::env::var("ROLL_ADVERTISE_URL").ok().filter(|u| !u.is_empty()) {
                    cmd.env("ROLL_ADVERTISE_URL", with_port(&url, self.slots[slot].port));
                }
                cmd
            }
            Component::Dashboard => {
                let mut cmd = tokio::process::Command::new("node");
                cmd.arg(r.path.join("server.mjs")).current_dir(&r.path);
                cmd
            }
        };
        cmd.envs(self.share_env.iter().map(|(k, v)| (k, v)));
        cmd.env("ROLL_LISTEN_FDS", &self.listen_fds).env("ROLL_READY_FILE", &ready_file).env("ROLL_COMMIT", &r.tag);
        match &r.committed_at {
            Some(at) => cmd.env("ROLL_COMMITTED_AT", at),
            // The image's own build has the image's; another's isn't known.
            None if r.tag != self.image => cmd.env_remove("ROLL_COMMITTED_AT"),
            None => &mut cmd,
        };
        // The shared sockets stay open across exec in the child (and only there).
        let fds = self.fds.clone();
        // SAFETY: between fork and exec, fcntl only clears the close-on-exec flag of descriptors
        // this process owns.
        unsafe {
            cmd.pre_exec(move || {
                for fd in &fds {
                    if libc::fcntl(*fd, libc::F_SETFD, 0) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let proc = cmd.spawn().with_context(|| format!("starting {}", r.path.display()))?;
        self.slots[slot].busy = true;
        info!(component = c.name(), tag = %r.tag, slot = name, pid = proc.id(), "supervise: started");
        Ok(Child { tag: r.tag.clone(), slot, proc, ready_file, ready: false, started: Instant::now() })
    }

    fn free_slot(&self) -> Option<usize> {
        self.slots.iter().position(|s| !s.busy)
    }
}

impl Supervisor {
    /// Stop `child` with `sig` (SIGUSR2: hand over; SIGTERM: stop), and free its slot once it's
    /// gone (rolld: its home, a cache, goes with it).
    fn retire(&mut self, mut child: Child, sig: libc::c_int) {
        child.signal(sig);
        self.retiring += 1;
        let home = (self.ctx.component() == Component::Rolld).then(|| self.ctx.home_of(child.slot));
        let tx = self.freed_tx.clone();
        tokio::spawn(async move {
            let st = child.proc.wait().await;
            info!(tag = %child.tag, code = exit_code(&st), "supervise: an old child is gone");
            let _ = tokio::fs::remove_file(&child.ready_file).await;
            if let Some(home) = home {
                remove_dir(home).await;
            }
            let _ = tx.send(child.slot);
        });
    }

    async fn run(mut self) -> anyhow::Result<i32> {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate())?;
        let mut int = signal(SignalKind::interrupt())?;
        let mut tick = tokio::time::interval(Duration::from_millis(200));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let event = tokio::select! {
                _ = term.recv() => Event::Stop,
                _ = int.recv() => Event::Stop,
                s = self.current.proc.wait() => Event::CurrentExited(s),
                s = async { match self.staged.as_mut() { Some(c) => c.proc.wait().await, None => std::future::pending().await } } => Event::StagedExited(s),
                Some(slot) = self.freed.recv() => Event::Freed(slot),
                _ = tick.tick() => Event::Tick,
            };
            match event {
                Event::Stop => return Ok(self.shutdown().await),
                Event::CurrentExited(s) => {
                    error!(tag = %self.current.tag, code = exit_code(&s), "supervise: the serving child exited");
                    if let Some(staged) = self.staged.take() {
                        self.retire(staged, libc::SIGTERM);
                    }
                    self.wait_retiring().await;
                    return Ok(exit_code(&s).max(1));
                }
                Event::StagedExited(s) => {
                    let staged = self.staged.take().expect("a staged child exited");
                    self.ctx.slots[staged.slot].busy = false;
                    let error = format!("it exited with {} before it was ready", exit_code(&s));
                    error!(tag = %staged.tag, %error, "supervise: a new build failed to start");
                    self.failed = Some(Failed { tag: staged.tag, error, at: Instant::now(), desired: self.desired.clone() });
                    let _ = tokio::fs::remove_file(&staged.ready_file).await;
                    if self.ctx.component() == Component::Rolld {
                        remove_dir(self.ctx.home_of(staged.slot)).await;
                    }
                    self.report().await;
                }
                Event::Freed(slot) => {
                    self.ctx.slots[slot].busy = false;
                    self.retiring -= 1;
                    self.report().await;
                }
                Event::Tick => self.tick().await,
            }
        }
    }

    async fn tick(&mut self) {
        for child in std::iter::once(&mut self.current).chain(self.staged.as_mut()) {
            if !child.ready && tokio::fs::try_exists(&child.ready_file).await.unwrap_or(false) {
                child.ready = true;
                info!(tag = %child.tag, ms = child.started.elapsed().as_millis() as u64, "supervise: ready");
            }
        }
        let timeout = Duration::from_secs(self.ctx.args.ready_timeout_s);
        if self.staged.as_ref().is_some_and(|c| !c.ready && c.started.elapsed() > timeout) {
            let staged = self.staged.take().expect("checked");
            let error = format!("not ready after {}s", timeout.as_secs());
            error!(tag = %staged.tag, %error, "supervise: giving a new build up");
            self.failed = Some(Failed { tag: staged.tag.clone(), error, at: Instant::now(), desired: self.desired.clone() });
            self.retire(staged, libc::SIGTERM);
        }
        if self.read_at.is_none_or(|t| t.elapsed() >= Duration::from_millis(self.ctx.args.poll_ms)) {
            self.read_at = Some(Instant::now());
            match tokio::time::timeout(Duration::from_secs(10), self.ctx.source.desired()).await {
                Ok(Ok(d)) => self.desired = d,
                Ok(Err(e)) => warn!(error = %format!("{e:#}"), "supervise: couldn't read the desired release"),
                Err(_) => warn!("supervise: reading the desired release timed out"),
            }
        }
        if self.failed.as_ref().is_some_and(|f| f.at.elapsed() > RETRY_FAILED || f.desired != self.desired) {
            self.failed = None;
        }
        let action = decide(
            self.desired.as_ref(),
            &self.ctx.image,
            &self.current.tag,
            self.staged.as_ref().map(|c| (c.tag.as_str(), c.ready)),
            self.failed.as_ref().map(|f| f.tag.as_str()),
        );
        match action {
            Action::Nothing => {}
            Action::Stage(tag) => self.stage(tag).await,
            Action::Handover => {
                let new = self.staged.take().expect("handover with a staged child");
                let old = std::mem::replace(&mut self.current, new);
                info!(from = %old.tag, to = %self.current.tag, "supervise: handing over");
                self.previous = Some(old.tag.clone());
                self.retire(old, libc::SIGUSR2);
                self.prune().await;
            }
            Action::StopStaged => {
                let staged = self.staged.take().expect("a staged child");
                info!(tag = %staged.tag, "supervise: the staged build isn't wanted any more");
                self.retire(staged, libc::SIGUSR2);
            }
        }
        self.report().await;
    }

    async fn stage(&mut self, tag: String) {
        // An old child still handing over holds the other slot: wait for it.
        let Some(slot) = self.ctx.free_slot() else { return };
        let desired = self.desired.clone();
        let fail = |error: String| Failed { tag: tag.clone(), error, at: Instant::now(), desired };
        if self.ctx.args.min_memory_mb > 0
            && let Some(mb) = available_memory_mb()
            && mb < self.ctx.args.min_memory_mb
        {
            let error = format!("{mb} MiB of memory available, {} needed for a second process", self.ctx.args.min_memory_mb);
            warn!(%tag, %error, "supervise: not starting a new build");
            self.failed = Some(fail(error));
            return;
        }
        info!(%tag, slot = self.ctx.slots[slot].name, "supervise: starting a new build beside the one serving");
        let started = match self.ctx.prepare(&tag).await {
            Ok(r) => self.ctx.spawn(&r, slot).await,
            Err(e) => Err(e),
        };
        match started {
            Ok(child) => self.staged = Some(child),
            Err(e) => {
                let error = format!("{e:#}");
                error!(%tag, %error, "supervise: a new build can't start");
                self.failed = Some(fail(error));
            }
        }
    }

    /// Releases on disk but the ones serving, staged and before: a rollback's is kept.
    async fn prune(&self) {
        let keep: Vec<&str> = [Some(self.current.tag.as_str()), self.staged.as_ref().map(|c| c.tag.as_str()), self.previous.as_deref()].into_iter().flatten().collect();
        let dir = self.ctx.args.home.join("releases").join(self.ctx.component().name());
        let Ok(mut entries) = tokio::fs::read_dir(&dir).await else { return };
        while let Ok(Some(e)) = entries.next_entry().await {
            let name = e.file_name().to_string_lossy().into_owned();
            if !keep.contains(&name.as_str()) {
                remove_dir(e.path()).await;
            }
        }
    }

    async fn wait_retiring(&mut self) {
        while self.retiring > 0 {
            match self.freed.recv().await {
                Some(slot) => {
                    self.ctx.slots[slot].busy = false;
                    self.retiring -= 1;
                }
                None => break,
            }
        }
    }

    /// SIGTERM: every child drains as a stopping node does; the serving one's exit is ours.
    async fn shutdown(mut self) -> i32 {
        info!("supervise: stopping");
        self.current.signal(libc::SIGTERM);
        if let Some(staged) = self.staged.take() {
            self.retire(staged, libc::SIGTERM);
        }
        let st = self.current.proc.wait().await;
        self.wait_retiring().await;
        exit_code(&st)
    }

    async fn report(&mut self) {
        let mut r = Report {
            protocol: PROTOCOL,
            node: self.ctx.node.clone(),
            component: self.ctx.component().name(),
            image: self.ctx.image.clone(),
            serving: self.current.tag.clone(),
            serving_ready: self.current.ready,
            staged: self.staged.as_ref().map(|c| c.tag.clone()),
            staged_ready: self.staged.as_ref().is_some_and(|c| c.ready),
            retiring: self.retiring,
            failed: self.failed.as_ref().map(|f| f.tag.clone()),
            error: self.failed.as_ref().map(|f| f.error.clone()),
            at: 0,
        };
        if self.reported.as_ref().is_some_and(|(last, at)| *last == r && at.elapsed() < Duration::from_secs(60)) {
            return;
        }
        let same = r.clone();
        r.at = now_s();
        let key = format!("fleet/nodes/{}/{}.json", self.ctx.node, self.ctx.component().name());
        let body = match serde_json::to_vec(&r) {
            Ok(b) => b,
            Err(e) => return warn!(error = %e, "supervise: report"),
        };
        match tokio::time::timeout(Duration::from_secs(10), self.ctx.source.0.put(&key, body.into())).await {
            Ok(Ok(())) => self.reported = Some((same, Instant::now())),
            Ok(Err(e)) => warn!(error = %format!("{e:#}"), "supervise: couldn't write this node's report"),
            Err(_) => warn!("supervise: writing this node's report timed out"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(serve: &str, next: Option<&str>) -> Desired {
        Desired { image: "img".into(), serve: serve.into(), next: next.map(Into::into) }
    }

    #[test]
    fn a_deploy_stages_then_hands_over_and_a_rollback_goes_back() {
        // Nothing to do while the fleet serves what this node does.
        assert_eq!(decide(Some(&d("a", None)), "img", "a", None, None), Action::Nothing);
        // `next`: start it beside, and wait for it, even once ready, until `serve` names it.
        assert_eq!(decide(Some(&d("a", Some("b"))), "img", "a", None, None), Action::Stage("b".into()));
        assert_eq!(decide(Some(&d("a", Some("b"))), "img", "a", Some(("b", true)), None), Action::Nothing);
        assert_eq!(decide(Some(&d("b", None)), "img", "a", Some(("b", false)), None), Action::Nothing);
        assert_eq!(decide(Some(&d("b", None)), "img", "a", Some(("b", true)), None), Action::Handover);
        // `serve` naming a build not staged (a rollback, a node that missed `next`): start it, then hand over.
        assert_eq!(decide(Some(&d("a", None)), "img", "b", None, None), Action::Stage("a".into()));
        // A deploy given up before the flip, or changed to another build: the staged one goes.
        assert_eq!(decide(Some(&d("a", None)), "img", "a", Some(("b", true)), None), Action::StopStaged);
        assert_eq!(decide(Some(&d("a", Some("c"))), "img", "a", Some(("b", true)), None), Action::StopStaged);
        // A build that failed to start isn't tried again by itself.
        assert_eq!(decide(Some(&d("a", Some("b"))), "img", "a", None, Some("b")), Action::Nothing);
        // Settings for another image (this task is being replaced, or replaces): its own build.
        assert_eq!(decide(Some(&Desired { image: "other".into(), ..d("b", None) }), "img", "img", None, None), Action::Nothing);
        assert_eq!(decide(None, "img", "img", Some(("b", true)), None), Action::StopStaged);
    }

    #[test]
    fn the_advertised_url_takes_the_slots_port() {
        assert_eq!(with_port("http://10.0.0.5:7070", 7071), "http://10.0.0.5:7071");
        assert_eq!(with_port("http://10.0.0.5", 7072), "http://10.0.0.5:7072");
        assert!(!valid_tag("../x") && !valid_tag("") && valid_tag("4b5ed8475c21785f6381d5594c584b12a5dee261"));
    }
}
