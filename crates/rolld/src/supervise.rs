//! `rolld supervise rolld|dashboard`: what a fleet node's two containers run (deploy/cloud/README.md,
//! "Swaps"). It binds the node's shared listeners once and keeps them open, runs rolld (or the
//! dashboard's server) as its child with those sockets inherited (`ROLL_LISTEN_FDS`, listen.rs),
//! and swaps the child for another build without the task being replaced:
//!
//! 1. the fleet's record (`fleet/release.json` in the source, [`Desired`]) names a build for this
//!    node to start beside the one serving (`next`): its files are fetched from `releases/<tag>/`
//!    and checked against the release's manifest (sha256), in the background;
//! 2. it starts in another slot (rolld: its own home, node id and `--cluster-listen` port), on the
//!    same sockets, held: it takes no connection until it's told to (`ROLL_SWAP_HOLD`), and says
//!    when it could (`ROLL_READY_FILE`). A staged build given up has taken nothing;
//! 3. once the record says this node serves it (deploy.sh flips nodes one at a time, `nodes`), it
//!    gets SIGHUP (take connections), says it does (`ROLL_SERVING_FILE`), and the old child gets
//!    SIGUSR2 (the handover: it stops accepting at once, hands its leases over as on SIGTERM, and
//!    exits). The sockets stay open in the supervisor throughout, so no connection is refused. (When
//!    the node stops it lets go of them: a connection that comes after the child's own are closed
//!    is refused.)
//!
//! A child that dies after serving well for a while is started again here, on the sockets still open
//! ([`Supervisor::restart`]): seconds, where the task's replacement takes most of a minute, long
//! enough for one bad request to take the next nodes down too (23 December 2026).
//!
//! A rollback is the same steps back to the build before (kept on disk; `back` lets it start
//! whatever memory is free). A record for another image is ignored, but for the slow path's
//! `before`. What runs only ever comes from roll's own build: the release prefixes are written by
//! the deploy role alone (the bucket's policy), every file is checked against its manifest when
//! fetched, and again before every start against the hashes held here (never against anything on
//! disk, which a child could have changed). A node that can't run the build the record names for
//! its image exits rather than serve another. The swap's contract with the child is
//! [`PROTOCOL`]: change it, and the release can't be swapped onto a supervisor of the old one
//! (deploy.sh replaces tasks).

use crate::logs::LogFormat;
use anyhow::{Context, anyhow};
use clap::{Parser, ValueEnum};
use pg_storage::{Objects, StorageConfig};
use serde::{Deserialize, Serialize};
use roll_crypto::sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::net::SocketAddr;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::{error, info, warn};

/// The swap's contract between the supervisor and its children: the environment above, SIGHUP
/// and SIGUSR2, the ready and serving files and the two database shares. A release's manifest names the one it was built with.
pub const PROTOCOL: &str = "roll-swap-protocol-2";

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
    /// Releases and the fleet's record: `s3://<bucket>[/<prefix>]`, or a directory.
    #[arg(long, env = "ROLL_SWAP_SOURCE")]
    source: String,
    /// The listeners every child shares, bound here once: `[<VARIABLE>=]<address>`. With a
    /// variable (`ROLL_API=0.0.0.0:7070`), the child gets it set to the address bound (port 0 too).
    #[arg(long, env = "ROLL_SWAP_SHARE", value_delimiter = ',', required = true)]
    share: Vec<String>,
    /// Write the shared listeners' addresses here once bound (`{"<variable or address>": "<address>"}`).
    #[arg(long, env = "ROLL_SWAP_ADDR_FILE")]
    addr_file: Option<PathBuf>,
    /// rolld: each slot's own API port (`--cluster-listen`, what `ROLL_ADVERTISE_URL` names). Three,
    /// of which at most two run at once: no child starts while an old one hands over.
    #[arg(long, env = "ROLL_SWAP_SLOT_PORTS", value_delimiter = ',', default_value = "7071,7072,7073")]
    slot_ports: Vec<u16>,
    /// Where releases, the slots' homes (rolld) and the ready files go.
    #[arg(long, env = "ROLL_SWAP_HOME", default_value = "/data")]
    home: PathBuf,
    /// The build this image carries (its commit).
    #[arg(long, env = "ROLL_COMMIT", default_value = "")]
    image: String,
    /// The image's own build: rolld's binary (default: this one) or the dashboard's directory.
    #[arg(long, env = "ROLL_SWAP_BUILTIN")]
    builtin: Option<PathBuf>,
    /// This node (reports go under it; rolld's children are `<node>-<slot>`).
    #[arg(long, env = "ROLL_NODE_ID")]
    node: Option<String>,
    /// The ECS task this runs in, in reports (deploy.sh checks it against the instance's task).
    #[arg(long, env = "ROLL_SWAP_TASK")]
    task: Option<String>,
    /// How often the record is read.
    #[arg(long, env = "ROLL_SWAP_POLL_MS", default_value_t = 2000)]
    poll_ms: u64,
    /// How long a new child may take to be ready before it's given up.
    #[arg(long, env = "ROLL_SWAP_READY_TIMEOUT", default_value_t = 180)]
    ready_timeout_s: u64,
    /// No second child unless this much memory is free (MiB), and at least what the serving one
    /// holds of its own and a little more ([`second_needs`]): the container's (cgroup) or the
    /// instance's, whichever is less. 0: no check. A rollback's start isn't checked.
    #[arg(long, env = "ROLL_SWAP_MIN_MEMORY_MB", default_value_t = 0)]
    min_memory_mb: u64,
    /// A child that dies after serving this long (seconds) is started again in place. Sooner, the
    /// supervisor exits with it: a build that keeps crashing stops the task, which is what rolls a
    /// deploy back, so this stays longer than deploy.sh watches one (`WATCH_SECONDS`).
    #[arg(long, env = "ROLL_SWAP_RESTART_AFTER", default_value_t = 600)]
    restart_after_s: u64,
    #[arg(long, env = "ROLL_LOG_FORMAT", value_enum, default_value_t)]
    log_format: LogFormat,
}

/// `fleet/release.json`: what the fleet should run. deploy.sh writes it.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Desired {
    /// The task definition's image this is for: a supervisor of another image ignores it.
    pub image: String,
    /// The build every node serves, but the ones `nodes` names.
    pub serve: String,
    /// A build every node starts beside the one it serves, held, to serve next.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    /// Nodes (`<node>`, or `<node>/<component>`) serving another build than `serve`: deploy.sh
    /// moves them one at a time.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub nodes: BTreeMap<String, String>,
    /// A rollback: its builds start whatever memory is free.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub back: bool,
    /// While the tasks are replaced (deploy.sh's slow path): what the image before serves, for its
    /// tasks still running or started meanwhile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Before>,
    /// New with every write: a report says which record it answers.
    #[serde(default)]
    pub id: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Before {
    pub image: String,
    pub serve: String,
}

/// What the record asks of one node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target<'a> {
    /// The build it serves.
    pub serve: &'a str,
    /// A build to start beside it, held.
    pub next: Option<&'a str>,
    /// A rollback's.
    pub back: bool,
}

/// What the record `d` asks of component `component` (`rolld`, `dashboard`) of node `node` of
/// image `image`: nothing for another image's. `nodes` names it as `<node>/<component>` (a
/// rollback, which knows what each one serves) or `<node>` (both).
pub fn target<'a>(d: Option<&'a Desired>, image: &str, node: &str, component: &str) -> Option<Target<'a>> {
    let d = d?;
    if d.image == image {
        let serve = d.nodes.get(&format!("{node}/{component}")).or_else(|| d.nodes.get(node)).unwrap_or(&d.serve).as_str();
        return Some(Target { serve, next: d.next.as_deref().filter(|n| *n != serve), back: d.back });
    }
    let b = d.before.as_ref().filter(|b| b.image == image)?;
    Some(Target { serve: &b.serve, next: None, back: true })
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
    /// Start this build beside the one serving (`urgent`: whatever memory is free, it serves at
    /// once: a rollback, a node that missed `next`).
    Stage { tag: String, urgent: bool },
    /// The staged build serves; the old one hands over.
    Handover,
    /// The staged build isn't wanted any more.
    StopStaged,
}

/// What to do next, from what the record asks of this node, the build serving, the staged one
/// (and whether it's ready), and a build that failed to start (not tried again until it expires
/// or the record changes).
pub fn decide(t: Option<Target>, serving: &str, staged: Option<(&str, bool)>, failed: Option<&str>) -> Action {
    let Some(t) = t else {
        return if staged.is_some() { Action::StopStaged } else { Action::Nothing };
    };
    let want = match t.serve != serving {
        true => Some((t.serve, true)),
        false => t.next.filter(|n| *n != serving).map(|n| (n, false)),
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
        (Some((want, serve)), None) => Action::Stage { tag: want.to_string(), urgent: serve || t.back },
    }
}

/// A tag names a directory and object keys: hex commits and the like only.
fn valid_tag(tag: &str) -> bool {
    !tag.is_empty() && tag.len() <= 128 && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) && !tag.starts_with('.')
}

/// Where releases and the record are read, and reports written.
struct Source(Objects, StorageConfig);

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
        Ok(Source(Objects::new(&config)?, config))
    }

    async fn desired(&self) -> anyhow::Result<Option<Desired>> {
        let Some(bytes) = self.0.get("fleet/release.json").await? else { return Ok(None) };
        let d: Desired = serde_json::from_slice(&bytes).context("fleet/release.json")?;
        let named = [&d.serve].into_iter().chain(d.next.iter()).chain(d.nodes.values()).chain(d.before.iter().map(|b| &b.serve));
        for tag in named {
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

/// A build on disk, checked, ready to run.
#[derive(Clone, Debug)]
struct Release {
    tag: String,
    committed_at: Option<String>,
    /// rolld's binary, or the dashboard's directory.
    path: PathBuf,
}

/// A release's hashes as this process knows them: its manifest, read from the source, and (the
/// dashboard) the tree it unpacked. Never read back from disk.
#[derive(Clone)]
struct Known {
    manifest: Manifest,
    tree: Option<String>,
}

/// A running child.
struct Child {
    tag: String,
    slot: usize,
    proc: tokio::process::Child,
    ready_file: PathBuf,
    serving_file: PathBuf,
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

/// A build that failed to start, and when (tried again after [`RETRY_FAILED`], or once the record
/// changes).
struct Failed {
    tag: String,
    error: String,
    at: Instant,
    desired: Option<Desired>,
}

const RETRY_FAILED: Duration = Duration::from_secs(300);

/// Who the kernel's OOM killer picks first (`oom_score_adj`, highest first): a spare (a staged
/// child, or one handing over) before the child serving, which is at [`OOM_SERVING`] like the
/// supervisor (whose resident set is small, so it's never the pick: if it were, the node's
/// listeners would go with it). Raised and lowered back as children move, which needs no
/// privilege down to 0 (the kernel's `oom_score_adj_min`). What a child starts meanwhile has its
/// score from then on, unless it sets its own. Linux only.
pub const OOM_SERVING: i32 = 0;
pub const OOM_STAGED: i32 = 500;
pub const OOM_RETIRING: i32 = 1000;

/// This process's own score, as rolld moves from staged to serving to leaving. Its file is opened
/// the first time and kept: once Postgres runs on roll's engine, rolld's files in /proc are root's
/// (`PR_SET_DUMPABLE`), and neither it nor its supervisor can open them. One that leaves stays so: a
/// build given up as too slow may come to serving while it drains.
pub fn own_oom_score(score: i32) {
    static LEAVING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if LEAVING.fetch_or(score == OOM_RETIRING, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    static OWN: std::sync::OnceLock<Option<std::fs::File>> = std::sync::OnceLock::new();
    let own = OWN.get_or_init(|| match std::fs::OpenOptions::new().write(true).open("/proc/self/oom_score_adj") {
        Ok(f) => Some(f),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            warn!(error = %e, "this process's OOM score can't be set");
            None
        }
    });
    if let Some(Err(e)) = own.as_ref().map(|mut f| std::io::Write::write_all(&mut f, score.to_string().as_bytes())) {
        warn!(score, error = %e, "couldn't set this process's OOM score");
    }
}

/// The dashboard's: rolld sets its own ([`own_oom_score`]).
fn set_oom_score(c: Component, child: &Child, score: i32) {
    let Some(pid) = child.proc.id().filter(|_| c == Component::Dashboard) else { return };
    let path = format!("/proc/{pid}/oom_score_adj");
    if !Path::new("/proc/self/oom_score_adj").exists() {
        return;
    }
    if let Err(e) = std::fs::write(&path, score.to_string()) {
        warn!(tag = %child.tag, score, error = %e, "supervise: couldn't set a child's OOM score");
    }
}
/// How long a staged child has, after SIGHUP, to say it takes connections.
const PROMOTE_TIMEOUT: Duration = Duration::from_secs(15);

/// How long an old child may take to go after its signal before it's killed: its drain
/// (`ROLL_DRAIN_TIMEOUT`, 30 s by default) and its products' shutdown, plus a margin. Without a
/// limit, one child hung in shutdown would hold its slot (and, rolld, the room for another
/// child) for good, and a rollback on that node would never start.
pub fn retire_deadline() -> Duration {
    let drain = std::env::var("ROLL_DRAIN_TIMEOUT").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(30);
    Duration::from_secs(drain + 60)
}

/// A release being fetched and checked, in the background.
struct Fetching {
    tag: String,
    urgent: bool,
    handle: tokio::task::JoinHandle<anyhow::Result<Release>>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
struct Report {
    protocol: &'static str,
    node: String,
    component: &'static str,
    image: String,
    task: Option<String>,
    /// The record (its `id`) this answers.
    record: Option<String>,
    serving: String,
    serving_ready: bool,
    staged: Option<String>,
    staged_ready: bool,
    fetching: Option<String>,
    /// Old children still handing over.
    retiring: usize,
    failed: Option<String>,
    error: Option<String>,
    at: u64,
}

/// What stays the same for the supervisor's life: its settings, the source, the shared sockets,
/// and the hashes of the releases it fetched. Shared with the fetches.
struct Ctx {
    args: SuperviseArgs,
    source: Source,
    /// The children's listeners, kept open from child to child, until this node stops.
    shared: Mutex<Vec<std::net::TcpListener>>,
    fds: Vec<RawFd>,
    listen_fds: String,
    /// Variables the children get set to a shared listener's address.
    share_env: Vec<(String, String)>,
    image: String,
    node: String,
    known: Mutex<HashMap<String, Known>>,
}

struct Supervisor {
    ctx: Arc<Ctx>,
    slots: Vec<Slot>,
    current: Child,
    staged: Option<Child>,
    /// SIGHUP went to the staged child: waiting for it to say it takes connections.
    promoting: Option<Instant>,
    fetching: Option<Fetching>,
    previous: Option<String>,
    /// A build fetched and checked that waits for room ([`Supervisor::room`]): checked again
    /// from disk, once, when there is.
    prepared: Option<String>,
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
    Fetched(anyhow::Result<Release>),
    Tick,
}

/// `rolld supervise …` (`argv` from `supervise` on). Returns the exit code.
pub async fn main(argv: impl Iterator<Item = OsString>) -> anyhow::Result<i32> {
    let args = SuperviseArgs::parse_from(argv);
    crate::logs::init(args.log_format);
    use tokio::signal::unix::{SignalKind, signal};
    // From the start: a stop that arrives while the first child starts is still a stop.
    let (term, int) = (signal(SignalKind::terminate())?, signal(SignalKind::interrupt())?);
    Supervisor::start(args).await?.run(term, int).await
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

fn read_u64(path: &str) -> Option<u64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// `key value` lines (`/proc/meminfo`, cgroup `memory.stat`): `key`'s first number.
fn field(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|l| l.strip_prefix(key)?.trim_start_matches(':').split_whitespace().next()?.parse().ok())
}

/// The sum of these of a file's [`field`]s.
fn fields(text: &str, keys: &[&str]) -> u64 {
    keys.iter().filter_map(|k| field(text, k)).sum()
}

/// The file cache in a container's `memory.stat`, all of which the kernel takes back for a process
/// that needs memory: active or not, it isn't in the way of a second build. (tmpfs isn't in these.)
fn cached(stat: &str, prefix: &str) -> u64 {
    ["inactive_file", "active_file"].iter().filter_map(|k| field(stat, &format!("{prefix}{k}"))).sum()
}

/// Bytes of memory free for another process: the instance's (`MemAvailable`) or, when the container
/// has a hard limit, what's left under it (its reclaimable page cache counted as free), whichever is
/// less. None where the kernel doesn't say (not Linux). And the same without what of the files' part isn't on disk yet, which
/// is free only once it is.
fn memory() -> Option<(u64, u64)> {
    let both = |free: u64, unwritten: u64| (free, free.saturating_sub(unwritten));
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let host = field(&info, "MemAvailable").map(|kb| both(kb << 10, fields(&info, &["Dirty", "Writeback"]) << 10));
    // cgroup v2, then v1 (whose "no limit" is a page-rounded i64::MAX).
    let cgroup = match std::fs::read_to_string("/sys/fs/cgroup/memory.max") {
        Ok(max) => max.trim().parse::<u64>().ok().and_then(|max| {
            let used = read_u64("/sys/fs/cgroup/memory.current")?;
            let stat = std::fs::read_to_string("/sys/fs/cgroup/memory.stat").unwrap_or_default();
            Some(both(max.saturating_sub(used.saturating_sub(cached(&stat, ""))), fields(&stat, &["file_dirty", "file_writeback"])))
        }),
        Err(_) => read_u64("/sys/fs/cgroup/memory/memory.limit_in_bytes").filter(|max| *max < 1 << 60).and_then(|max| {
            let used = read_u64("/sys/fs/cgroup/memory/memory.usage_in_bytes")?;
            let cache = std::fs::read_to_string("/sys/fs/cgroup/memory/memory.stat").ok().map_or(0, |s| cached(&s, "total_"));
            Some(both(max.saturating_sub(used.saturating_sub(cache)), 0))
        }),
    };
    match (host, cgroup) {
        (Some(h), Some(c)) => Some((h.0.min(c.0), h.1.min(c.1))),
        (h, c) => h.or(c),
    }
}

/// Bytes that are free, and that are free without waiting for the disk.
pub fn free_memory() -> Option<(usize, usize)> {
    memory().map(|(free, now)| (free as usize, now as usize))
}

/// Bytes the whole machine has for whoever needs them, by its kernel (`MemAvailable`), whatever a container's limit says.
pub fn available_memory() -> Option<u64> {
    field(&std::fs::read_to_string("/proc/meminfo").ok()?, "MemAvailable").map(|kb| kb << 10)
}

/// Bytes that the disk `path` is on has for this process, as `df` says (what is kept for root isn't among them).
pub fn free_disk(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut s = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: a NUL-terminated path, and a struct that's read only once the call filled it.
    let s = unsafe {
        if libc::statvfs(path.as_ptr(), s.as_mut_ptr()) != 0 {
            return None;
        }
        s.assume_init()
    };
    // The fields' types differ by platform.
    #[allow(clippy::unnecessary_cast)]
    Some((s.f_bavail as u64).saturating_mul(s.f_frsize as u64))
}

/// Bytes of its own process `pid` holds: what the kernel can't take back. The pages of its program are files', which count as free
/// ([`memory`]), and the next build has its own. Where the kernel doesn't tell them apart: all it holds.
pub fn own_memory(pid: u32) -> Option<u64> {
    own_in(&std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?)
}

fn own_in(status: &str) -> Option<u64> {
    let kb = field(status, "RssAnon").map(|anon| anon + field(status, "RssShmem").unwrap_or(0)).or_else(|| field(status, "VmRSS"))?;
    Some(kb << 10)
}

/// Beside what the serving process holds of its own, for what differs in the next one.
const BESIDE: u64 = 64 << 20;

/// Bytes a second process needs free beside one that holds `own`: `least`, or as much as that one. It's for what the second takes until the
/// first has gone: measured on nodes of 4 GB under load that was 89 MB while it waited, and while it took over at most two thirds
/// of what the first had held, 200 MB of files for its program, and 50 MB more for both together than for the first alone.
pub fn second_needs(least: u64, own: u64) -> u64 {
    least.max(own + BESIDE)
}

/// Another rolld of the supervisor's that runs beside this one.
#[derive(Clone, Copy, Debug)]
pub enum Another {
    /// The next: how many bytes it holds of its own by now.
    Next(u64),
    /// The one before: once this one serves, that only gives memory back.
    Before,
}

/// When a process started, by its `/proc/<pid>/stat`, in ticks since the machine did. (Its name comes before that, and may have anything in it.)
fn started(stat: &str) -> Option<u64> {
    stat.rsplit_once(')')?.1.split_whitespace().nth(19)?.parse().ok()
}

#[cfg(unix)]
pub fn another() -> Option<Another> {
    let (me, parent) = (std::process::id(), std::os::unix::process::parent_id());
    let name = |pid: u32| std::fs::read_to_string(format!("/proc/{pid}/comm")).ok();
    let own = name(me);
    // (A child is its thread's that started it.)
    let threads = std::fs::read_dir(format!("/proc/{parent}/task")).into_iter().flatten().flatten();
    let children = threads.filter_map(|t| std::fs::read_to_string(t.path().join("children")).ok());
    let other = children.flat_map(|c| c.split_whitespace().filter_map(|p| p.parse().ok()).collect::<Vec<u32>>()).find(|pid| *pid != me && own.is_some() && name(*pid) == own)?;
    let since = |pid: u32| started(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?);
    // (One that can't be told is the next: then more stays free.)
    Some(if since(other).zip(since(me)).is_some_and(|(other, me)| other < me) { Another::Before } else { Another::Next(own_memory(other).unwrap_or(0)) })
}

#[cfg(not(unix))]
pub fn another() -> Option<Another> {
    None
}

/// MiB of memory this process may use at most: the instance's, or the container's hard limit when that
/// is less. None where the kernel doesn't say (not Linux).
pub fn total_memory_mb() -> Option<u64> {
    let host = field(&std::fs::read_to_string("/proc/meminfo").ok()?, "MemTotal").map(|kb| kb / 1024)?;
    let limits = ["/sys/fs/cgroup/memory.max", "/sys/fs/cgroup/memory/memory.limit_in_bytes"];
    Some(limits.into_iter().filter_map(read_u64).map(|b| b >> 20).fold(host, u64::min))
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

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn sha256_sync(path: &Path) -> std::io::Result<String> {
    use roll_crypto::ring::digest;
    use std::io::Read as _;
    let mut f = std::fs::File::open(path)?;
    // (Hundreds of megabytes: ring hashes them with the processor's own instructions wherever it has them.)
    let mut h = digest::Context::new(&digest::SHA256);
    let mut buf = vec![0; 256 << 10];
    loop {
        match f.read(&mut buf) {
            Ok(0) => return Ok(hex(h.finish().as_ref())),
            Ok(n) => {
                h.update(&buf[..n]);
                rests();
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

pub(crate) async fn sha256_file(path: &Path) -> anyhow::Result<String> {
    let path = path.to_path_buf();
    Ok(tokio::task::spawn_blocking(move || sha256_sync(&path)).await??)
}

/// Everything under `root` as one sha256: each entry's path, type, mode, and its contents' (a
/// file) or target (a symlink), in order. Anything else (a device, a socket) is refused.
fn tree_digest(root: &Path) -> anyhow::Result<String> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    fn walk(root: &Path, rel: &Path, h: &mut Sha256) -> anyhow::Result<()> {
        let mut entries: Vec<_> = std::fs::read_dir(root.join(rel))?.collect::<Result<_, _>>()?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let rel = rel.join(e.file_name());
            let path = root.join(&rel);
            let md = std::fs::symlink_metadata(&path)?;
            h.update(rel.as_os_str().as_bytes());
            h.update([0]);
            h.update(md.permissions().mode().to_le_bytes());
            let t = md.file_type();
            if t.is_symlink() {
                h.update(b"l");
                h.update(std::fs::read_link(&path)?.as_os_str().as_bytes());
            } else if t.is_dir() {
                h.update(b"d");
                walk(root, &rel, h)?;
                h.update(b"e");
            } else if t.is_file() {
                h.update(b"f");
                h.update(sha256_sync(&path)?.as_bytes());
            } else {
                anyhow::bail!("{} isn't a file, a directory or a symlink", path.display());
            }
        }
        Ok(())
    }
    let mut h = Sha256::new();
    walk(root, Path::new(""), &mut h)?;
    Ok(hex(&h.finalize()))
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
                anyhow::ensure!(args.slot_ports.len() == 3, "ROLL_SWAP_SLOT_PORTS: three ports, one per slot");
                args.slot_ports.clone()
            }
            Component::Dashboard => vec![0, 0, 0],
        };
        let slots: Vec<Slot> = ["a", "b", "c"].into_iter().zip(ports).map(|(name, port)| Slot { name, port, busy: false }).collect();
        let image = if args.image.is_empty() { "local".to_string() } else { args.image.clone() };
        let node = args.node.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| "local".to_string());
        anyhow::ensure!(valid_tag(&node), "ROLL_NODE_ID {node:?}");
        for dir in [args.home.join("releases").join(component.name()), args.home.join("swap")] {
            tokio::fs::create_dir_all(&dir).await.with_context(|| format!("{}", dir.display()))?;
        }
        let (freed_tx, freed) = mpsc::unbounded_channel();
        info!(component = component.name(), image = %image, node = %node, share = %listen_fds, "supervise: listening");

        // What to run first: the build the record names for this node (and this image), else the
        // image's own, but only with no record for it: a node that can't tell, or can't run the
        // fleet's build, exits (ECS starts it again) rather than serve a build the fleet left.
        let mut desired = Err(anyhow!("not read"));
        for attempt in 0..5 {
            desired = match tokio::time::timeout(Duration::from_secs(5), source.desired()).await {
                Ok(r) => r,
                Err(_) => Err(anyhow!("timed out")),
            };
            match &desired {
                Ok(_) => break,
                Err(e) => warn!(attempt, error = %format!("{e:#}"), "supervise: couldn't read the fleet's record"),
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        let desired = desired.context("fleet/release.json can't be read: not starting a build the fleet may have left")?;
        let ctx = Arc::new(Ctx { args, source, shared: Mutex::new(shared), fds, listen_fds, share_env, image, node, known: Mutex::new(HashMap::new()) });
        let want = target(desired.as_ref(), &ctx.image, &ctx.node, component.name()).map(|t| t.serve.to_string()).unwrap_or_else(|| ctx.image.clone());
        let release = prepare(ctx.clone(), want.clone(), true).await.with_context(|| format!("the fleet serves {want} on this image, and it can't run here"))?;
        let mut slots = slots;
        // The slots' homes are what a process before this one left (rolld's are caches).
        if component == Component::Rolld {
            for s in &slots {
                remove_dir(ctx.home(s.name)).await;
            }
        }
        let current = spawn(&ctx, &mut slots, &release, 0, false).await?;
        set_oom_score(component, &current, OOM_SERVING);
        let mut sup = Supervisor {
            ctx,
            slots,
            current,
            staged: None,
            promoting: None,
            fetching: None,
            previous: None,
            prepared: None,
            failed: None,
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

    /// A rolld slot's home.
    fn home(&self, slot: &str) -> PathBuf {
        self.args.home.join(slot)
    }

    fn release_dir(&self, tag: &str) -> PathBuf {
        self.args.home.join("releases").join(self.component().name()).join(tag)
    }

    fn known(&self, tag: &str) -> Option<Known> {
        self.known.lock().unwrap().get(tag).cloned()
    }
}

/// So long a fetch gives way. On a full node it may have a few percent of a processor, and a thread can't have back the priority it gave up.
const GIVES_WAY_FOR: Duration = Duration::from_secs(60);

/// The object `key`, written to `to`: how many bytes, and their SHA-256. Fetching and checking hundreds of megabytes took half a processor for ten
/// seconds and more on each node before a swap, all nodes at once. So unless it's `urgent` it gives way to others, and rests ([`rests`]). If it isn't
/// over after `most`, or fails, it begins again like everything else: a release waits for every node. Each try has a file of its own, and nothing else that it
/// writes: what is left of one that was given up may still be at that, and at reading it, for a moment.
async fn fetch(source: &Source, key: &str, to: &Path, urgent: bool, most: Duration) -> anyhow::Result<(u64, String)> {
    async fn one(from: Objects, key: String, to: PathBuf) -> anyhow::Result<(u64, String)> {
        let out = tokio::fs::File::create(&to).await?;
        let bytes = from.download(&key, out).await.with_context(|| key.clone())?;
        Ok((bytes, sha256_file(&to).await?))
    }
    if !urgent {
        let mut aside = to.as_os_str().to_owned();
        aside.push(".aside");
        let aside = PathBuf::from(aside);
        // (With a client of its own: a connection belongs to the runtime that opened it. One of the supervisor's, which looks every two seconds what the
        // fleet should run, would stand still as often as this thread rests, and end with it.)
        let (config, name, file) = (source.1.clone(), key.to_string(), aside.clone());
        match gives_way_for(most, async move { one(Objects::new(&config)?, name, file).await }).await {
            Ok(Some(Ok(got))) => {
                tokio::fs::rename(&aside, to).await?;
                return Ok(got);
            }
            Ok(None) => info!(key, after_s = most.as_secs(), "supervise: a fetch wasn't over while it gave way, and begins again"),
            // (Whatever is wrong with this way isn't to cost a release.)
            Ok(Some(Err(e))) | Err(e) => warn!(key, error = %format!("{e:#}"), "supervise: a fetch that gave way failed, and begins again"),
        }
        let _ = tokio::fs::remove_file(&aside).await;
    }
    one(source.0.clone(), key.into(), to.into()).await
}

/// `work` on a thread that gives way, if it's over within `most`. Otherwise it has ended when this says so, but for what it has on the runtime's threads
/// for files just then. It ends too when nobody waits for it any more.
async fn gives_way_for<T: Send + 'static>(most: Duration, work: impl Future<Output = T> + Send + 'static) -> anyhow::Result<Option<T>> {
    let (mut tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new().name("fetch".into()).spawn(move || {
        gives_way();
        let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(rt) => rt,
            Err(e) => return drop(tx.send(Err(e))),
        };
        let done = rt.block_on(async {
            let mut work = std::pin::pin!(work);
            let work = std::future::poll_fn(|cx| {
                let r = work.as_mut().poll(cx);
                rests();
                r
            });
            tokio::select! {
                r = tokio::time::timeout(most, work) => r.ok(),
                () = tx.closed() => None,
            }
        });
        let _ = tx.send(Ok(done));
    })?;
    Ok(rx.await.context("the fetch stopped")??)
}

/// The priority of what gives way (`nice`): beside one other thread that wants the same processor it has a tenth of it. Not the lowest, which has
/// one part in seventy: then hardly any fetch on a busy node would be over before it gives way no longer.
#[cfg(target_os = "linux")]
const GIVES_WAY: i32 = 10;

/// This thread, and what it starts from now on, leaves the processor to others. (Linux has a priority for each thread.)
fn gives_way() {
    #[cfg(target_os = "linux")]
    if unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, GIVES_WAY) } != 0 {
        warn!(error = %std::io::Error::last_os_error(), "supervise: a fetch has the priority of everything else");
    }
}

/// If this thread gives way, it rests three times as long as it computed since it last did: a quarter of a processor at most, also where nobody
/// else wants it. (A container's limit knows no priorities.)
fn rests() {
    #[cfg(target_os = "linux")]
    {
        thread_local!(static RESTED: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::ZERO) });
        if unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) } != GIVES_WAY {
            return;
        }
        let computed = thread_clock().saturating_sub(RESTED.get());
        if computed >= Duration::from_millis(2) {
            std::thread::sleep(computed * 3);
            RESTED.set(RESTED.get() + computed);
        }
    }
}

/// How long this thread has computed.
#[cfg(target_os = "linux")]
fn thread_clock() -> Duration {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

/// Build `tag` on disk, checked against hashes this process holds: the image's own, one fetched
/// before (its files hashed again now), or fetched now ([`fetch`]). A copy on disk that doesn't match is
/// fetched again.
async fn prepare(ctx: Arc<Ctx>, tag: String, urgent: bool) -> anyhow::Result<Release> {
    let c = ctx.component();
    if tag == ctx.image {
        let path = match (&ctx.args.builtin, c) {
            (Some(p), _) => p.clone(),
            (None, Component::Rolld) => std::env::current_exe()?,
            (None, Component::Dashboard) => PathBuf::from("/opt/roll/dashboard"),
        };
        return Ok(Release { tag, committed_at: None, path });
    }
    anyhow::ensure!(valid_tag(&tag), "release {tag:?}");
    let work = async {
        let known = match ctx.known(&tag) {
            Some(k) => k,
            None => {
                let m = ctx.source.manifest(&tag).await?;
                anyhow::ensure!(m.protocol == PROTOCOL, "release {tag} speaks {:?}, this supervisor {PROTOCOL}", m.protocol);
                Known { manifest: m, tree: None }
            }
        };
        let want = known.manifest.files.get(c.file()).ok_or_else(|| anyhow!("release {tag} has no {}", c.file()))?.clone();
        let dir = ctx.release_dir(&tag);
        let file = dir.join(c.file());
        let release = |path| Release { tag: tag.clone(), committed_at: Some(known.manifest.committed_at.clone()).filter(|c| !c.is_empty()), path };
        let remember = |tree: Option<String>| ctx.known.lock().unwrap().insert(tag.clone(), Known { manifest: known.manifest.clone(), tree });
        match c {
            // The binary itself, hashed now.
            Component::Rolld => {
                if sha256_file(&file).await.ok().as_deref() == Some(want.as_str()) {
                    remember(None);
                    return Ok(release(file));
                }
            }
            // The tree unpacked here, against its digest taken when it was; else unpacked again
            // from the archive, hashed now.
            Component::Dashboard => {
                let root = dir.join("dashboard");
                if let Some(tree) = &known.tree {
                    let r = root.clone();
                    if tokio::task::spawn_blocking(move || tree_digest(&r)).await?.ok().as_ref() == Some(tree) {
                        return Ok(release(root));
                    }
                    warn!(%tag, "supervise: the dashboard on disk isn't the one unpacked; unpacking it again");
                }
                if sha256_file(&file).await.ok().as_deref() == Some(want.as_str()) {
                    let tree = unpack(&file, &root).await?;
                    remember(Some(tree));
                    return Ok(release(root));
                }
            }
        }
        // Fetched into a directory of its own, checked, then put in place.
        let tmp = dir.with_extension("tmp");
        remove_dir(tmp.clone()).await;
        tokio::fs::create_dir_all(&tmp).await?;
        let got_file = tmp.join(c.file());
        let key = format!("releases/{tag}/{}", c.file());
        let started = Instant::now();
        let (bytes, got) = fetch(&ctx.source, &key, &got_file, urgent, GIVES_WAY_FOR).await?;
        anyhow::ensure!(got == want, "{key}: sha256 {got}, its manifest says {want}");
        if c == Component::Rolld {
            use std::os::unix::fs::PermissionsExt;
            tokio::fs::set_permissions(&got_file, std::fs::Permissions::from_mode(0o755)).await?;
        }
        remove_dir(dir.clone()).await;
        tokio::fs::rename(&tmp, &dir).await?;
        info!(%tag, bytes, ms = started.elapsed().as_millis() as u64, "supervise: fetched a release");
        match c {
            Component::Rolld => {
                remember(None);
                Ok(release(file))
            }
            Component::Dashboard => {
                let root = dir.join("dashboard");
                let tree = unpack(&file, &root).await?;
                remember(Some(tree));
                Ok(release(root))
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(180), work).await.map_err(|_| anyhow!("fetching release {tag} timed out"))?
}

/// Start release `r` in `slot`; `held`: it takes no connection until SIGHUP.
async fn spawn(ctx: &Ctx, slots: &mut [Slot], r: &Release, slot: usize, held: bool) -> anyhow::Result<Child> {
    let c = ctx.component();
    let name = slots[slot].name;
    let swap = ctx.args.home.join("swap");
    let ready_file = swap.join(format!("{}-{name}.ready", c.name()));
    let serving_file = swap.join(format!("{}-{name}.serving", c.name()));
    for f in [&ready_file, &serving_file] {
        let _ = tokio::fs::remove_file(f).await;
    }
    let mut cmd = match c {
        Component::Rolld => {
            let home = ctx.home(slots[slot].name);
            tokio::fs::create_dir_all(&home).await?;
            let mut cmd = tokio::process::Command::new(&r.path);
            cmd.env("ROLL_SWAP_DB_DIR", &swap);
            cmd.env("ROLL_HOME", &home).env("ROLL_CLUSTER_LISTEN", format!("0.0.0.0:{}", slots[slot].port));
            if ctx.args.node.as_deref().is_some_and(|n| !n.is_empty()) {
                cmd.env("ROLL_NODE_ID", format!("{}-{name}", ctx.node));
            }
            if let Some(url) = std::env::var("ROLL_ADVERTISE_URL").ok().filter(|u| !u.is_empty()) {
                cmd.env("ROLL_ADVERTISE_URL", with_port(&url, slots[slot].port));
            }
            cmd
        }
        Component::Dashboard => {
            let mut cmd = tokio::process::Command::new("node");
            cmd.arg(r.path.join("server.mjs")).current_dir(&r.path);
            cmd
        }
    };
    cmd.envs(ctx.share_env.iter().map(|(k, v)| (k, v)));
    cmd.env("ROLL_LISTEN_FDS", &ctx.listen_fds).env("ROLL_READY_FILE", &ready_file).env("ROLL_SERVING_FILE", &serving_file).env("ROLL_COMMIT", &r.tag);
    match held {
        true => cmd.env("ROLL_SWAP_HOLD", "1"),
        false => cmd.env_remove("ROLL_SWAP_HOLD"),
    };
    match &r.committed_at {
        Some(at) => cmd.env("ROLL_COMMITTED_AT", at),
        // The image's own build has the image's; another's isn't known.
        None if r.tag != ctx.image => cmd.env_remove("ROLL_COMMITTED_AT"),
        None => &mut cmd,
    };
    // The shared sockets stay open across exec in the child (and only there).
    let fds = ctx.fds.clone();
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
    slots[slot].busy = true;
    info!(component = c.name(), tag = %r.tag, slot = name, held, pid = proc.id(), "supervise: started");
    Ok(Child { tag: r.tag.clone(), slot, proc, ready_file, serving_file, ready: false, started: Instant::now() })
}

/// The dashboard's archive `file` unpacked afresh at `to`: the tree's digest.
async fn unpack(file: &Path, to: &Path) -> anyhow::Result<String> {
    let tmp = to.with_extension("tmp");
    remove_dir(tmp.clone()).await;
    tokio::fs::create_dir_all(&tmp).await?;
    let st = tokio::process::Command::new("tar").arg("-xzf").arg(file).arg("-C").arg(&tmp).status().await?;
    anyhow::ensure!(st.success(), "unpacking {}: tar {st}", file.display());
    let t = tmp.clone();
    let tree = tokio::task::spawn_blocking(move || tree_digest(&t)).await??;
    remove_dir(to.to_path_buf()).await;
    tokio::fs::rename(&tmp, to).await?;
    Ok(tree)
}

impl Supervisor {
    fn component(&self) -> Component {
        self.ctx.component()
    }

    fn home_of(&self, slot: usize) -> PathBuf {
        self.ctx.home(self.slots[slot].name)
    }

    fn free_slot(&self) -> Option<usize> {
        self.slots.iter().position(|s| !s.busy)
    }

    /// Whether another child may start now: a free slot, and (rolld) no old child still handing
    /// over. At most two rolld processes on a node, so the system database's connection budget
    /// (one split per node, docs/cloud/README.md) holds through a rollback in the middle of a switch;
    /// the drain it waits for takes seconds. The dashboard's spares wait only for a slot.
    fn room(&self) -> bool {
        self.free_slot().is_some() && (self.component() != Component::Rolld || self.retiring == 0)
    }

    /// Stop `child` with `sig` (SIGUSR2: hand over; SIGTERM: stop), and free its slot once it's
    /// gone (rolld: its home, a cache, goes with it).
    fn retire(&mut self, mut child: Child, sig: libc::c_int) {
        set_oom_score(self.component(), &child, OOM_RETIRING);
        child.signal(sig);
        self.retiring += 1;
        let home = (self.component() == Component::Rolld).then(|| self.home_of(child.slot));
        let tx = self.freed_tx.clone();
        tokio::spawn(async move {
            let st = match tokio::time::timeout(retire_deadline(), child.proc.wait()).await {
                Ok(st) => st,
                Err(_) => {
                    error!(tag = %child.tag, after = ?retire_deadline(), "supervise: an old child didn't go after its signal; killing it");
                    let _ = child.proc.start_kill();
                    child.proc.wait().await
                }
            };
            info!(tag = %child.tag, code = exit_code(&st), "supervise: an old child is gone");
            for f in [&child.ready_file, &child.serving_file] {
                let _ = tokio::fs::remove_file(f).await;
            }
            if let Some(home) = home {
                remove_dir(home).await;
            }
            let _ = tx.send(child.slot);
        });
    }

    /// Start the serving build again after it died, in another slot: rolld comes back as another
    /// node of the cluster, as after a swap, and the dead one's leases lapse. False, with nothing
    /// changed, when it hadn't served long enough or a swap is under way: the task goes, as a deploy
    /// expects.
    async fn restart(&mut self) -> anyhow::Result<bool> {
        let served = self.current.started.elapsed();
        if !self.current.ready || served < Duration::from_secs(self.ctx.args.restart_after_s) || self.staged.is_some() || !self.room() {
            return Ok(false);
        }
        let release = prepare(self.ctx.clone(), self.current.tag.clone(), true).await?;
        let slot = self.free_slot().expect("room");
        let new = spawn(&self.ctx, &mut self.slots, &release, slot, false).await?;
        set_oom_score(self.component(), &new, OOM_SERVING);
        let dead = std::mem::replace(&mut self.current, new);
        warn!(tag = %dead.tag, served_s = served.as_secs(), "supervise: started it again here");
        for f in [&dead.ready_file, &dead.serving_file] {
            let _ = tokio::fs::remove_file(f).await;
        }
        if self.component() == Component::Rolld {
            remove_dir(self.home_of(dead.slot)).await;
        }
        self.slots[dead.slot].busy = false;
        Ok(true)
    }

    fn fail(&mut self, tag: String, error: String) {
        self.failed = Some(Failed { tag, error, at: Instant::now(), desired: self.desired.clone() });
    }

    fn decide(&self) -> Action {
        decide(
            target(self.desired.as_ref(), &self.ctx.image, &self.ctx.node, self.component().name()),
            &self.current.tag,
            self.staged.as_ref().map(|c| (c.tag.as_str(), c.ready)),
            self.failed.as_ref().map(|f| f.tag.as_str()),
        )
    }

    async fn run(mut self, mut term: tokio::signal::unix::Signal, mut int: tokio::signal::unix::Signal) -> anyhow::Result<i32> {
        let mut tick = tokio::time::interval(Duration::from_millis(200));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let event = tokio::select! {
                _ = term.recv() => Event::Stop,
                _ = int.recv() => Event::Stop,
                s = self.current.proc.wait() => Event::CurrentExited(s),
                s = async { match self.staged.as_mut() { Some(c) => c.proc.wait().await, None => std::future::pending().await } } => Event::StagedExited(s),
                Some(slot) = self.freed.recv() => Event::Freed(slot),
                r = async { match self.fetching.as_mut() { Some(f) => (&mut f.handle).await, None => std::future::pending().await } } => {
                    Event::Fetched(r.map_err(|e| anyhow!("the fetch stopped: {e}")).and_then(|r| r))
                }
                _ = tick.tick() => Event::Tick,
            };
            match event {
                Event::Stop => return Ok(self.shutdown().await),
                Event::CurrentExited(s) => {
                    error!(tag = %self.current.tag, code = exit_code(&s), "supervise: the serving child exited");
                    match self.restart().await {
                        Ok(true) => {
                            self.report().await;
                            continue;
                        }
                        Ok(false) => {}
                        Err(e) => error!(error = %format!("{e:#}"), "supervise: couldn't start it again here"),
                    }
                    // Nobody serves them any more, and no child comes: as in `shutdown`.
                    self.ctx.shared.lock().unwrap().clear();
                    if let Some(staged) = self.staged.take() {
                        self.retire(staged, libc::SIGTERM);
                    }
                    self.wait_retiring().await;
                    return Ok(exit_code(&s).max(1));
                }
                Event::StagedExited(s) => {
                    let staged = self.staged.take().expect("a staged child exited");
                    self.promoting = None;
                    self.slots[staged.slot].busy = false;
                    let error = format!("it exited with {} before it served", exit_code(&s));
                    error!(tag = %staged.tag, %error, "supervise: a new build failed to start");
                    self.fail(staged.tag.clone(), error);
                    for f in [&staged.ready_file, &staged.serving_file] {
                        let _ = tokio::fs::remove_file(f).await;
                    }
                    if self.component() == Component::Rolld {
                        remove_dir(self.home_of(staged.slot)).await;
                    }
                    self.report().await;
                }
                Event::Freed(slot) => {
                    self.slots[slot].busy = false;
                    self.retiring -= 1;
                    self.report().await;
                }
                Event::Fetched(r) => {
                    let f = self.fetching.take().expect("a fetch finished");
                    self.fetched(f, r).await;
                    self.report().await;
                }
                // The tick's reads and writes wait on the source: a stop doesn't wait for them.
                Event::Tick => {
                    let stop = tokio::select! {
                        _ = self.tick() => false,
                        _ = term.recv() => true,
                        _ = int.recv() => true,
                    };
                    if stop {
                        return Ok(self.shutdown().await);
                    }
                }
            }
        }
    }

    /// Every await in here happens before or after a change of state, never in the middle of one:
    /// a stop may drop it at any of them.
    async fn tick(&mut self) {
        for child in std::iter::once(&mut self.current).chain(self.staged.as_mut()) {
            if !child.ready && tokio::fs::try_exists(&child.ready_file).await.unwrap_or(false) {
                child.ready = true;
                info!(tag = %child.tag, ms = child.started.elapsed().as_millis() as u64, "supervise: ready");
            }
        }
        if let Some(at) = self.promoting {
            let serving = match &self.staged {
                Some(c) => tokio::fs::try_exists(&c.serving_file).await.unwrap_or(false),
                None => false,
            };
            if serving {
                self.promoting = None;
                let new = self.staged.take().expect("promoting a staged child");
                set_oom_score(self.component(), &new, OOM_SERVING);
                let old = std::mem::replace(&mut self.current, new);
                info!(from = %old.tag, to = %self.current.tag, ms = at.elapsed().as_millis() as u64, "supervise: handing over");
                self.previous = Some(old.tag.clone());
                self.retire(old, libc::SIGUSR2);
                self.prune().await;
            } else if at.elapsed() > PROMOTE_TIMEOUT {
                self.promoting = None;
                let staged = self.staged.take().expect("promoting a staged child");
                let error = format!("it didn't take connections {}s after it was told to", PROMOTE_TIMEOUT.as_secs());
                error!(tag = %staged.tag, %error, "supervise: giving a new build up");
                self.fail(staged.tag.clone(), error);
                self.retire(staged, libc::SIGUSR2);
            } else {
                return;
            }
        }
        let timeout = Duration::from_secs(self.ctx.args.ready_timeout_s);
        if self.staged.as_ref().is_some_and(|c| !c.ready && c.started.elapsed() > timeout) {
            let staged = self.staged.take().expect("checked");
            let error = format!("not ready after {}s", timeout.as_secs());
            error!(tag = %staged.tag, %error, "supervise: giving a new build up");
            self.fail(staged.tag.clone(), error);
            self.retire(staged, libc::SIGTERM);
        }
        if self.read_at.is_none_or(|t| t.elapsed() >= Duration::from_millis(self.ctx.args.poll_ms)) {
            self.read_at = Some(Instant::now());
            match tokio::time::timeout(Duration::from_secs(5), self.ctx.source.desired()).await {
                Ok(Ok(d)) => self.desired = d,
                Ok(Err(e)) => warn!(error = %format!("{e:#}"), "supervise: couldn't read the fleet's record"),
                Err(_) => warn!("supervise: reading the fleet's record timed out"),
            }
        }
        if self.failed.as_ref().is_some_and(|f| f.at.elapsed() > RETRY_FAILED || f.desired != self.desired) {
            self.failed = None;
        }
        let action = self.decide();
        if !matches!(&action, Action::Stage { tag, .. } if self.prepared.as_ref() == Some(tag)) {
            self.prepared = None;
        }
        match action {
            Action::Nothing => {}
            // Fetched and checked already: started (checked again) once there's room.
            Action::Stage { .. } if self.prepared.is_some() && !self.room() => {}
            Action::Stage { tag, urgent } => {
                self.prepared = None;
                self.stage(tag, urgent);
            }
            Action::Handover => {
                // It takes connections first (it started held); the old one goes once it says so.
                self.staged.as_ref().expect("handover with a staged child").signal(libc::SIGHUP);
                self.promoting = Some(Instant::now());
            }
            Action::StopStaged => {
                let staged = self.staged.take().expect("a staged child");
                info!(tag = %staged.tag, "supervise: the staged build isn't wanted any more");
                self.retire(staged, libc::SIGUSR2);
            }
        }
        if self.fetching.as_ref().is_some_and(|f| !matches!(self.decide(), Action::Stage { ref tag, .. } if *tag == f.tag)) {
            let f = self.fetching.take().expect("checked");
            info!(tag = %f.tag, "supervise: the build being fetched isn't wanted any more");
            f.handle.abort();
        }
        self.report().await;
    }

    /// Fetch and check `tag` in the background; it starts once that's done ([`Self::fetched`]).
    fn stage(&mut self, tag: String, urgent: bool) {
        if self.fetching.as_ref().is_some_and(|f| f.tag == tag) {
            return;
        }
        if let Some(f) = self.fetching.take() {
            f.handle.abort();
        }
        info!(%tag, urgent, "supervise: getting a new build ready");
        let handle = tokio::spawn(prepare(self.ctx.clone(), tag.clone(), urgent));
        self.fetching = Some(Fetching { tag, urgent, handle });
    }

    /// A fetch is done: start its build beside the one serving, if it's still wanted and there's
    /// room (a slot, and memory, but for an urgent one).
    async fn fetched(&mut self, f: Fetching, r: anyhow::Result<Release>) {
        let release = match r {
            Ok(r) => r,
            Err(e) => {
                let error = format!("{e:#}");
                error!(tag = %f.tag, %error, "supervise: a new build can't start");
                return self.fail(f.tag, error);
            }
        };
        if self.staged.is_some() || !matches!(self.decide(), Action::Stage { ref tag, .. } if *tag == f.tag) {
            return;
        }
        if !self.room() {
            info!(tag = %f.tag, retiring = self.retiring, "supervise: starting it once the old child has handed over");
            self.prepared = Some(f.tag);
            return;
        }
        let slot = self.free_slot().expect("room");
        if !f.urgent
            && self.ctx.args.min_memory_mb > 0
            && let Some((free, _)) = memory()
        {
            // (If it can't be told, all that isn't free may be its.)
            let own = self.current.proc.id().and_then(own_memory).unwrap_or_else(|| (total_memory_mb().unwrap_or(0) << 20).saturating_sub(free));
            let needed = second_needs(self.ctx.args.min_memory_mb << 20, own);
            let (free_mb, needed_mb, own_mb) = (free >> 20, needed >> 20, own >> 20);
            if free < needed {
                let error = format!("{free_mb} MiB of memory available, {needed_mb} needed for a second process beside one that holds {own_mb}");
                warn!(tag = %f.tag, free_mb, needed_mb, own_mb, %error, "supervise: not starting a new build");
                return self.fail(f.tag, error);
            }
            info!(tag = %f.tag, free_mb, needed_mb, own_mb, "supervise: there is memory for a second process");
        }
        match spawn(&self.ctx, &mut self.slots, &release, slot, true).await {
            Ok(child) => {
                set_oom_score(self.component(), &child, OOM_STAGED);
                self.staged = Some(child);
            }
            Err(e) => {
                let error = format!("{e:#}");
                error!(tag = %f.tag, %error, "supervise: a new build can't start");
                self.fail(f.tag, error);
            }
        }
    }

    /// Releases on disk but the ones serving, staged, being fetched and before: a rollback's is
    /// kept.
    async fn prune(&self) {
        let keep: Vec<&str> = [Some(self.current.tag.as_str()), self.staged.as_ref().map(|c| c.tag.as_str()), self.previous.as_deref(), self.fetching.as_ref().map(|f| f.tag.as_str())]
            .into_iter()
            .flatten()
            .collect();
        self.ctx.known.lock().unwrap().retain(|tag, _| keep.contains(&tag.as_str()));
        let dir = self.ctx.args.home.join("releases").join(self.component().name());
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
                    self.slots[slot].busy = false;
                    self.retiring -= 1;
                }
                None => break,
            }
        }
    }

    /// SIGTERM: every child drains as a stopping node does; the serving one's exit is ours.
    async fn shutdown(mut self) -> i32 {
        info!("supervise: stopping");
        if let Some(f) = self.fetching.take() {
            f.handle.abort();
        }
        // No child comes after this one: once it takes nothing more, whoever still connects is refused, and doesn't wait in a queue
        // that nobody reads.
        self.ctx.shared.lock().unwrap().clear();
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
            component: self.component().name(),
            image: self.ctx.image.clone(),
            task: self.ctx.args.task.clone().filter(|t| !t.is_empty()),
            record: self.desired.as_ref().map(|d| d.id.clone()),
            serving: self.current.tag.clone(),
            serving_ready: self.current.ready,
            staged: self.staged.as_ref().map(|c| c.tag.clone()),
            staged_ready: self.staged.as_ref().is_some_and(|c| c.ready),
            fetching: self.fetching.as_ref().map(|f| f.tag.clone()),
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
        let key = format!("fleet/nodes/{}/{}.json", self.ctx.node, self.component().name());
        let body = match serde_json::to_vec(&r) {
            Ok(b) => b,
            Err(e) => return warn!(error = %e, "supervise: report"),
        };
        match tokio::time::timeout(Duration::from_secs(5), self.ctx.source.0.put(&key, body.into())).await {
            Ok(Ok(())) => self.reported = Some((same, Instant::now())),
            Ok(Err(e)) => warn!(error = %format!("{e:#}"), "supervise: couldn't write this node's report"),
            Err(_) => warn!("supervise: writing this node's report timed out"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_containers_file_cache_is_free_memory() {
        let stat = "anon 340000000\nfile 400000100\nshmem 100\ninactive_file 100000000\nactive_file 300000000\n";
        assert_eq!(cached(stat, ""), 400_000_000);
        assert_eq!(cached("active_file 1\ntotal_inactive_file 2\ntotal_active_file 3\n", "total_"), 5);
    }

    /// A file's hash is the same by whatever computes it, and who gives way keeps that for what it starts, not for anybody else.
    #[test]
    fn a_fetch_gives_way_and_nobody_else_does() {
        let dir = tempfile::tempdir().unwrap();
        let (path, bytes) = (dir.path().join("f"), (0..700_001u32).map(|i| (i % 251) as u8).collect::<Vec<_>>());
        std::fs::write(&path, &bytes).unwrap();
        assert_eq!(sha256_sync(&path).unwrap(), hex(&Sha256::digest(&bytes)));
        #[cfg(target_os = "linux")]
        {
            let mine = || unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
            let before = mine();
            let of_others = std::thread::spawn(move || {
                gives_way();
                (mine(), std::thread::spawn(mine).join().unwrap())
            });
            assert_eq!(of_others.join().unwrap(), (GIVES_WAY, GIVES_WAY));
            assert_eq!(mine(), before);
            // It rests three times as long as its clock says that it computed. (The last piece has no rest after it. Some kernels count in steps of
            // 10 ms, and more of them than there was work: so the work itself isn't asked for here.)
            std::fs::write(&path, vec![7; 24 << 20]).unwrap();
            let (computed, passed) = std::thread::spawn(move || {
                gives_way();
                let began = Instant::now();
                sha256_sync(&path).unwrap();
                (thread_clock(), began.elapsed())
            })
            .join()
            .unwrap();
            assert!(passed + Duration::from_millis(40) >= computed * 3, "{computed:?} of {passed:?}");
        }
    }

    /// A fetch that is given up in the middle and begun again leaves the whole file and nothing else, whatever the first still wrote then.
    #[tokio::test]
    async fn a_fetch_that_begins_again_leaves_one_whole_file() {
        let (source, to) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let objects = Source::open(source.path().to_str().unwrap()).unwrap();
        let bytes: Vec<u8> = (0..20_000_000u32).map(|i| (i % 251) as u8).collect();
        let want = hex(&Sha256::digest(&bytes));
        objects.0.put("releases/x/rolld", bytes.clone().into()).await.unwrap();
        for (n, most) in [Duration::ZERO, Duration::from_millis(1), Duration::from_millis(5), Duration::from_millis(20), Duration::from_secs(100)].into_iter().enumerate() {
            let dir = to.path().join(n.to_string());
            std::fs::create_dir(&dir).unwrap();
            let got = fetch(&objects, "releases/x/rolld", &dir.join("rolld"), false, most).await.unwrap();
            assert_eq!(got, (bytes.len() as u64, want.clone()));
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(std::fs::read(dir.join("rolld")).unwrap() == bytes, "after {most:?}");
            let left: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).filter(|f| f != "rolld" && f != "rolld.aside").collect();
            assert!(left.is_empty(), "{left:?}");
        }
    }

    /// What gives way and isn't over in its time has ended then, and can be begun again.
    #[tokio::test]
    async fn who_gives_way_does_so_for_a_while() {
        let ms = Duration::from_millis;
        assert_eq!(gives_way_for(ms(20_000), async { 7 }).await.unwrap(), Some(7));
        let here = Arc::new(());
        let its = here.clone();
        let never = async move {
            let _its = its;
            std::future::pending::<()>().await
        };
        assert_eq!(gives_way_for(ms(50), never).await.unwrap(), None);
        assert_eq!(Arc::strong_count(&here), 1, "nothing of it is left");
    }

    /// What the program's file has of the serving process' memory isn't asked for again: it counts as free, and the second has its own.
    #[test]
    fn a_second_process_needs_what_the_first_holds_of_its_own() {
        const MB: u64 = 1 << 20;
        let status = "Name:\trolld\nVmRSS:\t 1169408 kB\nRssAnon:\t  921600 kB\nRssFile:\t  245760 kB\nRssShmem:\t    2048 kB\n";
        assert_eq!(own_in(status), Some(902 * MB));
        assert_eq!(own_in("Name:\trolld\nVmRSS:\t 1169408 kB\n"), Some(1_142 * MB), "all of it, where the kernel says no more");
        assert_eq!(own_in("Name:\trolld\n"), None);
        assert_eq!(second_needs(1_024 * MB, 902 * MB), 1_024 * MB);
        assert_eq!(second_needs(1_024 * MB, 1_350 * MB), 1_414 * MB);
        #[cfg(target_os = "linux")]
        {
            let held = vec![1u8; 32 << 20];
            assert!(own_memory(std::process::id()).unwrap() >= held.len() as u64);
            assert!(free_disk(&std::env::temp_dir()).is_some() && free_disk(Path::new("/nowhere/at/all")).is_none());
            let status = std::fs::read_to_string("/proc/self/status").unwrap();
            // (A sandbox's kernel, as gVisor, may not tell them apart.)
            let (own, all) = (own_in(&status).unwrap(), field(&status, "VmRSS").unwrap() << 10);
            assert!(if field(&status, "RssAnon").is_some() { own < all } else { own == all }, "without this program's file: {status}");
        }
    }

    #[test]
    fn a_process_began_when_its_stat_says() {
        assert_eq!(started("7 (a (b) c d) S 1 7 7 0 -1 4194560 1 2 3 4 5 6 7 8 20 0 9 0 88123 1000 50 18446744073709551615"), Some(88_123));
        #[cfg(target_os = "linux")]
        {
            let of = |pid: u32| started(&std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap()).unwrap();
            std::thread::sleep(Duration::from_millis(50));
            let mut later = std::process::Command::new("sleep").arg("30").spawn().unwrap();
            let (me, it) = (of(std::process::id()), of(later.id()));
            later.kill().unwrap();
            later.wait().unwrap();
            assert!(me < it, "{me} and {it}");
        }
    }

    fn d(serve: &str, next: Option<&str>) -> Desired {
        Desired { image: "img".into(), serve: serve.into(), next: next.map(Into::into), ..Default::default() }
    }

    fn on(d: &Desired, node: &str, serving: &str, staged: Option<(&str, bool)>, failed: Option<&str>) -> Action {
        decide(target(Some(d), "img", node, "rolld"), serving, staged, failed)
    }

    fn stage(tag: &str, urgent: bool) -> Action {
        Action::Stage { tag: tag.into(), urgent }
    }

    #[test]
    fn a_deploy_stages_then_flips_node_by_node_and_a_rollback_goes_back() {
        // Nothing to do while the fleet serves what this node does.
        assert_eq!(on(&d("a", None), "n1", "a", None, None), Action::Nothing);
        // `next`: start it beside, held, and wait, even once ready, until this node is flipped.
        let staging = d("a", Some("b"));
        assert_eq!(on(&staging, "n1", "a", None, None), stage("b", false));
        assert_eq!(on(&staging, "n1", "a", Some(("b", true)), None), Action::Nothing);
        let mut flip = staging.clone();
        flip.nodes.insert("n1".into(), "b".into());
        assert_eq!(on(&flip, "n1", "a", Some(("b", false)), None), Action::Nothing);
        assert_eq!(on(&flip, "n1", "a", Some(("b", true)), None), Action::Handover);
        // The other nodes wait their turn; a flipped node starts nothing more.
        assert_eq!(on(&flip, "n2", "a", Some(("b", true)), None), Action::Nothing);
        assert_eq!(on(&flip, "n1", "b", None, None), Action::Nothing);
        // `serve` naming a build not staged (a rollback, a node that missed `next`): start it at
        // once, whatever memory is free, then hand over.
        assert_eq!(on(&d("a", None), "n1", "b", None, None), stage("a", true));
        // A rollback node by node: the flipped ones stage the build before (urgently), the rest
        // drop the staged build.
        // `nodes` names a rollback's components one by one: it holds the build before, held,
        // until its entry goes.
        let mut back = d("a", Some("a"));
        back.back = true;
        back.nodes.insert("n1/rolld".into(), "b".into());
        assert_eq!(on(&back, "n1", "b", None, None), stage("a", true));
        assert_eq!(on(&back, "n1", "b", Some(("a", true)), None), Action::Nothing);
        assert_eq!(on(&back, "n2", "a", Some(("b", true)), None), Action::StopStaged);
        assert_eq!(decide(target(Some(&back), "img", "n1", "dashboard"), "a", None, None), Action::Nothing);
        back.nodes.clear();
        assert_eq!(on(&back, "n1", "b", Some(("a", true)), None), Action::Handover);
        // A deploy given up before the flip, or changed to another build: the staged one goes.
        assert_eq!(on(&d("a", None), "n1", "a", Some(("b", true)), None), Action::StopStaged);
        assert_eq!(on(&d("a", Some("c")), "n1", "a", Some(("b", true)), None), Action::StopStaged);
        // A build that failed to start isn't tried again by itself.
        assert_eq!(on(&staging, "n1", "a", None, Some("b")), Action::Nothing);
    }

    #[test]
    fn another_images_record_is_ignored_but_for_the_slow_paths_before() {
        let other = Desired { image: "other".into(), ..d("b", None) };
        assert_eq!(target(Some(&other), "img", "n1", "rolld"), None);
        assert_eq!(decide(None, "img", Some(("b", true)), None), Action::StopStaged);
        let replacing = Desired { before: Some(Before { image: "img".into(), serve: "x".into() }), ..other };
        assert_eq!(target(Some(&replacing), "img", "n1", "rolld"), Some(Target { serve: "x", next: None, back: true }));
        assert_eq!(decide(target(Some(&replacing), "img", "n1", "rolld"), "img", None, None), stage("x", true));
    }

    #[test]
    fn the_advertised_url_takes_the_slots_port() {
        assert_eq!(with_port("http://10.0.0.5:7070", 7071), "http://10.0.0.5:7071");
        assert_eq!(with_port("http://10.0.0.5", 7072), "http://10.0.0.5:7072");
        assert!(!valid_tag("../x") && !valid_tag("") && valid_tag("4b5ed8475c21785f6381d5594c584b12a5dee261"));
    }

    #[test]
    fn a_tree_changed_on_disk_has_another_digest() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("dist")).unwrap();
        std::fs::write(dir.path().join("dist/a.js"), "a").unwrap();
        let before = tree_digest(dir.path()).unwrap();
        assert_eq!(tree_digest(dir.path()).unwrap(), before);
        std::fs::write(dir.path().join("dist/a.js"), "b").unwrap();
        assert_ne!(tree_digest(dir.path()).unwrap(), before);
        std::fs::write(dir.path().join("dist/a.js"), "a").unwrap();
        std::fs::write(dir.path().join("dist/b.js"), "").unwrap();
        assert_ne!(tree_digest(dir.path()).unwrap(), before);
    }
}
