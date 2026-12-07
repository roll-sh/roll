//! roll CI on owners' own machines (docs/code/ci-runners.md; the design is docs/code/ci-agent.md,
//! phase P1): runners registered to an owner, enabled per repo by its managers, that pull the
//! repo's jobs over an outbound link and run each as a hardened container of their own Docker.
//!
//! A runner is untrusted by roll. What that means here:
//!
//! - **What it gets.** Only jobs of its owner's repos whose managers enabled it (a repo setting,
//!   never `roll.toml`), never a tree with code from outside the repo, and of the repo's secrets
//!   only the environments its enablement lists, read for one attempt about to start and sent
//!   in that attempt's `start`. Its token only opens the link and its jobs' calls; each attempt's
//!   tree needs that attempt's own grant (`rlg_…`), which dies with the attempt.
//! - **What it can claim.** A job's id is its key and its attempt the fencing token: a claim,
//!   every renewal and the end are each one `db.write` that compares the live attempt and its
//!   holder first, so a duplicate, late or foreign `ended` changes nothing and nothing is counted
//!   twice. A lease not renewed is lost: the run is roll's failure (`CouldntRun { Roll }`) and is
//!   retried as ci-decisions' rules say.
//! - **What it can make roll store.** Output only after the run's log is armed with the
//!   attempt's values (`RunLog::mask`), in numbered calls bounded in size, into the run's capped
//!   log. Output is data.
//! - **What its passes decide.** Its own runs' only: a pass carries its runner, reuse and the
//!   tested-tree rule read it only for a run that would go to that same runner, and disabling or
//!   revoking the runner voids them.
//!
//! The link is `link.rs`, the routes `api.rs`, device login `login.rs`, the tables `store.rs`.

pub mod api;
pub mod link;
pub mod login;
pub mod store;

use crate::ci::RunLog;
use crate::model::RepoRow;
use crate::{About, Cause, Code, Error, RanOn, SecretEnv};
use agent_proto::ci::{Ended, Start};
use code_store::ChangesetId;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use store::JobRow;
use tokio::sync::{mpsc, oneshot};
use tracing::warn;

pub use store::SCHEMA;

/// How long leases last and how long a job waits for a runner, and what one runner may make a
/// node do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunnerConfig {
    /// A lease not renewed for this long is lost (30 s).
    pub lease: Duration,
    /// With the repo's fallback on, how long a job waits for one of its runners to take it before
    /// it runs on roll's own runner (60 s).
    pub claim_wait: Duration,
    /// Without it, how long it waits before roll gives up on it as its own failure (an hour).
    pub wait: Duration,
    /// How long a claim waits for its attempt to start (the attempt's values read, its grant
    /// made): past it the claim is given up and another may claim the next attempt (30 s).
    pub start_wait: Duration,
    /// Trees packed for runners at once on a node (packing only: the permit lives as long as the
    /// pack, whatever the caller does). Past it a fetch is answered 503 and tried again.
    pub tree_builds: usize,
    /// Tree answers (a packed file, then its stream) held at once on a node, and by one owner's
    /// runners: each holds a file of up to 2 GiB until it's read or its deadline passes.
    pub tree_answers: usize,
    pub tree_answers_per_owner: usize,
    /// Trees one owner's runners may have packing at once on a node, under `tree_builds`: one
    /// owner's large trees never hold every pack.
    pub tree_builds_per_owner: usize,
    /// How long one tree answer may take, packing and streaming: past it the body ends and its
    /// file goes, however slowly it's read.
    pub tree_answer_deadline: Duration,
    /// One runner's job calls (claims, output, ends, trees) a second on a node, with a burst of
    /// ten times as many.
    pub calls_per_sec: u32,
    /// Its renewals a second, a budget of their own (a burst of four times as many): busy jobs'
    /// output never starves another job's lease.
    pub renews_per_sec: u32,
    /// The output one runner may send a node a second (bytes), with a burst of four times it.
    pub output_per_sec: u64,
}

impl Default for RunnerConfig {
    fn default() -> Self {
        RunnerConfig {
            lease: Duration::from_secs(30),
            claim_wait: Duration::from_secs(60),
            wait: Duration::from_secs(3600),
            start_wait: Duration::from_secs(30),
            tree_builds: 2,
            tree_answers: 4,
            tree_answers_per_owner: 2,
            tree_builds_per_owner: 1,
            tree_answer_deadline: Duration::from_secs(600),
            calls_per_sec: 20,
            renews_per_sec: 5,
            output_per_sec: 4 << 20,
        }
    }
}

/// The least time between two links of one runner opening on a node: a runner reconnecting in a
/// loop is answered 429 and waits.
pub const RECONNECT_EVERY: Duration = Duration::from_secs(2);

/// One runner's budget on this node: job calls and output bytes, refilled over time.
struct Budget {
    calls: f64,
    bytes: f64,
    renews: f64,
    at: std::time::Instant,
}

/// Tree answers held on this node: in all, and per owner.
#[derive(Default)]
pub(crate) struct Answers {
    total: usize,
    by_owner: HashMap<String, usize>,
    /// Packs running, per owner.
    packing: HashMap<String, usize>,
}

/// One owner's turn to pack a tree on this node, given back when the pack ends.
pub(crate) struct PackTurn {
    answers: Arc<Mutex<Answers>>,
    owner: String,
}

impl Drop for PackTurn {
    fn drop(&mut self) {
        let mut a = self.answers.lock();
        if let Some(n) = a.packing.get_mut(&self.owner) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                a.packing.remove(&self.owner);
            }
        }
    }
}

/// One tree answer's place ([`Runners::answer`]): given back when it's dropped (the answer read,
/// abandoned, or past its deadline).
pub(crate) struct AnswerSlot {
    answers: Arc<Mutex<Answers>>,
    owner: String,
}

impl Drop for AnswerSlot {
    fn drop(&mut self) {
        let mut a = self.answers.lock();
        a.total = a.total.saturating_sub(1);
        if let Some(n) = a.by_owner.get_mut(&self.owner) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                a.by_owner.remove(&self.owner);
            }
        }
    }
}

/// The most a job may take to prepare on its runner (the tree, the image), beyond its timeout.
const PREPARE: Duration = Duration::from_secs(600);
/// How long a stopped job's runner may take to send what it printed up to the stop, and its end
/// (within the run's own grace for a stop, `ci::STOP_GRACE`).
const STOP_DRAIN: Duration = Duration::from_secs(15);

/// What the link and the job calls hand a run waiting on this node.
pub(crate) enum Event {
    /// `seal_key`: the public key the claiming process sent with its claim (what this attempt's
    /// values are sealed to).
    Claimed { runner: store::RunnerRow, attempt: i64, seal_key: String, reply: oneshot::Sender<Result<Start, Error>> },
    Output { attempt: i64, seq: u64, data: bytes::Bytes, reply: oneshot::Sender<Result<(), Error>> },
    Renewed { attempt: i64 },
    Ended { attempt: i64, ended: Ended },
}

/// A link open on this node: its number, and how to close it (a close code).
type Link = (u64, tokio::sync::watch::Sender<Option<u16>>);

/// This node's runners state: runs waiting on their runners here, and the links open here.
#[derive(Default)]
pub struct Runners {
    waiters: Mutex<HashMap<String, mpsc::Sender<Event>>>,
    /// Open links: runner id → (the link's number, its stop).
    links: Mutex<HashMap<String, Link>>,
    next_link: std::sync::atomic::AtomicU64,
    /// A job started waiting here: links here look at once.
    wake: tokio::sync::Notify,
    /// Each runner's budget of job calls and output bytes here.
    budgets: Mutex<HashMap<String, Budget>>,
    /// When each runner's last link opened here.
    connects: Mutex<HashMap<String, std::time::Instant>>,
    /// Tree builds going on here ([`RunnerConfig::tree_builds`] at most).
    trees: std::sync::OnceLock<Arc<tokio::sync::Semaphore>>,
    /// Tree answers held here ([`RunnerConfig::tree_answers`], per owner too).
    answers: Arc<Mutex<Answers>>,
}

impl Runners {
    pub(crate) fn waiter(&self, job: &str) -> Option<mpsc::Sender<Event>> {
        self.waiters.lock().get(job).cloned()
    }

    /// Spend `calls` job calls and `bytes` of output of `runner`'s budget: how long to wait first
    /// when it doesn't have them (the call is refused, 429).
    pub(crate) fn spend(&self, cfg: &RunnerConfig, runner: &str, calls: f64, bytes: f64) -> Result<(), Duration> {
        self.spend_all(cfg, runner, calls, bytes, 0.0)
    }

    /// A renewal, from the runner's budget of renewals (never the calls' or output's).
    pub(crate) fn spend_renewal(&self, cfg: &RunnerConfig, runner: &str) -> Result<(), Duration> {
        self.spend_all(cfg, runner, 0.0, 0.0, 1.0)
    }

    fn spend_all(&self, cfg: &RunnerConfig, runner: &str, calls: f64, bytes: f64, renews: f64) -> Result<(), Duration> {
        let (rate, burst) = (f64::from(cfg.calls_per_sec.max(1)), f64::from(cfg.calls_per_sec.max(1)) * 10.0);
        let (brate, bburst) = (cfg.output_per_sec.max(1) as f64, cfg.output_per_sec.max(1) as f64 * 4.0);
        let (rrate, rburst) = (f64::from(cfg.renews_per_sec.max(1)), f64::from(cfg.renews_per_sec.max(1)) * 4.0);
        let mut all = self.budgets.lock();
        if all.len() > 100_000 {
            all.clear();
        }
        let now = std::time::Instant::now();
        let b = all.entry(runner.to_string()).or_insert(Budget { calls: burst, bytes: bburst, renews: rburst, at: now });
        let dt = now.saturating_duration_since(b.at).as_secs_f64();
        b.at = now;
        b.calls = (b.calls + dt * rate).min(burst);
        b.bytes = (b.bytes + dt * brate).min(bburst);
        b.renews = (b.renews + dt * rrate).min(rburst);
        if b.calls < calls || b.bytes < bytes || b.renews < renews {
            let wait = ((calls - b.calls).max(0.0) / rate).max((bytes - b.bytes).max(0.0) / brate).max((renews - b.renews).max(0.0) / rrate);
            return Err(Duration::from_secs_f64(wait.clamp(0.1, 60.0)));
        }
        b.calls -= calls;
        b.bytes -= bytes;
        b.renews -= renews;
        Ok(())
    }

    /// A place for one tree answer of `owner`'s, when the node and that owner have one free.
    pub(crate) fn answer(&self, cfg: &RunnerConfig, owner: &str) -> Option<AnswerSlot> {
        let mut a = self.answers.lock();
        let mine = a.by_owner.get(owner).copied().unwrap_or(0);
        if a.total >= cfg.tree_answers.max(1) || mine >= cfg.tree_answers_per_owner.max(1) {
            return None;
        }
        a.total += 1;
        *a.by_owner.entry(owner.to_string()).or_insert(0) += 1;
        Some(AnswerSlot { answers: self.answers.clone(), owner: owner.to_string() })
    }

    /// `owner`'s turn to pack a tree here, when it has one free. Asked for after its answer's
    /// place, so the map holds no more owners than there are places.
    pub(crate) fn pack(&self, cfg: &RunnerConfig, owner: &str) -> Option<PackTurn> {
        let mut a = self.answers.lock();
        if a.packing.get(owner).copied().unwrap_or(0) >= cfg.tree_builds_per_owner.max(1) {
            return None;
        }
        *a.packing.entry(owner.to_string()).or_insert(0) += 1;
        Some(PackTurn { answers: self.answers.clone(), owner: owner.to_string() })
    }

    /// Whether a link of `runner` may open here now ([`RECONNECT_EVERY`]).
    pub(crate) fn may_connect(&self, runner: &str) -> bool {
        let mut c = self.connects.lock();
        if c.len() > 100_000 {
            c.clear();
        }
        let now = std::time::Instant::now();
        match c.get(runner) {
            Some(at) if now.saturating_duration_since(*at) < RECONNECT_EVERY => false,
            _ => {
                c.insert(runner.to_string(), now);
                true
            }
        }
    }

    pub(crate) fn trees(&self, cfg: &RunnerConfig) -> Arc<tokio::sync::Semaphore> {
        self.trees.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(cfg.tree_builds.max(1)))).clone()
    }

    /// Close a runner's link here (revoked: 4401).
    pub(crate) fn kick(&self, runner: &str, code: u16) {
        if let Some((_, tx)) = self.links.lock().remove(runner) {
            let _ = tx.send(Some(code));
        }
    }
}

/// Where a check of a repo goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    /// roll's own runner: no runner is enabled, or the tree holds code from outside the repo.
    Roll,
    /// The repo's runners that may receive its environment.
    Runners { ids: Vec<String>, fallback: bool },
    /// Runners are enabled, but none may receive the check's environment (and the repo doesn't
    /// fall back).
    NoneMay { environment: String },
}

/// A check to run on one of its repo's runners.
pub struct RunnerJob<'a> {
    pub repo: &'a RepoRow,
    pub cs: ChangesetId,
    pub check: &'a str,
    pub trusted: bool,
    /// Its `secrets` environment.
    pub environment: Option<&'a str>,
    pub image: &'a str,
    pub command: &'a str,
    /// Its `roll.toml` env and roll's own variables (no secret values).
    pub env: Vec<(String, String)>,
    pub cpus: f64,
    pub memory_mb: u32,
    pub timeout: Duration,
}

/// How a job ended on its runner, as Docker told the runner.
#[derive(Clone, Debug, PartialEq)]
pub enum RunnerEnd {
    Exited(i32),
    TimedOut,
    OutOfMemory,
    /// A person stopped it: roll CI records the run as cancelled by them.
    Stopped,
    Couldnt { cause: Cause, about: Option<About>, why: String },
}

/// A job a runner ran (or tried to).
pub struct RunnerRun {
    pub runner: RanOn,
    pub end: RunnerEnd,
    /// Waiting for a runner to take it.
    pub queued: Duration,
    pub prepare: Duration,
    pub run: Duration,
    /// The values the run's log was armed with (for the summary's tail).
    pub masks: Vec<String>,
}

/// What [`Code::ci_on_runner`] did.
pub enum Dispatched {
    /// Run it on roll's own runner: no runner of the repo's takes it (or it falls back).
    Here,
    /// It can't run (no runner may receive its environment, its values refused, too many to
    /// mask), or roll gave it up (its lease lost, no runner took it): never started.
    Couldnt { cause: Cause, about: Option<About>, why: String, runner: Option<RanOn> },
    Ran(RunnerRun),
}

fn environment_of(spec: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(spec).ok()?.get("secrets")?.as_str().map(str::to_string)
}

impl Code {
    /// Revoke a runner, as `by` (a manager, or `roll` for a leaked token, `leaked` saying where it
    /// was found): its token stops at once, its link closes here (on other nodes at their next
    /// ping), its enablements go, its passes are void and the attempts it held are lost (each run
    /// ends as roll's failure and is retried), all in one write; then audited in each repo it was
    /// enabled for. False when it was revoked already.
    pub(crate) fn revoke_ci_runner(&self, r: &store::RunnerRow, by: &str, leaked: Option<&str>) -> crate::Result<bool> {
        let Some(repos) = store::revoke_runner(self.db.sql(), &r.owner_id, &r.id, by)? else { return Ok(false) };
        self.ci_runners.kick(&r.id, link::CLOSE_REVOKED);
        let mut what = serde_json::json!({ "runner": r.id, "name": r.name });
        if let Some(at) = leaked {
            what["leaked"] = serde_json::json!(at.chars().take(300).collect::<String>());
        }
        for repo in repos {
            self.db.audit(&repo, by, "ci_runner_revoked", &what)?;
        }
        Ok(true)
    }

    /// A runner token found where it shouldn't be (roll-access's leak scanning: roll code's
    /// landings, GitHub's secret scanning; rolld registers this with `Access::on_leaked`): the
    /// runner is revoked on sight, as a manager's revoke does it, with `why` (where it was found)
    /// in each repo's audit. What it was, or `None` when no live runner has it.
    pub fn revoke_leaked_runner(&self, token: &str, why: &str) -> Option<String> {
        let r = store::runner_by_token(self.db.sql(), &crate::hash_token(token)).ok()??;
        match self.revoke_ci_runner(&r, "roll", Some(why)) {
            Ok(true) => {}
            Ok(false) => return None,
            Err(e) => {
                warn!(runner = %r.id, error = %e, "revoking a leaked CI runner token");
                return None;
            }
        }
        let owner = crate::agents::store::owner_name(self.db.sql(), &r.owner_id).ok().flatten().unwrap_or_default();
        warn!(runner = %r.id, owner = %owner, "a leaked CI runner token was revoked");
        Some(format!("{owner}'s CI runner {} ({})", r.name, r.id))
    }

    /// Where a check of `repo_id` with secrets `environment` goes: a tree holding code from
    /// outside the repo always runs on roll's own runner.
    pub fn ci_runner_route(&self, repo_id: &str, environment: Option<&str>, trusted: bool) -> crate::Result<Route> {
        if !trusted {
            return Ok(Route::Roll);
        }
        let enabled = store::enabled(self.db.sql(), repo_id)?;
        if enabled.is_empty() {
            return Ok(Route::Roll);
        }
        let fallback = store::fallback(self.db.sql(), repo_id)?;
        let ids: Vec<String> = enabled.into_iter().filter(|e| environment.is_none_or(|env| e.environments.iter().any(|x| x == env))).map(|e| e.runner.id).collect();
        Ok(match (ids.is_empty(), environment) {
            (false, _) => Route::Runners { ids, fallback },
            // None of them may receive it: roll's own runner when the repo falls back.
            (true, Some(env)) if !fallback => Route::NoneMay { environment: env.to_string() },
            (true, _) => Route::Roll,
        })
    }

    /// The customer's runner whose passes may stand for a check decided here (its table `spec`,
    /// as JSON): the one runner a run of it would go to. With several the run could go to, none,
    /// or the repo's fallback on (the run may end up on roll's own runner, which a runner's pass
    /// can't stand for), only roll's own passes count. Errors count as none.
    pub(crate) fn ci_runner_scope(&self, repo_id: &str, spec: Option<&str>, trusted: bool) -> Option<String> {
        let env = spec.and_then(environment_of);
        match self.ci_runner_route(repo_id, env.as_deref(), trusted) {
            Ok(Route::Runners { ids, fallback: false }) if ids.len() == 1 => ids.into_iter().next(),
            _ => None,
        }
    }

    /// Whether any of `ids` has its link up somewhere (heard within the last minute).
    fn any_online(&self, owner_id: &str, ids: &[String]) -> bool {
        let now = code_sql::now_ms();
        store::runners(self.db.sql(), owner_id).map(|rs| rs.iter().any(|r| ids.contains(&r.id) && r.seen_until > now)).unwrap_or(false)
    }

    /// Run a check on one of its repo's runners, when it goes to one ([`Code::ci_runner_route`]).
    /// The run's log is armed here, with the values of the attempt that starts, before any output
    /// is taken; `out` hears the output as it comes (the summary's tail, which writes the log).
    /// Dropping the future gives the job up: its runner hears it at its next call.
    pub async fn ci_on_runner(&self, job: RunnerJob<'_>, log: &RunLog, out: &(dyn Fn(&[u8]) + Send + Sync), secrets: Option<&Arc<dyn SecretEnv>>) -> Dispatched {
        let route = match self.ci_runner_route(&job.repo.id, job.environment, job.trusted) {
            Ok(r) => r,
            Err(e) => return Dispatched::Couldnt { cause: Cause::Roll, about: None, why: format!("reading the repo's runners: {e}"), runner: None },
        };
        let (ids, fallback) = match route {
            Route::Roll => return Dispatched::Here,
            Route::NoneMay { environment } => {
                return Dispatched::Couldnt {
                    cause: Cause::Spec,
                    about: Some(About::Secrets),
                    why: format!("no runner enabled for {} may receive the secrets environment {environment} (its managers list the environments each runner may receive)", job.repo.full_name()),
                    runner: None,
                };
            }
            Route::Runners { ids, fallback } => (ids, fallback),
        };
        // With the fallback on, a check whose runners are all away runs on roll's own at once.
        if fallback && !self.any_online(&job.repo.owner_id, &ids) {
            return Dispatched::Here;
        }
        let cfg = self.config.ci_runners;
        let id = crate::new_id("cij");
        let row = JobRow {
            id: id.clone(),
            repo_id: job.repo.id.clone(),
            owner_id: job.repo.owner_id.clone(),
            run: log.number(),
            check: job.check.to_string(),
            changeset: crate::cs_id(&job.cs),
            environment: job.environment.map(str::to_string),
            runners: ids.clone(),
            image: job.image.to_string(),
            cpus: job.cpus,
            memory_mb: i64::from(job.memory_mb),
            attempt: 0,
            runner_id: None,
            lease_until: None,
            state: "waiting".into(),
            grant_hash: None,
            deadline: code_sql::now_ms() + (job.timeout + PREPARE + cfg.wait).as_millis() as i64,
            end: None,
        };
        let (tx, rx) = mpsc::channel(16);
        self.ci_runners.waiters.lock().insert(id.clone(), tx);
        let guard = Giveup { code: self, id: id.clone(), armed: true };
        // Written only if, in that same write, the repo is still its owner's and each runner still
        // enabled there (a transfer or a disable since the route was read is never offered).
        let mut row = row;
        match store::insert_job(self.db.sql(), &row) {
            Ok(Some(runners)) => row.runners = runners,
            Ok(None) => {
                let why = format!("{} moved to another owner, or its runners were disabled, while its job was queued", job.repo.full_name());
                return Dispatched::Couldnt { cause: Cause::Roll, about: None, why, runner: None };
            }
            Err(e) => return Dispatched::Couldnt { cause: Cause::Roll, about: None, why: format!("queueing it for a runner: {e}"), runner: None },
        }
        self.ci_runners.wake.notify_waiters();
        let r = self.ci_runner_job(&job, &row, rx, fallback, log, out, secrets).await;
        drop(guard);
        r
    }

    #[allow(clippy::too_many_arguments)]
    async fn ci_runner_job(
        &self,
        job: &RunnerJob<'_>,
        row: &JobRow,
        mut rx: mpsc::Receiver<Event>,
        fallback: bool,
        log: &RunLog,
        out: &(dyn Fn(&[u8]) + Send + Sync),
        secrets: Option<&Arc<dyn SecretEnv>>,
    ) -> Dispatched {
        let cfg = self.config.ci_runners;
        let begun = Instant::now();
        // Waiting for a runner to claim it: each claim is one attempt, fenced in the database.
        let (runner, attempt, masks) = loop {
            let ev = tokio::select! {
                ev = rx.recv() => ev,
                _ = tokio::time::sleep(Duration::from_secs(1)) => None,
            };
            match ev {
                Some(Event::Claimed { runner, attempt, seal_key, reply }) => match self.ci_runner_start(job, row, &runner, attempt, &seal_key, log, secrets).await {
                    Ok((start, masks)) => {
                        let _ = reply.send(Ok(start));
                        break (runner, attempt, masks);
                    }
                    Err(Startless::Declined(why)) => {
                        let _ = store::unclaim(self.db.sql(), &row.id, attempt, &runner.id);
                        let _ = reply.send(Err(Error::Conflict(why)));
                    }
                    // Its claim was given up while it started (too slow): another attempt may hold
                    // the job now, so nothing of that one is touched; the run waits on.
                    Err(Startless::Superseded) => {
                        let _ = reply.send(Err(Error::Conflict("this attempt was given up before it started".into())));
                    }
                    Err(Startless::Couldnt(cause, about, why)) => {
                        let held = store::give_up(self.db.sql(), &row.id, attempt, &runner.id).unwrap_or(true);
                        let _ = reply.send(Err(Error::Conflict("the job can't start".into())));
                        // Its attempt was given up while it started and isn't its own any more:
                        // another runner may hold the job, and ending the run here would cancel
                        // that one's attempt in this one's name. The run waits on; whoever holds
                        // it next meets the same failure as its own.
                        if !held {
                            continue;
                        }
                        return Dispatched::Couldnt { cause, about, why, runner: Some(RanOn { id: runner.id, name: runner.name }) };
                    }
                },
                // Output, renewals and ends before a start: nothing of this run is taken.
                Some(Event::Output { reply, .. }) => {
                    let _ = reply.send(Err(Error::Conflict("the job hasn't started".into())));
                }
                Some(_) => {}
                None => {
                    // Given up elsewhere (its repo moved or went, a node gave it up): nothing will
                    // claim it.
                    if !store::still_waiting(self.db.sql(), &row.id).unwrap_or(true) {
                        return Dispatched::Couldnt { cause: Cause::Roll, about: None, why: "its job for the repo's runners was given up before a runner took it".into(), runner: None };
                    }
                    let waited = begun.elapsed();
                    let away = fallback && (waited >= cfg.claim_wait || !self.any_online(&job.repo.owner_id, &row.runners));
                    if away && store::cancel_waiting(self.db.sql(), &row.id).unwrap_or(false) {
                        return Dispatched::Here;
                    }
                    if waited >= cfg.wait && store::cancel_waiting(self.db.sql(), &row.id).unwrap_or(false) {
                        let why = format!("no runner took it within {} minutes: is `roll ci runner up` running for {}?", cfg.wait.as_secs() / 60, job.repo.full_name());
                        return Dispatched::Couldnt { cause: Cause::Roll, about: None, why, runner: None };
                    }
                }
            }
        };
        let queued = begun.elapsed();
        let on = RanOn { id: runner.id.clone(), name: runner.name.clone() };
        // Running: output in order, renewals, its end; or its lease lapses.
        let mut lease_until = Instant::now() + cfg.lease;
        let mut hard = Instant::now() + job.timeout + PREPARE + cfg.lease;
        let mut seq = 0u64;
        let mut looked = Instant::now();
        // A person stopping the run (`RunLog::stop`): the runner stops the job and sends what it
        // printed up to then; how long that may take.
        let mut stopping = log.stopping();
        let mut drain_until: Option<Instant> = None;
        // Whatever ends the run before the runner's end: the log may lack what it hadn't sent.
        let gone_short = |why: &str| log.short(&format!("runner {} {why}, so the log may stop short of what the job printed", runner.name));
        loop {
            let draining = drain_until.is_some();
            let stop_now = async {
                if !draining && stopping.wait_for(|s| *s).await.is_ok() {
                    return true;
                }
                std::future::pending::<bool>().await
            };
            let wake = drain_until.unwrap_or(hard).min(lease_until).min(hard).min(looked + Duration::from_secs(2));
            let (ev, stopped) = tokio::select! {
                ev = rx.recv() => (ev, false),
                s = stop_now => (None, s),
                _ = tokio::time::sleep_until(wake.into()) => (None, false),
            };
            if stopped {
                // From now on its renewals and output answer "stop"; its output still counts.
                let _ = store::stop(self.db.sql(), &row.id, attempt);
                drain_until = Some(Instant::now() + STOP_DRAIN);
                continue;
            }
            match ev {
                Some(Event::Output { attempt: a, seq: n, data, reply }) => {
                    let r = if a != attempt {
                        Err(Error::Conflict("not this job's live attempt".into()))
                    } else if n <= seq {
                        // Sent again (a retry): taken once.
                        Ok(())
                    } else if n != seq + 1 {
                        Err(Error::Conflict(format!("output {n} came before {}", seq + 1)))
                    } else {
                        seq = n;
                        out(&data);
                        Ok(())
                    };
                    let _ = reply.send(r);
                }
                Some(Event::Renewed { attempt: a }) if a == attempt => lease_until = Instant::now() + cfg.lease,
                Some(Event::Ended { attempt: a, ended }) if a == attempt => {
                    let end = match ended.end {
                        agent_proto::ci::End::Exited { code } => RunnerEnd::Exited(code),
                        agent_proto::ci::End::TimedOut => RunnerEnd::TimedOut,
                        agent_proto::ci::End::OutOfMemory => RunnerEnd::OutOfMemory,
                        agent_proto::ci::End::Couldnt { whose, about, why } => {
                            let about = about.map(|a| match a {
                                agent_proto::ci::About::Image => About::Image,
                                agent_proto::ci::About::Size => About::Size,
                            });
                            let cause = match whose {
                                agent_proto::ci::Whose::Spec if about.is_some() => Cause::Spec,
                                _ => Cause::Roll,
                            };
                            // The runner's words are untrusted text: bounded, masked like output, short.
                            let why: String = why.chars().take(4096).collect();
                            let why: String = log.mask_text(&why).chars().take(500).collect();
                            RunnerEnd::Couldnt { cause, about: if cause == Cause::Spec { about } else { None }, why: format!("on runner {}: {why}", runner.name) }
                        }
                    };
                    if let Some(short) = ended.short {
                        let short: String = short.chars().take(4096).collect();
                        let short: String = log.mask_text(&short).chars().take(300).collect();
                        log.short(&format!("on runner {}: {short}", runner.name));
                    }
                    let end = if drain_until.is_some() { RunnerEnd::Stopped } else { end };
                    return Dispatched::Ran(RunnerRun {
                        runner: on,
                        end,
                        queued,
                        prepare: Duration::from_millis(ended.prepare_ms.min(u64::MAX >> 1)),
                        run: Duration::from_millis(ended.run_ms.min(u64::MAX >> 1)),
                        masks,
                    });
                }
                Some(Event::Claimed { reply, .. }) => {
                    let _ = reply.send(Err(Error::Conflict("it isn't waiting for that attempt".into())));
                }
                Some(_) => {}
                None => {
                    let now = Instant::now();
                    if drain_until.is_some_and(|d| now >= d) {
                        gone_short(&format!("didn't send its end within {} s of the stop", STOP_DRAIN.as_secs()));
                        let _ = store::cancel(self.db.sql(), &row.id);
                        return Dispatched::Couldnt { cause: Cause::Roll, about: None, why: "stopped".into(), runner: Some(on) };
                    }
                    if now >= lease_until.min(hard) {
                        if store::lose(self.db.sql(), &row.id, attempt, code_sql::now_ms(), cfg.lease.as_millis() as i64).unwrap_or(false) {
                            let why = if now >= hard {
                                format!("runner {} didn't end it by its deadline (its timeout and preparing, and a lease)", runner.name)
                            } else {
                                format!("runner {} went away while it ran (its lease of {} s wasn't renewed)", runner.name, cfg.lease.as_secs())
                            };
                            gone_short("gave no end");
                            return Dispatched::Couldnt { cause: Cause::Roll, about: None, why, runner: Some(on) };
                        }
                        // The database says it's live (a renewal whose notice didn't reach this
                        // run, or a database that didn't answer): look again in a second.
                        lease_until = now + Duration::from_secs(1);
                        hard = hard.max(lease_until);
                    }
                    if now >= looked + Duration::from_secs(2) {
                        looked = now;
                        // Revoked or disabled meanwhile (on any node): its attempt is lost.
                        if let Ok(Some(j)) = store::job(self.db.sql(), &row.id)
                            && (j.state == "lost" || j.attempt != attempt)
                        {
                            let why = format!("runner {} was disabled or revoked while it ran", runner.name);
                            gone_short("was disabled or revoked before its end");
                            return Dispatched::Couldnt { cause: Cause::Roll, about: None, why, runner: Some(on) };
                        }
                    }
                }
            }
        }
    }

    /// A claimed attempt starts: the runner may still receive the check's environment, its values
    /// are read (for this attempt only), the log is armed with them, and the attempt gets its
    /// grant.
    #[allow(clippy::too_many_arguments)]
    async fn ci_runner_start(&self, job: &RunnerJob<'_>, row: &JobRow, runner: &store::RunnerRow, attempt: i64, seal_key: &str, log: &RunLog, secrets: Option<&Arc<dyn SecretEnv>>) -> Result<(Start, Vec<String>), Startless> {
        let enabled = store::enabled(self.db.sql(), &row.repo_id).map_err(|e| Startless::Couldnt(Cause::Roll, None, format!("reading the repo's runners: {e}")))?;
        let Some(e) = enabled.iter().find(|e| e.runner.id == runner.id) else { return Err(Startless::Declined("the runner isn't enabled for the repo any more".into())) };
        let env = job.env.clone();
        let mut values: Vec<(String, String)> = Vec::new();
        let mut masks = Vec::new();
        if let Some(environment) = job.environment {
            if !e.environments.iter().any(|x| x == environment) {
                return Err(Startless::Declined(format!("the runner may not receive {environment}")));
            }
            let consumer = format!("check:{}#{}@runner:{}", job.repo.full_name(), job.check, runner.id);
            let got = match secrets {
                Some(s) => s.for_repo(&job.repo.full_name(), environment, &consumer).await,
                None => Err(anyhow::anyhow!("roll secrets isn't on this server")),
            };
            match got {
                Ok(read) => {
                    for (k, v) in read {
                        // Short values would mask ordinary words.
                        if v.len() >= 6 {
                            masks.push(v.clone());
                        }
                        // roll.toml's own env wins, as on roll's runner.
                        if !env.iter().any(|(n, _)| *n == k) {
                            values.push((k, v));
                        }
                    }
                }
                Err(err) => {
                    let (cause, about) = match err.downcast_ref::<crate::Refused>() {
                        Some(_) => (Cause::Spec, Some(About::Secrets)),
                        None => (Cause::Roll, None),
                    };
                    return Err(Startless::Couldnt(cause, about, format!("couldn't get the secrets of {environment}: {err}")));
                }
            }
        }
        if let Some(why) = crate::ci::logs::too_many_to_mask(&masks) {
            return Err(Startless::Couldnt(Cause::Spec, Some(About::Secrets), why));
        }
        // The values go sealed to the key the claiming process sent with this claim: a proxy or a
        // log of this answer holds nothing, and only that process opens them.
        let sealed_env = if values.is_empty() {
            None
        } else {
            let plain = zeroize::Zeroizing::new(serde_json::to_string(&values).unwrap_or_default());
            match agent_proto::seal::seal_with(seal_key, &Start::seal_context(&row.id, attempt as u32), &plain) {
                Ok(s) => Some(s),
                Err(e) => return Err(Startless::Declined(format!("the claim's seal key: {e}"))),
            }
        };
        drop(values);
        let grant = format!("rlg_{}", crate::chatops::random_hex(24));
        let lease = self.config.ci_runners.lease;
        let until = code_sql::now_ms() + lease.as_millis() as i64;
        let deadline = code_sql::now_ms() + (job.timeout + PREPARE).as_millis() as i64;
        match store::start(self.db.sql(), &row.id, attempt, &runner.id, &crate::hash_token(&grant), until, deadline) {
            Ok(true) => {}
            // Fenced: this attempt isn't the job's claimed one any more.
            Ok(false) => return Err(Startless::Superseded),
            Err(e) => return Err(Startless::Couldnt(Cause::Roll, None, format!("starting its attempt: {e}"))),
        }
        // Armed once its attempt started, before the runner can send anything: output taken from
        // here on is masked (and a superseded start never armed it).
        log.mask(&masks);
        let start = Start {
            job: row.id.clone(),
            attempt: attempt as u32,
            repo: job.repo.full_name(),
            check: job.check.to_string(),
            lease_ms: lease.as_millis() as u64,
            grant,
            image: job.image.to_string(),
            run: job.command.to_string(),
            env,
            sealed_env,
            cpus: job.cpus,
            memory_mb: job.memory_mb,
            timeout_ms: job.timeout.as_millis() as u64,
        };
        Ok((start, masks))
    }
}

/// Why a claimed attempt didn't start.
enum Startless {
    /// Not for this runner after all: the job waits for another claim.
    Declined(String),
    /// Its claim was given up while it started: another attempt may hold the job now.
    Superseded,
    /// The run can't happen.
    Couldnt(Cause, Option<About>, String),
}

/// A run's job given up when its run stops waiting (it ended, or was dropped).
struct Giveup<'a> {
    code: &'a Code,
    id: String,
    armed: bool,
}

impl Drop for Giveup<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.code.ci_runners.waiters.lock().remove(&self.id);
        if let Err(e) = store::cancel(self.code.db.sql(), &self.id) {
            warn!(job = %self.id, error = %e, "giving up a runner's job");
        }
    }
}
