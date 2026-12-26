//! Checks on roll's own machines (docs/code/ci-hosted.md): each a small virtual machine on
//! roll's servers that runs one repo's jobs, many at once, each job in a container of its own.
//!
//! - **Whose.** A machine takes the jobs of one repo with one secrets environment, never code
//!   from outside the repo: nothing a job leaves behind meets another repo's, or a value it
//!   may not have.
//! - **Who decides.** The repo's owner node, in memory: every job of the repo runs there
//!   already, its machines' links end there, and a job goes to the fullest machine with room
//!   (so the others empty and sleep). No job writes a row here; hundreds a second are placed
//!   with none.
//! - **How many.** As many as the jobs waiting need ([`fleet`]): asleep ones wake first, then new
//!   ones are made. One with nothing to do sleeps within seconds, and a sleeping machine costs next
//!   to nothing and wakes with everything still warm.
//! - **When roll's servers are full** jobs wait, and accounts take turns ([`super::share`]). They
//!   never go elsewhere for that: it would cost several times as much, and not end.
//! - **When it can't.** Where the machines service fails, jobs go to roll's other runner, as if there
//!   were no machines. A machine that goes away while a job runs is roll's failure: the job is
//!   run again, free.
//!
//! The link is `link.rs`, the machines themselves `fleet.rs`, their table `store.rs`.

pub mod fleet;
pub mod link;
pub mod store;

use super::share::Held;
use super::{RunnerEnd, STOP_DRAIN};
use crate::agents::sandbox::SandboxBackend;
use crate::agents::sandbox::machines::{MachinesConfig, Purpose};
use crate::ci::RunLog;
use crate::model::RepoRow;
use crate::{Cause, Code};
use agent_proto::ci::{Ended, LinkFrame, Piece, PieceKind, Start, Watch};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Notify, mpsc, oneshot};

/// What a job may send before its run took what came earlier; past it its machine is cut off
/// (the runner keeps to 1 MiB).
const COMING: usize = 8 << 20;

#[derive(Clone)]
pub enum Backend {
    /// roll's machines service.
    Machines(MachinesConfig),
    /// Tests.
    External(Arc<dyn SandboxBackend>),
}

impl std::fmt::Debug for Backend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Backend::Machines(_) => "machines",
            Backend::External(_) => "external",
        })
    }
}

#[derive(Clone, Debug)]
pub struct HostedConfig {
    pub backend: Backend,
    /// The roll API as machines reach it (`https://api.roll.sh`).
    pub api: String,
    /// Sizes made, in vCPUs, smallest first; each has [`GB_PER_VCPU`] of memory a vCPU.
    pub sizes: Vec<u32>,
    /// A machine with nothing to do this long sleeps.
    pub idle: Duration,
    /// One asleep this long is deleted.
    pub forget: Duration,
    /// One this old, or that ran this many jobs, is replaced once it's idle.
    pub max_age: Duration,
    pub max_jobs: i64,
    /// How long a new machine, and a woken one, may take to be back on its link.
    pub make_wait: Duration,
    pub wake_wait: Duration,
}

pub const GB_PER_VCPU: u32 = 4;

impl HostedConfig {
    pub fn new(backend: Backend, api: String) -> HostedConfig {
        HostedConfig {
            backend,
            api,
            sizes: vec![4, 8, 16],
            idle: Duration::from_secs(10),
            forget: Duration::from_secs(24 * 3600),
            max_age: Duration::from_secs(12 * 3600),
            max_jobs: 500,
            make_wait: Duration::from_secs(180),
            wake_wait: Duration::from_secs(30),
        }
    }

    /// `ROLL_CI_MACHINES_IMAGE` (the runner's image, pinned by digest) turns roll's machines on
    /// for checks, with a key of the machines service (`ROLL_CI_MACHINES_API_KEY`: a tenant of its own, whose
    /// limits and warm images aren't the sandboxes'; `ROLL_MACHINES_URL`) and `ROLL_CI_MACHINES_ROLL_URL`, the roll API
    /// as machines reach it.
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Option<HostedConfig>> {
        let Some(image) = get("ROLL_CI_MACHINES_IMAGE") else { return Ok(None) };
        let key = get("ROLL_CI_MACHINES_API_KEY").ok_or_else(|| anyhow::anyhow!("ROLL_CI_MACHINES_IMAGE needs ROLL_CI_MACHINES_API_KEY, a key of its own at the machines service"))?;
        let api = get("ROLL_CI_MACHINES_ROLL_URL").ok_or_else(|| anyhow::anyhow!("ROLL_CI_MACHINES_IMAGE needs ROLL_CI_MACHINES_ROLL_URL, the roll API as machines reach it"))?;
        let mut m = MachinesConfig::new(key, image).map_err(|e| anyhow::anyhow!("ROLL_CI_MACHINES_IMAGE: {e}"))?;
        m.purpose = Purpose::Checks;
        if let Some(u) = get("ROLL_MACHINES_URL") {
            m.url = u;
        }
        m.image_from = get("ROLL_CI_MACHINES_IMAGE_FROM");
        Ok(Some(HostedConfig::new(Backend::Machines(m), api)))
    }
}

/// What a machine's link is told: a frame, or to close with a code.
pub(crate) enum Down {
    Frame(LinkFrame),
    Close(u16, &'static str),
}

pub(crate) enum JobEvent {
    Piece(Piece),
    /// Its machine is gone, and why.
    Lost(&'static str),
}

struct Job {
    cpus: f64,
    memory_mb: u32,
    /// The tree it runs on: the only one its machine may fetch for it.
    changeset: String,
    /// What starts it, until it's on a link.
    start: Option<Box<Start>>,
    events: mpsc::UnboundedSender<JobEvent>,
    /// The last piece that came, and the last its run took.
    came: u64,
    took: u64,
    /// Bytes that came and weren't taken yet.
    coming: usize,
}

/// A machine that's up, as this node knows it.
struct Live {
    environment: String,
    vcpus: f64,
    memory_mb: u32,
    seal_key: String,
    /// Its link, by number; `None` since it dropped (the jobs go on: it may be back).
    link: Option<(u64, mpsc::UnboundedSender<Down>)>,
    dropped: Instant,
    jobs: HashMap<String, Job>,
    /// Jobs it ran here, and since when it has had none.
    ran: i64,
    idle: Instant,
    /// Takes no more jobs: it's to be replaced, or going to sleep.
    closing: bool,
    resting: bool,
    /// Takes no more while roll's machines are full: it goes back once empty, for whoever waits
    /// with less running.
    yields: bool,
}

impl Live {
    fn free(&self) -> (f64, i64) {
        let (cpus, memory) = self.jobs.values().fold((0.0, 0), |(c, m), j| (c + j.cpus, m + i64::from(j.memory_mb)));
        (self.vcpus - cpus, i64::from(self.memory_mb) - memory)
    }

    fn takes(&self) -> bool {
        self.link.is_some() && !self.closing && !self.resting && !self.yields
    }

    fn fits(&self, w: &Asking) -> bool {
        let (c, m) = self.free();
        self.takes() && self.environment == w.environment && w.cpus <= c + 1e-9 && i64::from(w.memory_mb) <= m
    }

    fn say(&self, f: LinkFrame) -> bool {
        self.link.as_ref().is_some_and(|(_, l)| l.send(Down::Frame(f)).is_ok())
    }
}

/// What a job asks of a machine.
struct Asking {
    job: String,
    environment: String,
    cpus: f64,
    memory_mb: u32,
    changeset: String,
}

/// A job waiting for a machine with room.
struct Want {
    asks: Asking,
    /// `None`: no machine is to be had, run it elsewhere.
    reply: oneshot::Sender<Option<Placed>>,
}

struct Placed {
    machine: String,
    seal_key: String,
    events: mpsc::UnboundedReceiver<JobEvent>,
}

#[derive(Default)]
struct Pool {
    machines: HashMap<String, Live>,
    wants: VecDeque<Want>,
    /// Why those wanting wait, when it isn't for a machine on its way.
    held: Option<Held>,
    /// Not before this is a machine asked for again.
    again: Option<Instant>,
    /// It stands among those who wait for room.
    queued: bool,
}

impl Pool {
    /// A place on the fullest machine that has room.
    fn place(&mut self, w: &Asking) -> Option<Placed> {
        let (id, live) = self.machines.iter_mut().filter(|(_, l)| l.fits(w)).min_by(|a, b| a.1.free().0.total_cmp(&b.1.free().0))?;
        let (events, rx) = mpsc::unbounded_channel();
        live.jobs.insert(w.job.clone(), Job { cpus: w.cpus, memory_mb: w.memory_mb, changeset: w.changeset.clone(), start: None, events, came: 0, took: 0, coming: 0 });
        live.ran += 1;
        Some(Placed { machine: id.clone(), seal_key: live.seal_key.clone(), events: rx })
    }

    /// Give those waiting the room there is now, first come first served; one too large for it
    /// doesn't hold up the smaller ones behind it. Thousands may wait, of a few shapes: a shape that
    /// found no room isn't tried again.
    fn fill(&mut self) {
        let mut full: Vec<(String, f64, u32)> = Vec::new();
        let mut at = 0;
        while at < self.wants.len() {
            let w = &self.wants[at].asks;
            if self.wants[at].reply.is_closed() {
                self.wants.remove(at);
                continue;
            }
            if full.iter().any(|(e, c, m)| *e == w.environment && w.cpus >= *c && w.memory_mb >= *m) {
                at += 1;
                continue;
            }
            // Out of the queue for as long as it's tried: `place` needs the machines.
            let want = self.wants.remove(at).expect("in range");
            match self.place(&want.asks) {
                Some(p) => {
                    if let Err(Some(p)) = want.reply.send(Some(p))
                        && let Some(l) = self.machines.get_mut(&p.machine)
                    {
                        // It stopped waiting this moment.
                        l.jobs.remove(&want.asks.job);
                    }
                }
                None => {
                    full.push((want.asks.environment.clone(), want.asks.cpus, want.asks.memory_mb));
                    self.wants.insert(at, want);
                    at += 1;
                }
            }
        }
    }
}

/// This node's part in roll's machines: the pools of the repos it owns.
pub struct Hosted {
    pub(crate) backend: Option<Arc<dyn SandboxBackend>>,
    pools: Mutex<HashMap<String, Pool>>,
    /// The repos tended here ([`fleet`]), and how to have one looked at now.
    tended: Mutex<HashMap<String, Arc<Notify>>>,
    /// Machines something is being done to: one thing at a time.
    acting: Mutex<HashSet<String>>,
    /// The machines service failed a moment ago: jobs don't wait for it until then.
    down: Mutex<Option<Instant>>,
    next_link: std::sync::atomic::AtomicU64,
}

impl Hosted {
    pub fn new(config: Option<&HostedConfig>) -> anyhow::Result<Hosted> {
        let backend: Option<Arc<dyn SandboxBackend>> = match config.map(|c| &c.backend) {
            None => None,
            Some(Backend::Machines(m)) => Some(Arc::new(crate::agents::sandbox::machines::Machines::new(m.clone())?)),
            Some(Backend::External(b)) => Some(b.clone()),
        };
        Ok(Hosted { backend, pools: Mutex::default(), tended: Mutex::default(), acting: Mutex::default(), down: Mutex::default(), next_link: Default::default() })
    }

    /// The tree `changeset` is one a job on `machine` runs on.
    pub(crate) fn runs_on(&self, repo_id: &str, machine: &str, changeset: &str) -> bool {
        self.pools.lock().get(repo_id).and_then(|p| p.machines.get(machine)).is_some_and(|l| l.jobs.values().any(|j| j.changeset == changeset))
    }
}

/// A job for one of roll's machines, its values read already.
pub struct HostedJob<'a> {
    pub check: &'a str,
    pub image: &'a str,
    pub command: &'a str,
    pub watch: Option<Watch>,
    pub env: Vec<(String, String)>,
    /// The values of its secrets environment, sealed on their way to the machine.
    pub secrets: Vec<(String, String)>,
    pub timeout: Duration,
}

/// How a job on a machine of roll's went.
pub struct HostedRun {
    pub end: RunnerEnd,
    pub prepare: Duration,
    pub run: Duration,
    pub used: Option<ci_watch::Report>,
}

/// A job's place on a machine: given back when it's dropped, and its container with it if it
/// hasn't ended.
pub struct Place {
    code: Arc<Code>,
    repo: RepoRow,
    job: String,
    changeset: String,
    cpus: f64,
    memory_mb: u32,
    placed: Placed,
    ended: bool,
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut pools = self.code.ci_hosted.pools.lock();
        let Some(pool) = pools.get_mut(&self.repo.id) else { return };
        if let Some(live) = pool.machines.get_mut(&self.placed.machine) {
            live.jobs.remove(&self.job);
            if live.jobs.is_empty() {
                live.idle = Instant::now();
            }
            if !self.ended {
                live.say(LinkFrame::Forget { job: self.job.clone() });
            }
        }
        pool.fill();
    }
}

/// Where a job of a trusted tree may run.
pub enum Asked {
    Placed(Box<Place>),
    /// Not on a machine of roll's: there are none, it's larger than any, or none is to be had.
    Elsewhere,
    /// It asks for more vCPUs than the owner's plan runs at once.
    OverPlan(u32),
}

impl Code {
    /// A place for a job of `repo`'s own code on one of roll's machines, waited for while the
    /// repo's machines, the owner's plan or roll's servers are full; `waits` hears what for.
    /// Dropping the future stops the wait.
    pub async fn ci_place(&self, repo: &RepoRow, environment: Option<&str>, cpus: f64, memory_mb: u32, tree: &code_store::ChangesetId, waits: &(dyn Fn(Option<&'static str>) + Send + Sync)) -> Asked {
        let (Some(cfg), Some(me)) = (self.config.ci_hosted.as_ref().filter(|_| self.ci_hosted.backend.is_some()), self.me.upgrade()) else { return Asked::Elsewhere };
        let largest = cfg.sizes.iter().max().copied().unwrap_or(0);
        if cpus > f64::from(largest) || memory_mb > largest * GB_PER_VCPU * 1024 {
            return Asked::Elsewhere;
        }
        if let Some(limit) = self.ci_vcpu_limit(&repo.owner_id)
            && (cpus > f64::from(limit) || memory_mb > limit * GB_PER_VCPU * 1024)
        {
            return Asked::OverPlan(limit);
        }
        let asks = Asking { job: crate::new_id("cij"), environment: environment.unwrap_or_default().to_string(), cpus, memory_mb, changeset: crate::cs_id(tree) };
        let (job, changeset) = (asks.job.clone(), asks.changeset.clone());
        let place = |placed| Asked::Placed(Box::new(Place { code: me.clone(), repo: repo.clone(), job, changeset, cpus, memory_mb, placed, ended: false }));
        let waiting = {
            let mut pools = self.ci_hosted.pools.lock();
            let pool = pools.entry(repo.id.clone()).or_default();
            // Whoever waits already found no room for their own shape: one that finds some takes
            // nobody's.
            match pool.place(&asks) {
                Some(p) => {
                    drop(pools);
                    return place(p);
                }
                None => {
                    let (reply, placed) = oneshot::channel();
                    pool.wants.push_back(Want { asks, reply });
                    placed
                }
            }
        };
        me.tend_ci(&repo.id);
        let mut waiting = waiting;
        let placed = loop {
            match tokio::time::timeout(Duration::from_secs(1), &mut waiting).await {
                Ok(p) => break p,
                Err(_) => {
                    let held = self.ci_hosted.pools.lock().get(&repo.id).and_then(|p| p.held);
                    waits(held.map(Held::says));
                }
            }
        };
        waits(None);
        match placed {
            Ok(Some(placed)) => place(placed),
            _ => Asked::Elsewhere,
        }
    }

    /// vCPUs the owner's plan, or the operator, lets run at once on roll's machines; `None` is no
    /// limit.
    pub(crate) fn ci_vcpu_limit(&self, owner_id: &str) -> Option<u32> {
        let billing = self.roll_billing()?;
        let account = self.sandbox_account(owner_id, None).ok()?;
        billing.ci_vcpus(&account).unwrap_or_else(|e| {
            tracing::warn!(owner = owner_id, error = %e, "asking roll billing how many vCPUs checks may use");
            None
        })
    }
}

impl Place {
    pub fn machine(&self) -> &str {
        &self.placed.machine
    }

    /// Run `job` here: its output to `out` as it comes, a person's stop (`log`) passed on. The
    /// log is armed with the job's values before this.
    pub async fn run(mut self, job: HostedJob<'_>, log: &RunLog, out: &(dyn Fn(&[u8]) + Send + Sync)) -> HostedRun {
        let couldnt = |why: String| HostedRun { end: RunnerEnd::Couldnt { cause: Cause::Roll, about: None, why }, prepare: Duration::ZERO, run: Duration::ZERO, used: None };
        let sealed_env = if job.secrets.is_empty() {
            None
        } else {
            let plain = zeroize::Zeroizing::new(serde_json::to_string(&job.secrets).unwrap_or_default());
            match agent_proto::seal::seal_with(&self.placed.seal_key, &Start::seal_context(&self.job, 1), &plain) {
                Ok(s) => Some(s),
                Err(e) => return couldnt(format!("its machine's key: {e}")),
            }
        };
        let lease = self.code.config.ci_runners.lease;
        let start = Start {
            job: self.job.clone(),
            attempt: 1,
            repo: self.repo.full_name(),
            check: job.check.to_string(),
            lease_ms: lease.as_millis() as u64,
            grant: String::new(),
            changeset: self.changeset.clone(),
            image: job.image.to_string(),
            run: job.command.to_string(),
            env: job.env,
            sealed_env,
            cpus: self.cpus,
            memory_mb: self.memory_mb,
            timeout_ms: job.timeout.as_millis() as u64,
            watch: job.watch,
        };
        self.with(|_, live| {
            if !live.say(LinkFrame::Start(Box::new(start.clone())))
                && let Some(j) = live.jobs.get_mut(&self.job)
            {
                j.start = Some(Box::new(start));
            }
        });
        let began = Instant::now();
        let hard = tokio::time::Instant::now() + job.timeout + super::PREPARE + lease;
        let mut used = None;
        let mut stopping = log.stopping();
        let mut until = hard;
        let mut stopped = false;
        loop {
            let stop = async {
                if stopped || stopping.wait_for(|s| *s).await.is_err() {
                    std::future::pending::<()>().await;
                }
            };
            let ev = tokio::select! {
                ev = self.placed.events.recv() => ev,
                _ = stop => {
                    stopped = true;
                    until = hard.min(tokio::time::Instant::now() + STOP_DRAIN);
                    self.with(|job, live| { live.say(LinkFrame::Stop { job: job.to_string() }); });
                    continue;
                }
                _ = tokio::time::sleep_until(until) => {
                    log.short("its machine sent no end, so the log may stop short of what the job printed");
                    return couldnt(if stopped { "stopped".into() } else { "its machine didn't end it by its deadline".into() });
                }
            };
            let piece = match ev {
                Some(JobEvent::Piece(p)) => p,
                Some(JobEvent::Lost(why)) => {
                    log.short(&format!("{why}, so the log may stop short of what the job printed"));
                    return couldnt(why.to_string());
                }
                None => return couldnt("its machine went away".into()),
            };
            let (seq, bytes, last) = (piece.seq, piece.data.len(), piece.kind == PieceKind::Ended);
            match piece.kind {
                PieceKind::Output => out(&piece.data),
                PieceKind::Used => used = tokio::task::spawn_blocking(move || super::api::report_of(&piece.data)).await.ok().flatten(),
                PieceKind::Ended => {
                    self.ended = true;
                    self.took(seq, bytes);
                    let Ok(e) = serde_json::from_slice::<Ended>(&piece.data) else { return couldnt("its machine's word on its end can't be read".into()) };
                    super::short_of(e.short, log, "");
                    let end = if stopped { RunnerEnd::Stopped } else { super::end_of(e.end, log, "") };
                    // Never more than passed here, whatever it says.
                    let prepare = Duration::from_millis(e.prepare_ms).min(began.elapsed());
                    let run = Duration::from_millis(e.run_ms).min(began.elapsed() - prepare);
                    return HostedRun { used: used.filter(|_| end == RunnerEnd::Exited(0)), end, prepare, run };
                }
            }
            if !last {
                self.took(seq, bytes);
            }
        }
    }

    fn with(&self, f: impl FnOnce(&str, &mut Live)) {
        if let Some(live) = self.code.ci_hosted.pools.lock().get_mut(&self.repo.id).and_then(|p| p.machines.get_mut(&self.placed.machine)) {
            f(&self.job, live);
        }
    }

    /// The run has everything up to `seq`: its machine may let go of it.
    fn took(&self, seq: u64, bytes: usize) {
        self.with(|job, live| {
            if let Some(j) = live.jobs.get_mut(job) {
                (j.took, j.coming) = (seq, j.coming.saturating_sub(bytes));
            }
            live.say(LinkFrame::Took { job: job.to_string(), seq });
        });
    }
}
