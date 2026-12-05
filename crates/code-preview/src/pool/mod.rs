//! Warm runners for checks (docs/code/ci.md). A runner is a long-lived sandbox for one [`Key`]
//! (a repo, an image, the secrets environment its jobs get); a check leases a slot in one
//! (waking or making a runner when none has room), its slot's work tree is moved to the check's
//! changeset by what changed, the check runs inside the running sandbox, and the slot goes back.
//! Several checks share a runner, packed by the CPUs and memory each asks for against the
//! runner's size; everything this node runs at once stays within the node's bound.
//!
//! [`Backend`] is where runners are: Docker on this host now ([`docker`]); the same pool is meant
//! to run on Fargate, on agent37 sandboxes and on customers' machines through a job-pulling
//! agent. It says nothing about Docker.
//!
//! What never shares a runner: a tree holding code from outside the repo (`trusted: false`) and a
//! check with `fresh = true` get a container of their own ([`crate::runner`]); a change's checks
//! and what decides a landing never share one ([`Stage`]). A job whose runner died, ran out of
//! memory or processes, or was left holding a process nobody accounts for is lost (never green)
//! and runs again alone; such a runner is removed.

pub mod docker;
pub mod sync;

use crate::docker::Tail;
use async_trait::async_trait;
use bytes::Bytes;
use code_control::{Stage, Tree};
use code_store::ChangesetId;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// What a runner is kept for: jobs of one key share runners (and the repo's cache of their
/// stage), jobs of two never do. Only trees that are all the repo's own run in runners.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub repo: String,
    /// A change's checks, or what decides a landing: what one writes the other never reads.
    pub stage: Stage,
    pub image: String,
    /// The roll secrets environment its jobs get (`roll.toml`'s `secrets`), if any.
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

    fn max(self, o: Size) -> Size {
        Size { millicpus: self.millicpus.max(o.millicpus), memory_mb: self.memory_mb.max(o.memory_mb) }
    }

    fn min(self, o: Size) -> Size {
        Size { millicpus: self.millicpus.min(o.millicpus), memory_mb: self.memory_mb.min(o.memory_mb) }
    }
}

/// The pool's limits (docs/code/ci.md, "Limits and settings").
#[derive(Clone, Debug)]
pub struct PoolConfig {
    /// A runner's size, unless one job asks for more.
    pub runner: Size,
    /// The most all runners awake and all single-use containers together may use.
    pub node: Size,
    /// Work trees (concurrent jobs) per runner.
    pub slots: usize,
    /// Runners kept on the node, awake or asleep.
    pub runners: usize,
    /// A runner with no jobs sleeps after this long.
    pub idle: Duration,
    /// An asleep runner is removed after this long.
    pub keep: Duration,
    /// The most a runner's slots and its repo's cache may hold on disk (MiB): past it, the
    /// least recently used idle slots go, then the cache.
    pub disk_mb: u64,
}

impl PoolConfig {
    /// The defaults for this host: runners of 4 CPUs and 8 GiB (four default checks of 1 CPU and
    /// 1 GiB each, or one build and a few linters), and the node bound at the host's CPUs and
    /// half its memory, leaving the rest to Postgres computes, previews and roll itself.
    pub fn for_host() -> PoolConfig {
        let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4) as u32;
        let memory = host_memory_mb().unwrap_or(16 << 10) / 2;
        PoolConfig {
            runner: Size { millicpus: 4000, memory_mb: 8 << 10 },
            node: Size { millicpus: cpus * 1000, memory_mb: memory.max(1024) },
            slots: 8,
            runners: 64,
            idle: Duration::from_secs(300),
            keep: Duration::from_secs(24 * 3600),
            disk_mb: 20 << 10,
        }
    }

    /// [`PoolConfig::for_host`] with `ROLL_CODE_RUNNER_*` settings from `get`.
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<PoolConfig> {
        let mut c = PoolConfig::for_host();
        let num = |k: &str| -> anyhow::Result<Option<f64>> {
            match get(k).map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) {
                None => Ok(None),
                Some(v) => v.parse::<f64>().ok().filter(|n| *n > 0.0 && n.is_finite()).map(Some).ok_or_else(|| anyhow::anyhow!("{k} must be a positive number, not {v:?}")),
            }
        };
        if let Some(n) = num("ROLL_CODE_RUNNER_CPUS")? {
            c.runner.millicpus = (n * 1000.0) as u32;
        }
        if let Some(n) = num("ROLL_CODE_RUNNER_MEMORY_MB")? {
            c.runner.memory_mb = n as u32;
        }
        if let Some(n) = num("ROLL_CODE_NODE_CPUS")? {
            c.node.millicpus = (n * 1000.0) as u32;
        }
        if let Some(n) = num("ROLL_CODE_NODE_MEMORY_MB")? {
            c.node.memory_mb = n as u32;
        }
        if let Some(n) = num("ROLL_CODE_RUNNER_SLOTS")? {
            c.slots = (n as usize).max(1);
        }
        if let Some(n) = num("ROLL_CODE_RUNNERS")? {
            c.runners = (n as usize).max(1);
        }
        if let Some(n) = num("ROLL_CODE_RUNNER_IDLE_S")? {
            c.idle = Duration::from_secs(n as u64);
        }
        if let Some(n) = num("ROLL_CODE_RUNNER_KEEP_S")? {
            c.keep = Duration::from_secs(n as u64);
        }
        if let Some(n) = num("ROLL_CODE_RUNNER_DISK_MB")? {
            c.disk_mb = n as u64;
        }
        Ok(c)
    }
}

fn host_memory_mb() -> Option<u32> {
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let kb: u64 = info.lines().find_map(|l| l.strip_prefix("MemTotal:"))?.trim().trim_end_matches("kB").trim().parse().ok()?;
    u32::try_from(kb / 1024).ok()
}

/// One check for a runner.
#[derive(Clone)]
pub struct PoolJob {
    pub check: String,
    /// Run as `sh -c <run>` in the slot's tree.
    pub run: String,
    /// Values go to the job by name, never on a command line.
    pub env: Vec<(String, String)>,
    pub size: Size,
    pub timeout: Duration,
}

/// How a slot's tree was brought to the changeset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SyncKind {
    /// What changed since the slot's last changeset, and what its last job changed.
    #[default]
    Delta,
    /// Every tracked file written again; ignored build outputs kept.
    Full,
    /// The slot emptied and the whole tree written.
    Fresh,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Synced {
    pub kind: SyncKind,
    /// Files written or removed.
    pub files: u64,
}

/// A job started in a runner: what its sync did, its output as it comes, and how it ended.
pub struct Started {
    pub synced: Synced,
    pub output: tokio::sync::mpsc::Receiver<Bytes>,
    pub exit: tokio::task::JoinHandle<anyhow::Result<Exit>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exit {
    pub code: i32,
    /// What started the job saw it end and ended what it left (`false`: the job took it down).
    pub clean: bool,
}

/// What became of a slot's runner while a job ran in it, as the backend saw it from outside the
/// job (nothing a job can write is believed).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct After {
    /// The runner hit its memory or process limit during the job (the kernel killed or refused
    /// something in it, maybe a neighbour's); `None` when the backend can't tell.
    pub limit: Option<bool>,
    /// The runner isn't there any more (killed, removed, its host gone).
    pub gone: bool,
    /// A process runs in it outside every live job's tree: something escaped its job.
    pub stray: bool,
}

/// What a runner keeps on disk: each slot's tree and its repo's cache (bytes).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub slots: Vec<(usize, u64)>,
    pub cache: u64,
}

/// Where runners are. Runners have names the pool picks; a slot is a number within a runner.
#[async_trait]
pub trait Backend: Send + Sync {
    fn name(&self) -> &'static str;
    /// Make a runner for `key` of `size` and start it.
    async fn create(&self, name: &str, key: &Key, size: Size) -> anyhow::Result<()>;
    /// Start an asleep runner again, its slots' trees as they were.
    async fn wake(&self, name: &str) -> anyhow::Result<()>;
    /// Stop a runner with no jobs, keeping its disk.
    async fn sleep(&self, name: &str) -> anyhow::Result<()>;
    /// Remove a runner and everything it keeps; idempotent.
    async fn remove(&self, name: &str);
    /// The runners a previous process of this node left: asleep once this returns (whatever
    /// they ran is ended), each with its key and size.
    async fn adopt(&self) -> Vec<(String, Key, Size)>;
    /// Bring the slot's tree to `tree`'s changeset, then start `job` in it. Returns once the
    /// job's command has started (the sync is part of starting: one round trip where the
    /// backend can).
    async fn start(&self, runner: &str, slot: usize, tree: &Tree<'_>, job: &PoolJob) -> anyhow::Result<Started>;
    /// End the job running in a slot: its whole process tree, nothing else in the runner.
    /// Whether its end is confirmed.
    async fn stop(&self, runner: &str, slot: usize) -> bool;
    /// After a job: what became of the runner while it ran.
    async fn release(&self, runner: &str, slot: usize) -> After;
    /// What a runner keeps on disk, where the backend can tell.
    async fn usage(&self, _runner: &str) -> Option<Usage> {
        None
    }
    /// Empty an idle slot (its next job gets a fresh copy).
    async fn evict(&self, _runner: &str, _slot: usize) {}
    /// Empty the cache a runner mounts (its repo's, for its stage).
    async fn clear_cache(&self, _runner: &str) {}
    /// Drop the dependency caches kept for a repo's runners: of one stage, or (`None`) all.
    async fn drop_cache(&self, _repo: &str, _stage: Option<Stage>) {}
}

/// How a job got its runner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Warmth {
    /// A runner that was running.
    Warm,
    /// An asleep runner, woken.
    Woken,
    /// A new runner.
    Cold,
}

/// How a pooled job ended.
#[derive(Debug, PartialEq)]
pub enum Ended {
    Exited(i32),
    TimedOut,
    /// Its runner ran out of memory or went away: never a result, run it again alone.
    Lost(String),
    Error(String),
}

pub struct PoolRun {
    pub ended: Ended,
    pub warmth: Option<Warmth>,
    pub synced: Option<Synced>,
    pub queued: Duration,
    pub sync: Duration,
    pub run: Duration,
}

impl PoolRun {
    fn failed(ended: Ended, queued: Duration) -> PoolRun {
        PoolRun { ended, warmth: None, synced: None, queued, sync: Duration::ZERO, run: Duration::ZERO }
    }
}

/// Counters, for tests and logs ([`Pool::counts`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PoolCounts {
    pub created: u64,
    pub woken: u64,
    /// Jobs that found a runner running.
    pub warm: u64,
    pub slept: u64,
    pub removed: u64,
    pub lost: u64,
    pub delta: u64,
    pub full: u64,
    pub fresh: u64,
    pub files: u64,
    /// After-job looks at a runner ([`Backend::release`]), and the time they took (µs).
    pub checks: u64,
    pub check_us: u64,
}

#[derive(Default)]
struct Counts([AtomicU64; 12]);

impl Counts {
    fn add(&self, i: usize, n: u64) {
        self.0[i].fetch_add(n, Ordering::Relaxed);
    }
}

const CREATED: usize = 0;
const WOKEN: usize = 1;
const WARM: usize = 2;
const SLEPT: usize = 3;
const REMOVED: usize = 4;
const LOST: usize = 5;
const DELTA: usize = 6;
const FULL: usize = 7;
const FRESH: usize = 8;
const FILES: usize = 9;
const CHECKS: usize = 10;
const CHECK_US: usize = 11;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Starting,
    Awake,
    Asleep,
}

struct Slot {
    busy: bool,
    /// Its job ended; the runner is being looked at (still busy).
    releasing: bool,
    cs: Option<ChangesetId>,
    check: Option<String>,
    /// Last given back.
    used: Instant,
}

impl Default for Slot {
    fn default() -> Slot {
        Slot { busy: false, releasing: false, cs: None, check: None, used: Instant::now() }
    }
}

/// Where a job could go in a runner, best first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Pick {
    /// A free slot that last ran this check at this changeset.
    Same(usize),
    /// A free slot that last ran this check (its build outputs).
    Check(usize),
    /// The slot that just ran this check, still being looked at: worth the moment's wait.
    Wait,
    /// A free slot at this changeset, then any free one, then a new one.
    Cs(usize),
    Any(usize),
    New(usize),
}

struct Runner {
    name: String,
    key: Key,
    size: Size,
    /// What its jobs asked for.
    used: Size,
    phase: Phase,
    slots: Vec<Slot>,
    last_used: Instant,
    /// Asleep since.
    asleep: Instant,
    /// Its disk last measured ([`Pool::check_disk`]).
    measured: Option<Instant>,
}

/// How often a runner's disk is measured, at most.
const DISK_EVERY: Duration = Duration::from_secs(300);

impl Runner {
    fn jobs(&self) -> usize {
        self.slots.iter().filter(|s| s.busy).count()
    }

    /// The best place in this runner for a job of `check` at `cs` ([`Pick`]).
    fn pick_slot(&self, check: &str, cs: &ChangesetId, max: usize) -> Option<Pick> {
        let same_check = |s: &Slot| s.check.as_deref() == Some(check);
        let mut best: Option<Pick> = (self.slots.len() < max).then_some(Pick::New(self.slots.len()));
        for (i, s) in self.slots.iter().enumerate() {
            let p = match (s.busy, s.releasing) {
                (false, _) if same_check(s) && s.cs.as_ref() == Some(cs) => Pick::Same(i),
                (false, _) if same_check(s) => Pick::Check(i),
                (false, _) if s.cs.as_ref() == Some(cs) => Pick::Cs(i),
                (false, _) => Pick::Any(i),
                (true, true) if same_check(s) => Pick::Wait,
                (true, _) => continue,
            };
            if best.is_none_or(|b| p < b) {
                best = Some(p);
            }
        }
        best
    }
}

#[derive(Default)]
struct State {
    runners: Vec<Runner>,
    /// Sizes of awake (and starting) runners and single-use containers.
    in_use: Size,
}

/// A slot leased for one job.
struct Lease {
    runner: String,
    slot: usize,
    need: Size,
    warmth: Warmth,
}

enum Step {
    Ready(Lease),
    /// The runner is starting (another job woke or made it): wait for it.
    Pending(Lease),
    Wake(Lease),
    Create(Lease, Key, Size),
    Wait,
}

pub struct Pool {
    backend: Arc<dyn Backend>,
    config: PoolConfig,
    state: Mutex<State>,
    changed: Notify,
    counts: Counts,
}

impl Pool {
    /// A pool on `backend`, with its reaper (runners asleep after the idle window, removed after
    /// the keep window or when the node keeps too many) running while the pool lives.
    pub fn new(backend: Arc<dyn Backend>, config: PoolConfig) -> Arc<Pool> {
        let pool = Arc::new(Pool { backend, config, state: Mutex::new(State::default()), changed: Notify::new(), counts: Counts::default() });
        if let Ok(h) = tokio::runtime::Handle::try_current() {
            let weak = Arc::downgrade(&pool);
            h.spawn(reap(weak));
        }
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
            created: c(CREATED),
            woken: c(WOKEN),
            warm: c(WARM),
            slept: c(SLEPT),
            removed: c(REMOVED),
            lost: c(LOST),
            delta: c(DELTA),
            full: c(FULL),
            fresh: c(FRESH),
            files: c(FILES),
            checks: c(CHECKS),
            check_us: c(CHECK_US),
        }
    }

    /// Runners kept now: (awake, asleep).
    pub fn runners(&self) -> (usize, usize) {
        let st = self.state.lock();
        let awake = st.runners.iter().filter(|r| r.phase != Phase::Asleep).count();
        (awake, st.runners.len() - awake)
    }

    /// Take what a previous process of this node left, asleep.
    pub async fn adopt(&self) {
        let found = self.backend.adopt().await;
        let mut st = self.state.lock();
        for (name, key, size) in found {
            if st.runners.iter().any(|r| r.name == name) {
                continue;
            }
            let now = Instant::now();
            st.runners.push(Runner { name, key, size, used: Size::default(), phase: Phase::Asleep, slots: Vec::new(), last_used: now, asleep: now, measured: None });
        }
    }

    /// Remove every runner kept for `repo`, and its cache.
    pub async fn drop_repo(&self, repo: &str) {
        let gone: Vec<String> = {
            let mut st = self.state.lock();
            let (gone, kept): (Vec<Runner>, Vec<Runner>) = std::mem::take(&mut st.runners).into_iter().partition(|r| r.key.repo == repo);
            st.runners = kept;
            for r in gone.iter().filter(|r| r.phase != Phase::Asleep) {
                st.in_use = st.in_use.minus(r.size);
            }
            gone.into_iter().map(|r| r.name).collect()
        };
        self.changed.notify_waiters();
        for name in gone {
            self.counts.add(REMOVED, 1);
            self.backend.remove(&name).await;
        }
        self.backend.drop_cache(repo, None).await;
    }

    /// Something escaped a job in a runner of `key`'s repo and stage: every runner of them goes
    /// (their jobs end as lost and run again alone), and so does their cache, which it may have
    /// written.
    fn drop_stage(self: &Arc<Self>, key: &Key) {
        let gone: Vec<Runner> = {
            let mut st = self.state.lock();
            let (gone, kept): (Vec<Runner>, Vec<Runner>) = std::mem::take(&mut st.runners).into_iter().partition(|r| r.key.repo == key.repo && r.key.stage == key.stage);
            st.runners = kept;
            for r in gone.iter().filter(|r| r.phase != Phase::Asleep) {
                st.in_use = st.in_use.minus(r.size);
            }
            gone
        };
        self.changed.notify_waiters();
        let (pool, key) = (self.clone(), key.clone());
        tokio::spawn(async move {
            for r in gone {
                pool.counts.add(REMOVED, 1);
                pool.backend.remove(&r.name).await;
            }
            pool.backend.drop_cache(&key.repo, Some(key.stage)).await;
        });
    }

    /// Room on the node for a single-use container of `size`, held until dropped: idle runners
    /// sleep to make it.
    pub async fn reserve(self: &Arc<Self>, size: Size) -> anyhow::Result<Reservation> {
        anyhow::ensure!(size.within(self.config.node), "it asks for more than this node runs at once ({} CPUs, {} MiB)", self.config.node.cpus(), self.config.node.memory_mb);
        loop {
            let wait = self.changed.notified();
            tokio::pin!(wait);
            wait.as_mut().enable();
            let sleep = {
                let mut st = self.state.lock();
                match self.make_room(&mut st, size) {
                    Some(sleep) => {
                        st.in_use = st.in_use.plus(size);
                        Some(sleep)
                    }
                    None => None,
                }
            };
            if let Some(sleep) = sleep {
                self.put_to_sleep(sleep);
                return Ok(Reservation { pool: Arc::downgrade(self), size });
            }
            let _ = tokio::time::timeout(Duration::from_secs(5), wait).await;
        }
    }

    /// Run `job` in a runner for `key`, its output into `tail`.
    pub async fn run(self: &Arc<Self>, key: &Key, tree: &Tree<'_>, job: &PoolJob, tail: Arc<Mutex<Tail>>) -> PoolRun {
        let begun = Instant::now();
        // The slot is held under a guard until it's given back: a run dropped anywhere below (a
        // merge queue's timeout) still stops its job and frees the slot.
        let mut held = match self.lease(key, job.size, &job.check, &tree.cs).await {
            Ok(l) => l,
            Err(e) => return PoolRun::failed(Ended::Error(format!("{e:#}")), begun.elapsed()),
        };
        let (runner, slot, warmth) = {
            let l = held.lease.as_ref().expect("held");
            (l.runner.clone(), l.slot, l.warmth)
        };
        let queued = begun.elapsed();
        let syncing = Instant::now();
        let started = match self.backend.start(&runner, slot, tree, job).await {
            Ok(s) => s,
            Err(e) => {
                // A runner that can't take a tree, or isn't there: the job runs again alone.
                let after = self.backend.release(&runner, slot).await;
                self.lost(&runner);
                self.give_back(held.take(), None);
                self.counts.add(LOST, 1);
                let why = if after.gone { "its runner went away".to_string() } else { format!("its runner couldn't start it: {e:#}") };
                return PoolRun { ended: Ended::Lost(why), warmth: Some(warmth), synced: None, queued, sync: syncing.elapsed(), run: Duration::ZERO };
            }
        };
        let sync = syncing.elapsed();
        let synced = started.synced;
        self.counts.add(match synced.kind {
            SyncKind::Delta => DELTA,
            SyncKind::Full => FULL,
            SyncKind::Fresh => FRESH,
        }, 1);
        self.counts.add(FILES, synced.files);
        let running = Instant::now();
        let mut output = started.output;
        let follow = async {
            while let Some(b) = output.recv().await {
                tail.lock().push(&b);
            }
        };
        let timed_out = tokio::time::timeout(job.timeout, follow).await.is_err();
        let mut stopped = true;
        if timed_out {
            stopped = self.backend.stop(&runner, slot).await;
            // Its processes are gone: the rest of its output is whatever was buffered.
            let _ = tokio::time::timeout(Duration::from_secs(30), async {
                while let Some(b) = output.recv().await {
                    tail.lock().push(&b);
                }
            })
            .await;
        }
        let exit = match tokio::time::timeout(Duration::from_secs(60), started.exit).await {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => Err(anyhow::anyhow!("{e}")),
            Err(_) => Err(anyhow::anyhow!("its end wasn't reported")),
        };
        let run = running.elapsed();
        let at = Some((tree.cs, job.check.clone()));
        self.ended(held.lease.as_mut().expect("held"), &at);
        // Every job, passed or not: what the runner holds now is looked at from outside the job
        // before its result counts.
        let looking = Instant::now();
        let after = self.backend.release(&runner, slot).await;
        self.counts.add(CHECKS, 1);
        self.counts.add(CHECK_US, looking.elapsed().as_micros() as u64);
        // The job took down what supervised it, a timeout's kill wasn't confirmed, something
        // escaped into the runner, or the runner went: it's not reused, and what ran in it runs
        // again alone.
        let abnormal = !stopped || (!timed_out && exit.as_ref().is_ok_and(|e| !e.clean));
        let why = if after.gone {
            Some("its runner went away")
        } else if after.stray {
            Some("its runner was left running a process outside any job")
        } else if abnormal && !timed_out {
            Some("it ended what supervised it in its runner")
        } else {
            None
        };
        if after.stray {
            self.drop_stage(key);
        } else if after.gone || abnormal {
            self.lost(&runner);
        }
        self.give_back(held.take(), at);
        self.check_disk(&runner);
        let done = |ended| PoolRun { ended, warmth: Some(warmth), synced: Some(synced), queued, sync, run };
        if timed_out {
            return done(Ended::TimedOut);
        }
        let failed = exit.as_ref().is_ok_and(|e| e.code != 0);
        let why = why.or(match (&exit, after.limit) {
            // The runner hit its memory or process limit while it ran: maybe a neighbour's doing.
            (Ok(_), Some(true)) if failed => Some("its runner hit its memory or process limit"),
            // Can't tell: a SIGKILL may have been the kernel's.
            (Ok(e), None) if e.code == 137 => Some("it was killed, maybe for its runner's memory"),
            _ => None,
        });
        if let Some(why) = why {
            self.counts.add(LOST, 1);
            return done(Ended::Lost(why.into()));
        }
        match exit {
            Ok(e) => done(Ended::Exited(e.code)),
            Err(e) => done(Ended::Error(format!("{e:#}"))),
        }
    }

    /// Past its disk bound (`PoolConfig::disk_mb`), at most every few minutes a runner: its least
    /// recently used idle slots are emptied, then its cache, and it's logged.
    fn check_disk(self: &Arc<Self>, runner: &str) {
        let due = {
            let mut st = self.state.lock();
            match st.runners.iter_mut().find(|r| r.name == runner) {
                Some(r) if r.measured.is_none_or(|m| m.elapsed() >= DISK_EVERY) => {
                    r.measured = Some(Instant::now());
                    true
                }
                _ => false,
            }
        };
        if !due {
            return;
        }
        let (pool, runner) = (self.clone(), runner.to_string());
        tokio::spawn(async move {
            let Some(u) = pool.backend.usage(&runner).await else { return };
            let limit = pool.config.disk_mb << 20;
            let mut total: u64 = u.slots.iter().map(|(_, b)| b).sum::<u64>() + u.cache;
            if total <= limit {
                return;
            }
            // Idle slots, least recently used first.
            let idle: Vec<usize> = {
                let st = pool.state.lock();
                let Some(r) = st.runners.iter().find(|r| r.name == runner) else { return };
                let mut v: Vec<(usize, Instant)> = r.slots.iter().enumerate().filter(|(_, s)| !s.busy).map(|(i, s)| (i, s.used)).collect();
                v.sort_by_key(|(_, t)| *t);
                v.into_iter().map(|(i, _)| i).collect()
            };
            for i in idle {
                if total <= limit {
                    break;
                }
                let Some(b) = u.slots.iter().find(|(s, _)| *s == i).map(|(_, b)| *b) else { continue };
                if !pool.take_idle(&runner, i) {
                    continue;
                }
                pool.backend.evict(&runner, i).await;
                pool.free_slot(&runner, i);
                total = total.saturating_sub(b);
                tracing::info!(runner, slot = i, mib = b >> 20, "a runner's disk passed its bound: emptied its least recently used slot");
            }
            if total > limit && pool.key_idle(&runner) {
                pool.backend.clear_cache(&runner).await;
                tracing::info!(runner, mib = u.cache >> 20, "a runner's disk passed its bound: emptied its cache");
            }
        });
    }

    /// Take an idle slot for eviction (busy until [`Pool::free_slot`]).
    fn take_idle(&self, runner: &str, slot: usize) -> bool {
        let mut st = self.state.lock();
        match st.runners.iter_mut().find(|r| r.name == runner).and_then(|r| r.slots.get_mut(slot)) {
            Some(s) if !s.busy => {
                s.busy = true;
                true
            }
            _ => false,
        }
    }

    fn free_slot(&self, runner: &str, slot: usize) {
        {
            let mut st = self.state.lock();
            if let Some(s) = st.runners.iter_mut().find(|r| r.name == runner).and_then(|r| r.slots.get_mut(slot)) {
                *s = Slot::default();
            }
        }
        self.changed.notify_waiters();
    }

    /// Nothing runs in any runner sharing `runner`'s cache (its repo and stage).
    fn key_idle(&self, runner: &str) -> bool {
        let st = self.state.lock();
        let Some(k) = st.runners.iter().find(|r| r.name == runner).map(|r| (r.key.repo.clone(), r.key.stage)) else { return false };
        st.runners.iter().filter(|r| r.key.repo == k.0 && r.key.stage == k.1).all(|r| r.jobs() == 0)
    }

    /// A slot for a job, held until it's given back (or its run is dropped).
    async fn lease(self: &Arc<Self>, key: &Key, need: Size, check: &str, cs: &ChangesetId) -> anyhow::Result<Held> {
        let biggest = self.config.runner.max(need).min(self.config.node);
        anyhow::ensure!(need.within(biggest), "it asks for more than this node runs at once ({} CPUs, {} MiB)", self.config.node.cpus(), self.config.node.memory_mb);
        loop {
            let wait = self.changed.notified();
            tokio::pin!(wait);
            wait.as_mut().enable();
            let (step, sleep, remove) = {
                let mut st = self.state.lock();
                self.step(&mut st, key, need, check, cs)
            };
            self.put_to_sleep(sleep);
            for name in remove {
                self.counts.add(REMOVED, 1);
                let backend = self.backend.clone();
                tokio::spawn(async move { backend.remove(&name).await });
            }
            let hold = |l: Lease| Held { pool: self.clone(), lease: Some(l) };
            match step {
                Step::Ready(l) => {
                    self.counts.add(WARM, 1);
                    return Ok(hold(l));
                }
                Step::Pending(l) => {
                    let name = l.runner.clone();
                    let mut h = hold(l);
                    if self.wait_awake(&name).await {
                        return Ok(h);
                    }
                    h.lease = None;
                    anyhow::bail!("its runner didn't start");
                }
                Step::Wake(l) => {
                    let name = l.runner.clone();
                    let mut h = hold(l);
                    // Spawned: a runner started for a job its caller dropped still ends up
                    // awake or forgotten.
                    let (pool, n) = (self.clone(), name.clone());
                    let r = tokio::spawn(async move {
                        let r = pool.backend.wake(&n).await;
                        pool.started(&n, r.is_ok());
                        r
                    })
                    .await?;
                    if let Err(e) = r {
                        h.lease = None;
                        anyhow::bail!("waking its runner: {e:#}");
                    }
                    self.counts.add(WOKEN, 1);
                    return Ok(h);
                }
                Step::Create(l, key, size) => {
                    let name = l.runner.clone();
                    let mut h = hold(l);
                    let (pool, n) = (self.clone(), name.clone());
                    let r = tokio::spawn(async move {
                        let r = pool.backend.create(&n, &key, size).await;
                        if r.is_err() {
                            // Whatever it made of it.
                            pool.backend.remove(&n).await;
                        }
                        pool.started(&n, r.is_ok());
                        r
                    })
                    .await?;
                    if let Err(e) = r {
                        h.lease = None;
                        anyhow::bail!("starting a runner: {e:#}");
                    }
                    self.counts.add(CREATED, 1);
                    return Ok(h);
                }
                Step::Wait => {
                    let _ = tokio::time::timeout(Duration::from_secs(5), wait).await;
                }
            }
        }
    }

    /// One look at the pool for a job: where it goes, which idle runners sleep and which asleep
    /// ones go to make room.
    fn step(&self, st: &mut State, key: &Key, need: Size, check: &str, cs: &ChangesetId) -> (Step, Vec<String>, Vec<String>) {
        let max = self.config.slots;
        let take = |r: &mut Runner, slot: usize, warmth: Warmth| {
            if slot == r.slots.len() {
                r.slots.push(Slot::default());
            }
            r.slots[slot].busy = true;
            r.used = r.used.plus(need);
            r.last_used = Instant::now();
            Lease { runner: r.name.clone(), slot, need, warmth }
        };
        // A runner of the key, running or starting, with room: the best slot, then the most
        // recently used runner.
        let mut best: Option<(usize, Pick)> = None;
        for (i, r) in st.runners.iter().enumerate() {
            if r.key != *key || r.phase == Phase::Asleep || !r.used.plus(need).within(r.size) {
                continue;
            }
            let Some(pick) = r.pick_slot(check, cs, max) else { continue };
            if best.is_none_or(|(b, bp)| pick < bp || (pick == bp && st.runners[b].last_used < r.last_used)) {
                best = Some((i, pick));
            }
        }
        if let Some((i, pick)) = best {
            let slot = match pick {
                Pick::Wait => return (Step::Wait, vec![], vec![]),
                Pick::Same(s) | Pick::Check(s) | Pick::Cs(s) | Pick::Any(s) | Pick::New(s) => s,
            };
            let r = &mut st.runners[i];
            return match r.phase {
                Phase::Starting => (Step::Pending(take(r, slot, Warmth::Cold)), vec![], vec![]),
                _ => (Step::Ready(take(r, slot, Warmth::Warm)), vec![], vec![]),
            };
        }
        // An asleep one: woken, if the node has room for it.
        let asleep = st.runners.iter().enumerate().filter(|(_, r)| r.key == *key && r.phase == Phase::Asleep && need.within(r.size)).max_by_key(|(_, r)| r.last_used).map(|(i, _)| i);
        if let Some(i) = asleep {
            let size = st.runners[i].size;
            let Some(sleep) = self.make_room(st, size) else { return (Step::Wait, vec![], vec![]) };
            st.in_use = st.in_use.plus(size);
            let r = &mut st.runners[i];
            r.phase = Phase::Starting;
            let slot = match r.pick_slot(check, cs, max) {
                Some(Pick::Same(s) | Pick::Check(s) | Pick::Cs(s) | Pick::Any(s) | Pick::New(s)) => s,
                _ => 0,
            };
            return (Step::Wake(take(r, slot, Warmth::Woken)), sleep, vec![]);
        }
        // A new one.
        let size = self.config.runner.max(need).min(self.config.node);
        let Some(sleep) = self.make_room(st, size) else { return (Step::Wait, vec![], vec![]) };
        let mut remove = Vec::new();
        while st.runners.len() >= self.config.runners {
            // Too many kept: the least recently used asleep one goes.
            let Some(i) = st.runners.iter().enumerate().filter(|(_, r)| r.phase == Phase::Asleep || sleep.contains(&r.name)).min_by_key(|(_, r)| r.last_used).map(|(i, _)| i) else { break };
            remove.push(st.runners.remove(i).name);
        }
        let sleep: Vec<String> = sleep.into_iter().filter(|n| !remove.contains(n)).collect();
        st.in_use = st.in_use.plus(size);
        let now = Instant::now();
        let name = format!("roll-runner-{}", crate::docker::random_suffix());
        st.runners.push(Runner { name, key: key.clone(), size, used: Size::default(), phase: Phase::Starting, slots: Vec::new(), last_used: now, asleep: now, measured: None });
        let r = st.runners.last_mut().expect("just pushed");
        let lease = take(r, 0, Warmth::Cold);
        (Step::Create(lease, key.clone(), size), sleep, remove)
    }

    /// Make room on the node for `size` by putting idle runners to sleep, least recently used
    /// first: the runners to sleep (already counted out), or `None` when even that isn't enough
    /// (nothing changes then).
    fn make_room(&self, st: &mut State, size: Size) -> Option<Vec<String>> {
        if st.in_use.plus(size).within(self.config.node) {
            return Some(Vec::new());
        }
        let mut idle: Vec<usize> = (0..st.runners.len()).filter(|&i| st.runners[i].phase == Phase::Awake && st.runners[i].jobs() == 0).collect();
        idle.sort_by_key(|&i| st.runners[i].last_used);
        let mut freed = Size::default();
        let mut chosen = Vec::new();
        for i in idle {
            if st.in_use.minus(freed).plus(size).within(self.config.node) {
                break;
            }
            freed = freed.plus(st.runners[i].size);
            chosen.push(i);
        }
        if !st.in_use.minus(freed).plus(size).within(self.config.node) {
            return None;
        }
        let now = Instant::now();
        let mut names = Vec::new();
        for i in chosen {
            let r = &mut st.runners[i];
            r.phase = Phase::Asleep;
            r.asleep = now;
            names.push(r.name.clone());
        }
        st.in_use = st.in_use.minus(freed);
        Some(names)
    }

    fn put_to_sleep(&self, names: Vec<String>) {
        for name in names {
            self.counts.add(SLEPT, 1);
            let backend = self.backend.clone();
            tokio::spawn(async move {
                if let Err(e) = backend.sleep(&name).await {
                    tracing::debug!(runner = %name, error = %format!("{e:#}"), "putting a runner to sleep");
                }
            });
        }
    }

    /// A runner that was starting is up (or failed to start, and is forgotten).
    fn started(&self, name: &str, ok: bool) {
        {
            let mut st = self.state.lock();
            if let Some(i) = st.runners.iter().position(|r| r.name == name) {
                if ok {
                    st.runners[i].phase = Phase::Awake;
                } else {
                    let r = st.runners.remove(i);
                    st.in_use = st.in_use.minus(r.size);
                }
            }
        }
        self.changed.notify_waiters();
    }

    /// Wait for a starting runner: whether it came up.
    async fn wait_awake(&self, name: &str) -> bool {
        loop {
            let wait = self.changed.notified();
            tokio::pin!(wait);
            wait.as_mut().enable();
            match self.state.lock().runners.iter().find(|r| r.name == name).map(|r| r.phase) {
                Some(Phase::Awake) => return true,
                Some(Phase::Starting) => {}
                _ => return false,
            }
            let _ = tokio::time::timeout(Duration::from_secs(5), wait).await;
        }
    }

    /// A runner that died, ran out of memory or couldn't take a tree: forgotten and removed;
    /// jobs still in it end as lost when they notice.
    fn lost(&self, name: &str) {
        let removed = {
            let mut st = self.state.lock();
            match st.runners.iter().position(|r| r.name == name) {
                Some(i) => {
                    let r = st.runners.remove(i);
                    if r.phase != Phase::Asleep {
                        st.in_use = st.in_use.minus(r.size);
                    }
                    true
                }
                None => false,
            }
        };
        if removed {
            self.counts.add(REMOVED, 1);
            let (backend, name) = (self.backend.clone(), name.to_string());
            tokio::spawn(async move { backend.remove(&name).await });
            self.changed.notify_waiters();
        }
    }

    /// A job ended: what it asked for is free now; its slot stays taken (scanned) until it's
    /// given back.
    fn ended(&self, lease: &mut Lease, at: &Option<(ChangesetId, String)>) {
        {
            let mut st = self.state.lock();
            if let Some(r) = st.runners.iter_mut().find(|r| r.name == lease.runner) {
                r.used = r.used.minus(lease.need);
                if let Some(s) = r.slots.get_mut(lease.slot) {
                    s.releasing = true;
                    if let Some((cs, check)) = at {
                        (s.cs, s.check) = (Some(*cs), Some(check.clone()));
                    }
                }
            }
        }
        lease.need = Size::default();
        self.changed.notify_waiters();
    }

    /// A job's slot back, with the changeset and check it ran (`None`: its tree is unknown).
    fn give_back(&self, lease: Lease, at: Option<(ChangesetId, String)>) {
        {
            let mut st = self.state.lock();
            if let Some(r) = st.runners.iter_mut().find(|r| r.name == lease.runner) {
                r.used = r.used.minus(lease.need);
                r.last_used = Instant::now();
                if let Some(s) = r.slots.get_mut(lease.slot) {
                    s.busy = false;
                    s.releasing = false;
                    s.used = Instant::now();
                    match at {
                        Some((cs, check)) => (s.cs, s.check) = (Some(cs), Some(check)),
                        None => s.cs = None,
                    }
                }
            }
        }
        self.changed.notify_waiters();
    }

    fn reserved_back(&self, size: Size) {
        {
            let mut st = self.state.lock();
            st.in_use = st.in_use.minus(size);
        }
        self.changed.notify_waiters();
    }

    /// Sleep idle runners past the idle window, remove asleep ones past the keep window.
    fn tidy(&self) {
        let now = Instant::now();
        let (sleep, remove) = {
            let mut st = self.state.lock();
            let mut sleep = Vec::new();
            let mut freed = Size::default();
            for r in st.runners.iter_mut().filter(|r| r.phase == Phase::Awake && r.jobs() == 0 && now.duration_since(r.last_used) >= self.config.idle) {
                r.phase = Phase::Asleep;
                r.asleep = now;
                freed = freed.plus(r.size);
                sleep.push(r.name.clone());
            }
            st.in_use = st.in_use.minus(freed);
            let keep = self.config.keep;
            let (gone, kept): (Vec<Runner>, Vec<Runner>) = std::mem::take(&mut st.runners).into_iter().partition(|r| r.phase == Phase::Asleep && now.duration_since(r.asleep) >= keep && !sleep.contains(&r.name));
            st.runners = kept;
            (sleep, gone.into_iter().map(|r| r.name).collect::<Vec<_>>())
        };
        self.put_to_sleep(sleep);
        for name in remove {
            self.counts.add(REMOVED, 1);
            let backend = self.backend.clone();
            tokio::spawn(async move { backend.remove(&name).await });
        }
    }
}

async fn reap(pool: Weak<Pool>) {
    loop {
        let every = match pool.upgrade() {
            Some(p) => (p.config.idle / 4).clamp(Duration::from_millis(200), Duration::from_secs(30)),
            None => return,
        };
        tokio::time::sleep(every).await;
        match pool.upgrade() {
            Some(p) => p.tidy(),
            None => return,
        }
    }
}

/// A leased slot, handed back however its run ends: a run whose caller gave up on it (the merge
/// queue's timeout drops it) has its job stopped and its slot back, its tree unknown.
struct Held {
    pool: Arc<Pool>,
    lease: Option<Lease>,
}

impl Held {
    fn take(&mut self) -> Lease {
        self.lease.take().expect("a lease is taken once")
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let Some(l) = self.lease.take() else { return };
        let pool = self.pool.clone();
        if let Ok(h) = tokio::runtime::Handle::try_current() {
            h.spawn(async move {
                // A stop that isn't confirmed loses the runner, as on the normal path.
                let stopped = pool.backend.stop(&l.runner, l.slot).await;
                let after = pool.backend.release(&l.runner, l.slot).await;
                let key = pool.state.lock().runners.iter().find(|r| r.name == l.runner).map(|r| r.key.clone());
                match key {
                    Some(k) if after.stray => pool.drop_stage(&k),
                    _ if after.gone || after.stray || !stopped => pool.lost(&l.runner),
                    _ => {}
                }
                pool.give_back(l, None);
            });
        }
    }
}

/// Node room for a single-use container ([`Pool::reserve`]), given back when dropped.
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
