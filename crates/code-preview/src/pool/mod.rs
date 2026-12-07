//! Checks on this node (docs/code/ci.md). Every check runs in a container of its own that's
//! removed when it ends. What makes a run warm is the repo's blessed state, kept per
//! [`Key`]: the default branch head's tracked tree as roll wrote it, plus the ignored outputs and
//! the package cache of passing runs of landed trees. It's a [`Generation`]: immutable layers,
//! shared by every run that starts on it. A trusted run sees it through a layered file system:
//! the generation below, read-only, and a writable layer of its own on top, which roll fills
//! with the difference between the generation's head and the run's changeset before the
//! container exists. Whatever the job writes goes into that layer, which is thrown away, unless
//! the run was of a landed tree, passed, and the tree became the default head while nothing
//! else moved the blessed state: then the layer, plus a fixup roll writes from the store that
//! leaves exactly the head's tracked files, becomes the next generation ([`Pool::promote`]).
//!
//! A tree with code from outside the repo, a `fresh = true` check, and every check on a node
//! where layered volumes can't be made run cold instead: the whole tree copied into a container
//! with nothing kept. Runs are packed onto the node by the CPUs and memory each asks for.
//!
//! [`Backend`] is where it all happens (Docker on this host, [`docker`]); it says nothing about
//! Docker.

pub mod docker;
pub mod layers;

use crate::docker::Tail;
use crate::isolation::Couldnt;
use async_trait::async_trait;
use code_control::{About, Stage, Tree};
use code_store::{ChangesetId, Store};
use layers::{Layer, Listed, Src, TarIn};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// What a blessed state is kept for: runs of one check of one repo, with one image and one
/// secrets environment. Another image (or environment) is another key, so it starts from
/// scratch.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Key {
    pub repo: String,
    pub check: String,
    pub image: String,
    pub secrets: Option<String>,
}

/// CPUs (in thousandths) and memory (MiB).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Size {
    pub millicpus: u32,
    pub memory_mb: u32,
}

impl Size {
    pub fn new(cpus: f64, memory_mb: u32) -> Size {
        Size { millicpus: (cpus * 1000.0).round().max(1.0) as u32, memory_mb }
    }

    pub fn cpus(self) -> f64 {
        f64::from(self.millicpus) / 1000.0
    }

    fn plus(self, o: Size) -> Size {
        Size { millicpus: self.millicpus + o.millicpus, memory_mb: self.memory_mb + o.memory_mb }
    }

    fn minus(self, o: Size) -> Size {
        Size { millicpus: self.millicpus.saturating_sub(o.millicpus), memory_mb: self.memory_mb.saturating_sub(o.memory_mb) }
    }

    fn within(self, o: Size) -> bool {
        self.millicpus <= o.millicpus && self.memory_mb <= o.memory_mb
    }
}

/// The pool's limits (docs/code/ci.md, "Limits and settings").
#[derive(Clone, Debug)]
pub struct PoolConfig {
    /// The most all runs on this node together may ask for.
    pub node: Size,
    /// The most the blessed states and runs' writable layers may hold on disk (MiB): past it,
    /// the least recently used keys' states go.
    pub disk_mb: u64,
    /// At most one promotion per key this often.
    pub promote_every: Duration,
    /// A generation deeper than this many layers is flattened into one.
    pub max_layers: usize,
    /// A key unused this long has its blessed state removed.
    pub keep: Duration,
    /// The most a run's writable layer may hold, by apparent size (a sparse file counts whole),
    /// for it to be promoted (MiB).
    pub promote_max_mb: u64,
    /// The most entries (files, directories, links) a run's writable layer may hold, workspace
    /// and cache together, for it to be promoted.
    pub promote_max_entries: u64,
    /// The most entries the blessed states and runs' layers may hold: past it, as past
    /// `disk_mb`, the least recently used keys' states go (inodes run out before bytes do).
    pub disk_max_entries: u64,
    /// What happens to checks when something on the node's host answers them ([`HostAccess`]).
    pub host_access: HostAccess,
}

/// Whether checks run on a node whose host answers them on the checks' network (docs/code/ci.md,
/// "The host"): `ROLL_CODE_RUNNER_HOST_ACCESS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostAccess {
    /// They don't: every check is roll's failure until the deployer's rule is in place.
    Refuse,
    /// They run, and the node says what they can reach (a node only trusted repos use).
    Allow,
}

/// What a check can reach of the node's host, as the backend probed it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Host {
    /// Nothing answered.
    Closed,
    /// Something answered: what.
    Open(String),
    /// The backend can't tell: why.
    Unknown(String),
}

impl PoolConfig {
    /// The defaults for this host: all its CPUs and half its memory, leaving the rest to Postgres
    /// computes, previews and roll itself.
    pub fn for_host() -> PoolConfig {
        let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4) as u32;
        let memory = host_memory_mb().unwrap_or(16 << 10) / 2;
        PoolConfig {
            node: Size { millicpus: cpus * 1000, memory_mb: memory.max(1024) },
            disk_mb: 20 << 10,
            promote_every: Duration::from_secs(60),
            max_layers: 16,
            keep: Duration::from_secs(7 * 24 * 3600),
            promote_max_mb: 8 << 10,
            promote_max_entries: 600_000,
            disk_max_entries: 5_000_000,
            host_access: HostAccess::Refuse,
        }
    }

    /// [`PoolConfig::for_host`] with `ROLL_CODE_*` settings from `get`.
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<PoolConfig> {
        let mut c = PoolConfig::for_host();
        let num = |k: &str| -> anyhow::Result<Option<f64>> {
            match get(k).map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) {
                None => Ok(None),
                Some(v) => v.parse::<f64>().ok().filter(|n| *n >= 0.0 && n.is_finite()).map(Some).ok_or_else(|| anyhow::anyhow!("{k} must be a number, not {v:?}")),
            }
        };
        if let Some(n) = num("ROLL_CODE_NODE_CPUS")? {
            c.node.millicpus = (n * 1000.0) as u32;
        }
        if let Some(n) = num("ROLL_CODE_NODE_MEMORY_MB")? {
            c.node.memory_mb = n as u32;
        }
        if let Some(n) = num("ROLL_CODE_RUNNER_DISK_MB")? {
            c.disk_mb = n as u64;
        }
        if let Some(n) = num("ROLL_CODE_RUNNER_PROMOTE_MAX_MB")? {
            c.promote_max_mb = n as u64;
        }
        if let Some(n) = num("ROLL_CODE_RUNNER_PROMOTE_MAX_ENTRIES")? {
            c.promote_max_entries = n as u64;
        }
        if let Some(n) = num("ROLL_CODE_RUNNER_DISK_ENTRIES")? {
            c.disk_max_entries = n as u64;
        }
        if let Some(n) = num("ROLL_CODE_RUNNER_PROMOTE_S")? {
            c.promote_every = Duration::from_secs_f64(n);
        }
        c.host_access = match get("ROLL_CODE_RUNNER_HOST_ACCESS").map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            None | Some("") | Some("refuse") => HostAccess::Refuse,
            Some("allow") => HostAccess::Allow,
            Some(v) => anyhow::bail!("ROLL_CODE_RUNNER_HOST_ACCESS is refuse or allow, not {v:?}"),
        };
        Ok(c)
    }
}

fn host_memory_mb() -> Option<u32> {
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let kb: u64 = info.lines().find_map(|l| l.strip_prefix("MemTotal:"))?.trim().trim_end_matches("kB").trim().parse().ok()?;
    u32::try_from(kb / 1024).ok()
}

/// One check's container.
#[derive(Clone)]
pub struct Job {
    pub image: String,
    /// Run as `sh -c <run>` in `/workspace`.
    pub run: String,
    /// Values go to the container over the backend's API, never a command line.
    pub env: Vec<(String, String)>,
    pub size: Size,
    pub timeout: Duration,
}

/// What a run's container gets as its workspace and cache.
pub enum Fs<'a> {
    /// The layers (bottom first) under the run's own writable layer.
    Layered { run: &'a str, lowers: Vec<String> },
    /// A copy of the tree (a tar stream), nothing kept.
    Copied(TarIn),
}

/// How a container ended.
#[derive(Debug)]
pub enum End {
    /// Its process started and exited with this code.
    Exited(i64),
    /// Its process started and was killed for its memory limit.
    OutOfMemory,
    /// Its process was still running in its container at the timeout.
    TimedOut,
    /// A person stopped the run (its log's [`code_control::ci::RunLog::stopping`]) while it ran.
    Stopped,
    /// Its process never started, or its container went away while it ran.
    Couldnt(Couldnt),
}

pub struct Finished {
    pub end: End,
    /// Making the container (and a cold run's copy of the tree).
    pub prepare: Duration,
    /// From its start to its end.
    pub run: Duration,
}

#[async_trait]
pub trait Backend: Send + Sync {
    fn name(&self) -> &'static str;
    /// Make the layer store ready and check that layered volumes work here. An error means
    /// every check runs cold.
    async fn ready(&self) -> anyhow::Result<()>;
    /// Fetch what [`Backend::ready`] will need (an image), making nothing that outlives the
    /// process: called when the pool starts.
    async fn prefetch(&self) -> anyhow::Result<()> {
        Ok(())
    }
    /// How many layers a run can stack (a generation deeper than this is flattened first).
    fn max_lowers(&self) -> usize;
    /// The image a check's `image` runs as on this node, there when this returns: a name it
    /// mustn't run, or a registry refusing it, is the table's `image`.
    async fn ensure_image(&self, image: &str) -> Result<String, Couldnt>;
    /// What a check's container can reach of the node's host ([`HostAccess`]).
    async fn host_open(&self) -> anyhow::Result<Host> {
        Ok(Host::Closed)
    }
    /// Run a job to its end in a container named `name`, its output into `tail`, and remove the
    /// container.
    async fn run(&self, name: &str, job: &Job, fs: Fs<'_>, tail: Arc<Mutex<Tail>>) -> Finished;
    /// Remove container `name` and whatever runs in it, if it's there (a run that was dropped).
    async fn abort(&self, name: &str);
    /// A run's writable layer, with `files` (a tar of the workspace's paths) and `whiteouts`
    /// written in before anything runs on it.
    async fn new_upper(&self, run: &str, files: TarIn, whiteouts: &[String]) -> anyhow::Result<()>;
    /// What a run wrote into its workspace's writable layer: a [`TooBig`] error when the listing
    /// passes the backend's bound.
    async fn list_upper(&self, run: &str) -> anyhow::Result<Vec<Listed>>;
    /// What a run's writable layer holds, workspace and cache: apparent bytes (a sparse file
    /// counts whole: copying it writes it whole) and entries.
    async fn upper_usage(&self, run: &str) -> anyhow::Result<Usage>;
    /// The children of `dirs` as the run's workspace shows them (its layer over the lowers).
    async fn list_merged(&self, run: &str, dirs: &[String]) -> anyhow::Result<Vec<Listed>>;
    /// The run's writable layer (workspace and cache) becomes layer `layer`.
    async fn keep_upper(&self, run: &str, layer: &str) -> anyhow::Result<()>;
    async fn drop_upper(&self, run: &str);
    /// A new layer of `files` and `whiteouts`, sealed when this returns.
    async fn put_layer(&self, layer: &str, files: TarIn, whiteouts: &[String]) -> anyhow::Result<()>;
    /// One layer with what `lowers` (bottom first) show together.
    async fn flatten(&self, lowers: &[String], layer: &str) -> anyhow::Result<()>;
    async fn drop_layer(&self, layer: &str);
    /// The sealed layers there are.
    async fn layers(&self) -> anyhow::Result<Vec<String>>;
    /// Remove every container, run and unsealed layer a previous process left.
    async fn remove_leftovers(&self);
    /// What the layers and runs hold: apparent bytes and entries.
    async fn usage(&self) -> Option<Usage>;
}

/// What a layer (or the whole store) holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    /// Apparent bytes: a sparse file counts whole.
    pub bytes: u64,
    /// Files, directories, links and whiteouts.
    pub entries: u64,
}

/// A run's writable layer too big to promote.
#[derive(Debug)]
pub struct TooBig(pub String);

impl std::fmt::Display for TooBig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TooBig {}

/// One immutable blessed state: its head's tracked tree with outputs, as layers (bottom first).
pub struct Generation {
    pub head: ChangesetId,
    layers: Vec<Arc<LayerRef>>,
    /// How far up the default branch's first-parent history no revert has landed since `head`:
    /// what [`Pool::reverted_since`] has already walked.
    clean_to: Mutex<ChangesetId>,
}

impl Generation {
    fn new(head: ChangesetId, layers: Vec<Arc<LayerRef>>) -> Arc<Generation> {
        Arc::new(Generation { head, layers, clean_to: Mutex::new(head) })
    }

    pub fn layers(&self) -> Vec<String> {
        self.layers.iter().map(|l| l.id.clone()).collect()
    }
}

/// A layer, removed once no generation (or run on one) holds it.
struct LayerRef {
    id: String,
    graveyard: Arc<Mutex<Vec<String>>>,
}

impl Drop for LayerRef {
    fn drop(&mut self) {
        self.graveyard.lock().push(std::mem::take(&mut self.id));
    }
}

/// What the last look at the node's host said: the refusal it means, if any (`None` before the
/// first), until when it stands, and whether a new look is under way.
#[derive(Default)]
struct HostLook {
    refusal: Option<Option<String>>,
    until: Option<Instant>,
    looking: bool,
}

/// What the last probe of layered volumes said.
#[derive(Default)]
struct Probe {
    ok: bool,
    /// Why the last probe failed: what an operator fixes.
    why: Option<String>,
    /// When to probe again after a failure.
    next: Option<Instant>,
    wait: Duration,
}

/// A passing run of a landed tree, waiting for the tree to be the default head.
struct Candidate {
    run: String,
    from: Arc<Generation>,
    store: Arc<Store>,
    repo: String,
    branch: String,
    cs: ChangesetId,
    /// The default head when the run started: while it's still there, the lander may yet move
    /// it to `cs`; once it moved anywhere else, the run is superseded.
    head_then: Option<ChangesetId>,
    at: Instant,
}

#[derive(Default)]
struct Slot {
    current: Mutex<Option<Arc<Generation>>>,
    /// Held while the slot's state is being made, promoted or flattened.
    busy: tokio::sync::Mutex<()>,
    candidate: Mutex<Option<Candidate>>,
    promoted: Mutex<Option<Instant>>,
    used: Mutex<Option<Instant>>,
}

/// Why a run was cold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cold {
    /// Code from outside the repo: no blessed state.
    Untrusted,
    /// `fresh = true`.
    Fresh,
    /// Layered volumes can't be made on this node.
    Fallback,
    /// The repo has no default head to bless yet.
    NoHead,
    /// The tree changes a `.gitignore`: what's an output differs from the blessed state's.
    Ignores,
    /// The blessed state has more layers than a run can stack (it's being flattened).
    Deep,
}

/// How a run got its workspace, for its summary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Warmth {
    /// On the blessed state, with this many paths written.
    Warm { files: u64 },
    Cold(Cold),
}

pub struct PoolRun {
    /// Why a passing landed run wasn't kept, when it wasn't for its own reasons (its size).
    pub note: Option<String>,
    pub end: End,
    pub warmth: Option<Warmth>,
    pub sync: Duration,
    pub run: Duration,
}

/// Counters, for tests and logs ([`Pool::counts`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PoolCounts {
    pub warm: u64,
    pub cold: u64,
    /// Cold runs only because layered volumes can't be made here.
    pub fallback: u64,
    /// Paths written into runs' layers.
    pub files: u64,
    /// New blessed states from a head's tree (a new key, or a `.gitignore` change).
    pub based: u64,
    pub promoted: u64,
    /// Candidates that weren't promoted (the head moved on, the state moved, too soon).
    pub passed_over: u64,
    pub flattened: u64,
    /// Layers removed once nothing held them.
    pub collected: u64,
    /// Passing landed runs not promoted for their size (apparent, or their listing's).
    pub too_big: u64,
    /// Probes of layered volumes that failed (each retried later, with backoff).
    pub probes_failed: u64,
    /// Blessed states started again because a revert landed (or the head moved too far to tell).
    pub reverted: u64,
    /// Runs dropped part-way (a queue's timeout, a stopped queue): their container, writable
    /// layer and volumes removed before their room was given back.
    pub aborted: u64,
}

#[derive(Default)]
struct Counts([AtomicU64; 13]);

impl Counts {
    fn add(&self, i: usize, n: u64) {
        self.0[i].fetch_add(n, Ordering::Relaxed);
    }
}

const WARM: usize = 0;
const COLD: usize = 1;
const FALLBACK: usize = 2;
const FILES: usize = 3;
const BASED: usize = 4;
const PROMOTED: usize = 5;
const PASSED_OVER: usize = 6;
const FLATTENED: usize = 7;
const COLLECTED: usize = 8;
const TOO_BIG: usize = 9;
const PROBES_FAILED: usize = 10;
const REVERTED: usize = 11;
const ABORTED: usize = 12;

/// How long a candidate waits for its tree to be the default head.
const HOLD: Duration = Duration::from_secs(600);
/// How often the pool looks at candidates and collects layers.
const TICK: Duration = Duration::from_secs(2);
/// How often it reads its disk use.
const DISK_EVERY: Duration = Duration::from_secs(300);

pub struct Pool {
    backend: Arc<dyn Backend>,
    config: PoolConfig,
    in_use: Mutex<Size>,
    changed: Notify,
    slots: Mutex<HashMap<Key, Arc<Slot>>>,
    /// Whether layered volumes work here, and when to ask again if they didn't.
    layered: tokio::sync::Mutex<Probe>,
    /// Why this node's checks run cold, while they do ([`Pool::cold_because`]).
    cold_because: Mutex<Option<String>>,
    /// The last look at the host ([`Pool::host_guard`]).
    host: Mutex<HostLook>,
    /// Held while the first look is taken: checks wait for that one only.
    first_look: tokio::sync::Mutex<()>,
    graveyard: Arc<Mutex<Vec<String>>>,
    collecting: tokio::sync::Mutex<()>,
    /// Background work (promotions, flattening, writable layers removed) still under way.
    tasks: AtomicUsize,
    idle: Notify,
    counts: Counts,
    /// Where the generations are recorded, to be adopted after a restart.
    record: Option<PathBuf>,
}

impl Pool {
    /// A pool on `backend`; with roll's home set ([`crate::docker::set_home`]), its generations
    /// are recorded under `<home>/code/ci/` and adopted after a restart.
    pub fn new(backend: Arc<dyn Backend>, config: PoolConfig) -> Arc<Pool> {
        let record = crate::docker::home_dir().map(|h| h.join("code/ci/generations.json"));
        let pool = Arc::new(Pool {
            backend,
            config,
            in_use: Mutex::new(Size::default()),
            changed: Notify::new(),
            slots: Mutex::new(HashMap::new()),
            layered: tokio::sync::Mutex::new(Probe::default()),
            cold_because: Mutex::new(None),
            host: Mutex::new(HostLook::default()),
            first_look: tokio::sync::Mutex::new(()),
            graveyard: Arc::new(Mutex::new(Vec::new())),
            collecting: tokio::sync::Mutex::new(()),
            tasks: AtomicUsize::new(0),
            idle: Notify::new(),
            counts: Counts::default(),
            record,
        });
        // The helper's image now, not on the first warm run. The probe (and the store and helper
        // it makes, which outlive the process) waits for a run that needs them: a process that
        // never runs a check, as most of roll's own tests, leaves nothing on the host.
        let backend = pool.backend.clone();
        tokio::spawn(async move {
            if let Err(e) = backend.prefetch().await {
                tracing::warn!(backend = backend.name(), error = %format!("{e:#}"), "roll CI: couldn't pull the helper's image; the first warm run tries again");
            }
        });
        tokio::spawn(tend(Arc::downgrade(&pool)));
        pool
    }

    pub fn backend(&self) -> &Arc<dyn Backend> {
        &self.backend
    }

    pub fn config(&self) -> &PoolConfig {
        &self.config
    }

    pub fn counts(&self) -> PoolCounts {
        let c = |i: usize| self.counts.0[i].load(Ordering::Relaxed);
        PoolCounts {
            warm: c(WARM),
            cold: c(COLD),
            fallback: c(FALLBACK),
            files: c(FILES),
            based: c(BASED),
            promoted: c(PROMOTED),
            passed_over: c(PASSED_OVER),
            flattened: c(FLATTENED),
            collected: c(COLLECTED),
            too_big: c(TOO_BIG),
            probes_failed: c(PROBES_FAILED),
            reverted: c(REVERTED),
            aborted: c(ABORTED),
        }
    }

    /// Why this node's checks run cold, while they do: the last probe's failure, as the backend
    /// said it (the log line says it too, each time).
    pub fn cold_because(&self) -> Option<String> {
        self.cold_because.lock().clone()
    }

    /// The blessed state runs of `key` start on now.
    pub fn generation(&self, key: &Key) -> Option<Arc<Generation>> {
        self.slots.lock().get(key).and_then(|s| s.current.lock().clone())
    }

    /// Wait until no promotion, flattening or removal is under way, and no candidate whose tree
    /// is the default head now is still waiting (tests).
    pub async fn settled(self: &Arc<Self>) {
        loop {
            let wait = self.idle.notified();
            tokio::pin!(wait);
            wait.as_mut().enable();
            let waiting = self.slots.lock().values().any(|s| s.candidate.lock().as_ref().is_some_and(|c| c.store.get_ref(&c.repo, &c.branch).ok().flatten() == Some(c.cs)));
            if self.tasks.load(Ordering::SeqCst) == 0 && !waiting {
                self.collect().await;
                return;
            }
            if waiting {
                self.tick().await;
            }
            let _ = tokio::time::timeout(Duration::from_millis(200), wait).await;
        }
    }

    /// Start background work, counted for [`Pool::settled`].
    fn spawn(self: &Arc<Self>, f: impl std::future::Future<Output = ()> + Send + 'static) {
        self.tasks.fetch_add(1, Ordering::SeqCst);
        let pool = self.clone();
        tokio::spawn(async move {
            f.await;
            pool.tasks.fetch_sub(1, Ordering::SeqCst);
            pool.idle.notify_waiters();
        });
    }

    /// After a restart: remove what runs left, and keep each recorded generation whose layers
    /// are all still there and sealed; every other layer goes.
    pub async fn adopt(self: &Arc<Self>) {
        self.backend.remove_leftovers().await;
        let Ok(sealed) = self.backend.layers().await else { return };
        let sealed: std::collections::HashSet<String> = sealed.into_iter().collect();
        let recorded: Vec<Recorded> = self.record.as_ref().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let mut kept = std::collections::HashSet::new();
        for r in recorded {
            let Some(head) = r.head.strip_prefix("cs_").and_then(|h| hex::decode(h).ok()).and_then(|b| ChangesetId::from_bytes(&b)) else { continue };
            if r.layers.is_empty() || !r.layers.iter().all(|l| sealed.contains(l)) {
                continue;
            }
            kept.extend(r.layers.iter().cloned());
            let g = Generation::new(head, r.layers.into_iter().map(|id| self.layer(id)).collect());
            *self.slot(&r.key).current.lock() = Some(g);
        }
        for l in sealed.into_iter().filter(|l| !kept.contains(l)) {
            self.backend.drop_layer(&l).await;
        }
    }

    /// The repo was deleted or this node no longer owns it: its blessed states go.
    pub async fn drop_repo(self: &Arc<Self>, repo: &str) {
        let gone: Vec<Arc<Slot>> = {
            let mut slots = self.slots.lock();
            let keys: Vec<Key> = slots.keys().filter(|k| k.repo == repo).cloned().collect();
            keys.iter().filter_map(|k| slots.remove(k)).collect()
        };
        for s in gone {
            self.retire(&s);
        }
        self.write_record();
        self.collect().await;
    }

    /// A slot taken out of the pool: its candidate's layer goes with it (its generation goes once
    /// no run holds it).
    fn retire(self: &Arc<Self>, slot: &Slot) {
        if let Some(c) = slot.candidate.lock().take() {
            self.counts.add(PASSED_OVER, 1);
            self.drop_upper(&c.run);
        }
    }

    /// Whether layered volumes work on this node: probed once it starts, and again with backoff
    /// (30 s doubling to 30 minutes) while they don't, so a failed pull or probe never keeps
    /// every check cold until a restart.
    async fn layered(&self) -> bool {
        let mut p = self.layered.lock().await;
        if p.ok {
            return true;
        }
        if p.next.is_some_and(|t| Instant::now() < t) {
            return false;
        }
        match self.backend.ready().await {
            Ok(()) => {
                if p.next.is_some() {
                    tracing::info!(backend = self.backend.name(), "roll CI: layered volumes work on this node again");
                }
                *p = Probe::default();
                p.ok = true;
                *self.cold_because.lock() = None;
                true
            }
            Err(e) => {
                self.counts.add(PROBES_FAILED, 1);
                p.wait = (p.wait * 2).clamp(Duration::from_secs(30), Duration::from_secs(1800));
                p.next = Some(Instant::now() + p.wait);
                let why = format!("{e:#}");
                tracing::warn!(backend = self.backend.name(), why = %why, retry_s = p.wait.as_secs(), "roll CI: layered volumes don't work on this node ({why}); checks run cold until a probe passes");
                *self.cold_because.lock() = Some(why.clone());
                p.why = Some(why);
                false
            }
        }
    }

    fn slot(&self, key: &Key) -> Arc<Slot> {
        self.slots.lock().entry(key.clone()).or_default().clone()
    }

    fn layer(&self, id: String) -> Arc<LayerRef> {
        Arc::new(LayerRef { id, graveyard: self.graveyard.clone() })
    }

    /// Room on the node for `size`, held until dropped.
    pub async fn reserve(self: &Arc<Self>, size: Size) -> Result<Reservation, Couldnt> {
        let node = self.config.node;
        if !size.within(node) {
            return Err(Couldnt::spec(About::Size, format!("it asks for {} CPUs and {} MiB; this node runs at most {} CPUs and {} MiB at once", size.cpus(), size.memory_mb, node.cpus(), node.memory_mb)));
        }
        loop {
            let wait = self.changed.notified();
            tokio::pin!(wait);
            wait.as_mut().enable();
            {
                let mut in_use = self.in_use.lock();
                if in_use.plus(size).within(node) {
                    *in_use = in_use.plus(size);
                    return Ok(Reservation { pool: Arc::downgrade(self), size });
                }
            }
            wait.await;
        }
    }

    /// Room on the node for `job` and its image on the node: everything that refuses a job
    /// without its secrets, decided before any is read. The room is held until the returned
    /// [`Reservation`] (handed to [`Pool::run`]) goes; the image is what the job runs
    /// ([`Backend::ensure_image`]: `<name>@<digest>` on Docker).
    pub async fn admit(self: &Arc<Self>, size: Size, image: &str) -> Result<(Reservation, String), Couldnt> {
        self.host_guard().await?;
        let room = self.reserve(size).await?;
        let image = self.backend.ensure_image(image).await?;
        Ok((room, image))
    }

    /// Whether checks may run here as far as the node's host goes ([`HostAccess`]). Looked at on
    /// the first check, which waits for it; after that every 10 minutes, and every 30 s while the
    /// host answers (a rule added is seen soon), in the background: checks go by the last look
    /// meanwhile. A look that fails, or can't tell, is said and doesn't refuse.
    async fn host_guard(self: &Arc<Self>) -> Result<(), Couldnt> {
        let known = {
            let mut h = self.host.lock();
            if h.refusal.is_some() && !h.looking && h.until.is_none_or(|t| Instant::now() >= t) {
                h.looking = true;
                let pool = self.clone();
                tokio::spawn(async move {
                    let (refusal, wait) = pool.look_at_host().await;
                    *pool.host.lock() = HostLook { refusal: Some(refusal), until: Some(Instant::now() + wait), looking: false };
                });
            }
            h.refusal.clone()
        };
        let refusal = match known {
            Some(r) => r,
            None => {
                let _first = self.first_look.lock().await;
                let done = self.host.lock().refusal.clone();
                match done {
                    Some(r) => r,
                    None => {
                        let (refusal, wait) = self.look_at_host().await;
                        *self.host.lock() = HostLook { refusal: Some(refusal.clone()), until: Some(Instant::now() + wait), looking: false };
                        refusal
                    }
                }
            }
        };
        refusal.map_or(Ok(()), |why| Err(Couldnt::roll(why)))
    }

    /// A look at the node's host: the refusal it means under [`HostAccess`], and when to look
    /// again.
    async fn look_at_host(&self) -> (Option<String>, Duration) {
        let backend = self.backend.name();
        match self.backend.host_open().await {
            Ok(Host::Closed) => (None, Duration::from_secs(600)),
            Ok(Host::Open(what)) => match self.config.host_access {
                HostAccess::Refuse => {
                    let why = format!("this node's checks can reach its host ({what}); the node's deployer adds the firewall rule in docs/code/ci.md (\"The host\"), or sets ROLL_CODE_RUNNER_HOST_ACCESS=allow on a node only trusted repos use");
                    tracing::warn!(backend, "roll CI: {why}; checks are refused until it's closed");
                    (Some(why), Duration::from_secs(30))
                }
                HostAccess::Allow => {
                    tracing::warn!(backend, what = %what, "roll CI: this node's checks can reach its host (ROLL_CODE_RUNNER_HOST_ACCESS=allow): docs/code/ci.md, \"The host\"");
                    (None, Duration::from_secs(600))
                }
            },
            Ok(Host::Unknown(why)) => {
                tracing::warn!(backend, why = %why, "roll CI: can't tell what this node's checks reach of its host");
                (None, Duration::from_secs(600))
            }
            Err(e) => {
                tracing::warn!(backend, error = %format!("{e:#}"), "roll CI: couldn't look at what this node's checks reach of its host");
                (None, Duration::from_secs(30))
            }
        }
    }

    /// Run `job` for check `key.check` on `tree` in `room` ([`Pool::admit`]): warm on the blessed
    /// state when the tree is the repo's own, else cold. `branch` is the repo's default branch.
    /// Dropped part-way (a queue's timeout), its container, writable layer and volumes are removed
    /// before its room is given back ([`Inflight`]).
    #[allow(clippy::too_many_arguments)]
    pub async fn run(self: &Arc<Self>, key: &Key, tree: &Tree<'_>, branch: &str, job: &Job, fresh: bool, room: Reservation, tail: Arc<Mutex<Tail>>) -> PoolRun {
        let mut g = Inflight { pool: self.clone(), name: format!("roll-check-{}", crate::docker::random_suffix()), run: None, room: Some(room), armed: false };
        let preparing = Instant::now();
        let failed = |c: Couldnt, sync: Duration| PoolRun { end: End::Couldnt(c), warmth: None, sync, run: Duration::ZERO, note: None };
        let src = Src::of(tree);
        let warm = match self.warm(key, tree, branch, fresh).await {
            Ok(w) => w,
            Err(e) => return failed(Couldnt::roll(format!("{e:#}")), preparing.elapsed()),
        };
        match warm {
            Ok((generation, delta)) => {
                let head_then = tree.code.store.get_ref(tree.repo, branch).ok().flatten();
                let id = new_id();
                g.armed = true;
                g.run = Some(id.clone());
                let (out, files) = layers::tar_pipe();
                let whiteouts: Vec<String> = delta.whiteouts.iter().cloned().collect();
                let (sent, made) = tokio::join!(layers::send_files(src, &delta, out), self.backend.new_upper(&id, files, &whiteouts));
                if let Err(e) = made.and(sent) {
                    if let Some(id) = g.run.take() {
                        self.drop_upper(&id);
                    }
                    g.armed = false;
                    return failed(Couldnt::roll(format!("writing the changeset: {e:#}")), preparing.elapsed());
                }
                self.counts.add(WARM, 1);
                self.counts.add(FILES, delta.len());
                let sync = preparing.elapsed();
                let f = self.backend.run(&g.name, job, Fs::Layered { run: &id, lowers: generation.layers() }, tail).await;
                let passed = matches!(f.end, End::Exited(0));
                let mut note = None;
                if passed && tree.stage == Stage::Landing {
                    // Its size first, by what copying it would write (a sparse file counts whole)
                    // and by its entries (inodes run out before bytes do).
                    let (max, max_entries) = (self.config.promote_max_mb << 20, self.config.promote_max_entries);
                    match self.backend.upper_usage(&id).await {
                        Ok(u) if u.bytes <= max && u.entries <= max_entries => {
                            g.run = None;
                            self.offer(key, Candidate { run: id, from: generation, store: tree.code.store.clone(), repo: tree.repo.to_string(), branch: branch.to_string(), cs: tree.cs, head_then, at: Instant::now() });
                        }
                        r => {
                            let why = match r {
                                Ok(u) if u.bytes > max => format!("what it wrote ({} MiB) is past ROLL_CODE_RUNNER_PROMOTE_MAX_MB ({} MiB)", u.bytes >> 20, self.config.promote_max_mb),
                                Ok(u) => format!("what it wrote ({} entries) is past ROLL_CODE_RUNNER_PROMOTE_MAX_ENTRIES ({max_entries})", u.entries),
                                Err(e) => format!("its layer couldn't be measured: {e:#}"),
                            };
                            tracing::warn!(repo = %key.repo, check = %key.check, "roll CI: a passing landed run isn't kept: {why}");
                            self.counts.add(TOO_BIG, 1);
                            note = Some(format!("not kept for the next runs: {why}"));
                        }
                    }
                }
                if let Some(id) = g.run.take() {
                    self.drop_upper(&id);
                }
                g.armed = false;
                PoolRun { end: f.end, warmth: Some(Warmth::Warm { files: delta.len() }), sync: sync + f.prepare, run: f.run, note }
            }
            Err(why) => {
                self.counts.add(COLD, 1);
                if why == Cold::Fallback {
                    self.counts.add(FALLBACK, 1);
                }
                let whole = match layers::base(src) {
                    Ok(l) => l,
                    Err(e) => return failed(Couldnt::roll(format!("reading the tree: {e:#}")), preparing.elapsed()),
                };
                g.armed = true;
                let (out, files) = layers::tar_pipe();
                let (_, f) = tokio::join!(layers::send_files(src, &whole, out), self.backend.run(&g.name, job, Fs::Copied(files), tail));
                g.armed = false;
                PoolRun { end: f.end, warmth: Some(Warmth::Cold(why)), sync: preparing.elapsed().saturating_sub(f.run), run: f.run, note: None }
            }
        }
    }

    /// Whether a revert landed on the default branch between `since` (exclusive) and `head`: a
    /// changeset whose message has a line starting `This reverts ` (roll's own reverts,
    /// `Code::revert`, and `git revert`'s message). An outcome it can't tell (`since` more than 200
    /// first-parent steps down, or not an ancestor) counts as one: the state starts again.
    fn reverted_since(store: &Store, repo: &str, since: &ChangesetId, head: &ChangesetId) -> anyhow::Result<bool> {
        let log = store.log(repo, head, &code_store::LogQuery { limit: 200, ..Default::default() })?;
        for c in log {
            if c.id == *since {
                return Ok(false);
            }
            if c.message.lines().any(|l| l.starts_with("This reverts ")) {
                return Ok(true);
            }
        }
        Ok(true)
    }

    /// The generation a run of `tree` starts on and what to write over it, or why it's cold.
    #[allow(clippy::type_complexity)]
    async fn warm(self: &Arc<Self>, key: &Key, tree: &Tree<'_>, branch: &str, fresh: bool) -> anyhow::Result<Result<(Arc<Generation>, Layer), Cold>> {
        if !tree.trusted {
            return Ok(Err(Cold::Untrusted));
        }
        if fresh {
            return Ok(Err(Cold::Fresh));
        }
        if !self.layered().await {
            return Ok(Err(Cold::Fallback));
        }
        let slot = self.slot(key);
        *slot.used.lock() = Some(Instant::now());
        // A candidate whose tree is the head now goes first: this run starts on it.
        if slot.candidate.lock().is_some() {
            self.try_promote(key).await;
        }
        let src = Src::of(tree);
        let head = || tree.code.store.get_ref(tree.repo, branch);
        let mut generation = slot.current.lock().clone();
        if generation.is_none() {
            let _busy = slot.busy.lock().await;
            generation = slot.current.lock().clone();
            if generation.is_none() {
                let Some(h) = head()? else { return Ok(Err(Cold::NoHead)) };
                generation = Some(self.base(key, &slot, tree, h).await?);
            }
        }
        let mut generation = generation.expect("made above");
        // A revert landed since the state's head: what it carries may be the reverted change's
        // (a cache entry, an output), so it starts again from the head's tree.
        if let Some(h) = head()? {
            let clean = *generation.clean_to.lock();
            if h != clean {
                if Self::reverted_since(&tree.code.store, tree.repo, &clean, &h)? {
                    let _busy = slot.busy.lock().await;
                    let now = slot.current.lock().clone();
                    generation = match now {
                        // Started again (or promoted past a check of its own) meanwhile.
                        Some(g) if !Arc::ptr_eq(&g, &generation) => g,
                        _ => {
                            tracing::info!(repo = %key.repo, check = %key.check, "roll CI: a revert landed; the blessed state starts again from the head");
                            self.counts.add(REVERTED, 1);
                            self.base(key, &slot, tree, h).await?
                        }
                    };
                } else {
                    *generation.clean_to.lock() = h;
                }
            }
        }
        if layers::ignores_changed(src, &generation.head)? {
            // The head moved past a `.gitignore` change: its outputs are another set, so the
            // state starts again from the head's tree.
            let Some(h) = head()? else { return Ok(Err(Cold::NoHead)) };
            let at_head = Src { cs: h, ..src };
            if h != generation.head && layers::ignores_changed(at_head, &generation.head)? {
                let _busy = slot.busy.lock().await;
                let now = slot.current.lock().clone();
                generation = match now {
                    Some(g) if g.head == h => g,
                    _ => self.base(key, &slot, tree, h).await?,
                };
            }
            if layers::ignores_changed(src, &generation.head)? {
                return Ok(Err(Cold::Ignores));
            }
        }
        if generation.layers.len() > self.backend.max_lowers() {
            self.flatten_later(key);
            return Ok(Err(Cold::Deep));
        }
        let delta = layers::delta(src, &generation.head)?;
        Ok(Ok((generation, delta)))
    }

    /// A new blessed state for `key` from `head`'s tree alone. The caller holds the slot.
    async fn base(self: &Arc<Self>, key: &Key, slot: &Slot, tree: &Tree<'_>, head: ChangesetId) -> anyhow::Result<Arc<Generation>> {
        let src = Src { store: &tree.code.store, repo: tree.repo, cs: head };
        let whole = layers::base(src)?;
        let id = new_id();
        let (out, files) = layers::tar_pipe();
        let (sent, put) = tokio::join!(layers::send_files(src, &whole, out), self.backend.put_layer(&id, files, &[]));
        if let Err(e) = put.and(sent) {
            self.backend.drop_layer(&id).await;
            return Err(e.context("writing the blessed state"));
        }
        let g = Generation::new(head, vec![self.layer(id)]);
        *slot.current.lock() = Some(g.clone());
        self.counts.add(BASED, 1);
        self.write_record();
        let _ = key;
        Ok(g)
    }

    fn drop_upper(self: &Arc<Self>, run: &str) {
        let (b, run) = (self.backend.clone(), run.to_string());
        self.spawn(async move { b.drop_upper(&run).await });
    }

    /// A passing run of a landed tree: promoted once the tree is the default head (now, or when
    /// the lander gets there), if nothing moved the blessed state meanwhile.
    fn offer(self: &Arc<Self>, key: &Key, c: Candidate) {
        let slot = self.slot(key);
        if let Some(old) = slot.candidate.lock().replace(c) {
            self.counts.add(PASSED_OVER, 1);
            self.drop_upper(&old.run);
        }
        let (pool, key) = (self.clone(), key.clone());
        self.spawn(async move { pool.try_promote(&key).await });
    }

    /// Promote `key`'s candidate if its tree is the default head, or let it go if it never will
    /// be (the head moved elsewhere, the blessed state moved, it waited too long, the last
    /// promotion was too recent).
    async fn try_promote(self: &Arc<Self>, key: &Key) {
        let slot = self.slot(key);
        let _busy = slot.busy.lock().await;
        let Some(c) = slot.candidate.lock().take() else { return };
        let head = c.store.get_ref(&c.repo, &c.branch).ok().flatten();
        let current = slot.current.lock().clone();
        let moved = !current.as_ref().is_some_and(|g| Arc::ptr_eq(g, &c.from));
        let too_soon = slot.promoted.lock().is_some_and(|t| t.elapsed() < self.config.promote_every);
        if head != Some(c.cs) && head == c.head_then && !moved && c.at.elapsed() < HOLD {
            // Not the head yet, and nothing else landed: the lander may still get there. A newer
            // candidate offered meanwhile wins, and this one's layer goes.
            let superseded = {
                let mut held = slot.candidate.lock();
                match held.is_none() {
                    true => {
                        *held = Some(c);
                        None
                    }
                    false => Some(c),
                }
            };
            if let Some(c) = superseded {
                self.counts.add(PASSED_OVER, 1);
                self.backend.drop_upper(&c.run).await;
            }
            return;
        }
        if head != Some(c.cs) || moved || too_soon {
            self.counts.add(PASSED_OVER, 1);
            self.backend.drop_upper(&c.run).await;
            return;
        }
        let clean = *c.from.clean_to.lock();
        if clean != c.cs && Self::reverted_since(&c.store, &c.repo, &clean, &c.cs).unwrap_or(true) {
            // A revert landed since the state's head: neither the state nor what this run built on
            // it is kept; the next run starts from the head's tree.
            tracing::info!(repo = %c.repo, check = %key.check, "roll CI: a revert landed; the blessed state starts again from the head");
            self.counts.add(REVERTED, 1);
            self.backend.drop_upper(&c.run).await;
            *slot.current.lock() = None;
            self.write_record();
            return;
        }
        match self.promote(&c).await {
            Ok(g) => {
                let deep = g.layers.len() > self.config.max_layers.min(self.backend.max_lowers().saturating_sub(2));
                *slot.current.lock() = Some(g);
                *slot.promoted.lock() = Some(Instant::now());
                self.counts.add(PROMOTED, 1);
                self.write_record();
                if deep {
                    self.flatten_later(key);
                }
            }
            Err(e) => {
                tracing::warn!(repo = %c.repo, check = %key.check, error = %format!("{e:#}"), "roll CI: a passing run of the head wasn't promoted");
                self.counts.add(if e.downcast_ref::<TooBig>().is_some() { TOO_BIG } else { PASSED_OVER }, 1);
                self.backend.drop_upper(&c.run).await;
            }
        }
    }

    /// The candidate's writable layer and a fixup over it, on top of the generation it ran on.
    async fn promote(&self, c: &Candidate) -> anyhow::Result<Arc<Generation>> {
        let src = Src { store: &c.store, repo: &c.repo, cs: c.cs };
        let upper = self.backend.list_upper(&c.run).await?;
        let dirs = layers::fixup_dirs(src, &upper)?;
        let merged = if dirs.is_empty() { Vec::new() } else { self.backend.list_merged(&c.run, &dirs).await? };
        let fix = layers::fixup(src, &upper, &merged).await?;
        let (kept, fixed) = (new_id(), new_id());
        self.backend.keep_upper(&c.run, &kept).await?;
        let kept = self.layer(kept);
        let (out, files) = layers::tar_pipe();
        let whiteouts: Vec<String> = fix.whiteouts.iter().cloned().collect();
        let (sent, put) = tokio::join!(layers::send_files(src, &fix, out), self.backend.put_layer(&fixed, files, &whiteouts));
        if let Err(e) = put.and(sent) {
            self.backend.drop_layer(&fixed).await;
            return Err(e.context("writing the fixup"));
        }
        let mut layers = c.from.layers.clone();
        layers.extend([kept, self.layer(fixed)]);
        Ok(Generation::new(c.cs, layers))
    }

    fn flatten_later(self: &Arc<Self>, key: &Key) {
        let (pool, key) = (self.clone(), key.clone());
        self.spawn(async move {
            if let Err(e) = pool.flatten(&key).await {
                tracing::warn!(check = %key.check, error = %format!("{e:#}"), "roll CI: flattening a blessed state failed");
            }
        });
    }

    /// Replace `key`'s generation with one layer of what it shows, unless it moved meanwhile.
    pub async fn flatten(self: &Arc<Self>, key: &Key) -> anyhow::Result<()> {
        let slot = self.slot(key);
        let _busy = slot.busy.lock().await;
        let Some(g) = slot.current.lock().clone() else { return Ok(()) };
        if g.layers.len() < 2 {
            return Ok(());
        }
        let id = new_id();
        if let Err(e) = self.backend.flatten(&g.layers(), &id).await {
            self.backend.drop_layer(&id).await;
            return Err(e);
        }
        let flat = Generation::new(g.head, vec![self.layer(id)]);
        *flat.clean_to.lock() = *g.clean_to.lock();
        *slot.current.lock() = Some(flat);
        self.counts.add(FLATTENED, 1);
        self.write_record();
        Ok(())
    }

    /// Remove the layers nothing holds any more. One collection at a time: a second waits for the
    /// first, so [`Pool::settled`] returns only once what was dead is gone.
    async fn collect(&self) {
        let _one = self.collecting.lock().await;
        let dead = std::mem::take(&mut *self.graveyard.lock());
        for id in dead.into_iter().filter(|id| !id.is_empty()) {
            self.backend.drop_layer(&id).await;
            self.counts.add(COLLECTED, 1);
        }
    }

    /// Candidates whose tree became the head; keys unused past `keep`; layers to collect.
    async fn tick(self: &Arc<Self>) {
        let keys: Vec<Key> = self.slots.lock().iter().filter(|(_, s)| s.candidate.lock().is_some()).map(|(k, _)| k.clone()).collect();
        for k in keys {
            self.try_promote(&k).await;
        }
        let keep = self.config.keep;
        let stale: Vec<Key> = self.slots.lock().iter().filter(|(_, s)| s.used.lock().is_some_and(|t| t.elapsed() > keep) && s.candidate.lock().is_none()).map(|(k, _)| k.clone()).collect();
        if !stale.is_empty() {
            let gone: Vec<Arc<Slot>> = {
                let mut slots = self.slots.lock();
                stale.iter().filter_map(|k| slots.remove(k)).collect()
            };
            for s in gone {
                self.retire(&s);
            }
            self.write_record();
        }
        self.collect().await;
    }

    /// Past the disk bound: the least recently used key's state goes (one per look).
    async fn check_disk(self: &Arc<Self>) {
        let Some(used) = self.backend.usage().await else { return };
        let (mb, entries) = (used.bytes >> 20, used.entries);
        if mb <= self.config.disk_mb && entries <= self.config.disk_max_entries {
            return;
        }
        let lru = self.slots.lock().iter().filter(|(_, s)| s.current.lock().is_some()).min_by_key(|(_, s)| *s.used.lock()).map(|(k, _)| k.clone());
        if let Some(k) = lru {
            tracing::info!(used_mb = mb, bound_mb = self.config.disk_mb, entries, bound_entries = self.config.disk_max_entries, check = %k.check, "roll CI: over the disk bound; removing a blessed state");
            let gone = self.slots.lock().remove(&k);
            if let Some(s) = gone {
                self.retire(&s);
            }
            self.write_record();
            self.collect().await;
        }
    }

    fn write_record(&self) {
        let Some(path) = &self.record else { return };
        let list: Vec<Recorded> = self
            .slots
            .lock()
            .iter()
            .filter_map(|(k, s)| s.current.lock().as_ref().map(|g| Recorded { key: k.clone(), head: code_control::cs_id(&g.head), layers: g.layers() }))
            .collect();
        let write = || -> std::io::Result<()> {
            std::fs::create_dir_all(path.parent().unwrap_or(path))?;
            // A name of its own per write: two writers never share a temporary file.
            let tmp = path.with_extension(format!("json.{}.tmp", new_id()));
            std::fs::write(&tmp, serde_json::to_vec(&list).unwrap_or_default())?;
            std::fs::rename(&tmp, path)
        };
        if let Err(e) = write() {
            tracing::warn!(error = %e, "roll CI: couldn't record the blessed states");
        }
    }

    fn reserved_back(&self, size: Size) {
        {
            let mut in_use = self.in_use.lock();
            *in_use = in_use.minus(size);
        }
        self.changed.notify_waiters();
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Recorded {
    key: Key,
    head: String,
    layers: Vec<String>,
}

fn new_id() -> String {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).expect("random bytes");
    hex::encode(b)
}

async fn tend(pool: Weak<Pool>) {
    let mut disk = Instant::now();
    loop {
        tokio::time::sleep(TICK).await;
        let Some(p) = pool.upgrade() else { return };
        p.tick().await;
        if disk.elapsed() >= DISK_EVERY {
            disk = Instant::now();
            p.check_disk().await;
        }
    }
}

/// A run under way, holding its room. Dropped while `armed` (its future dropped part-way: a
/// queue's timeout, a stopped queue), it removes the run's container, writable layer and volumes,
/// and only then gives the room back; the container is removed once more a minute later, as a
/// create cut short may still finish.
struct Inflight {
    pool: Arc<Pool>,
    name: String,
    run: Option<String>,
    room: Option<Reservation>,
    armed: bool,
}

impl Drop for Inflight {
    fn drop(&mut self) {
        if !self.armed || tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let (name, run, room) = (std::mem::take(&mut self.name), self.run.take(), self.room.take());
        self.pool.counts.add(ABORTED, 1);
        let backend = self.pool.backend.clone();
        self.pool.spawn(async move {
            backend.abort(&name).await;
            if let Some(run) = run {
                backend.drop_upper(&run).await;
            }
            drop(room);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(60)).await;
                backend.abort(&name).await;
            });
        });
    }
}

/// Node room for a run ([`Pool::reserve`]), given back when dropped.
pub struct Reservation {
    pool: Weak<Pool>,
    size: Size,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if let Some(p) = self.pool.upgrade() {
            p.reserved_back(self.size);
        }
    }
}
