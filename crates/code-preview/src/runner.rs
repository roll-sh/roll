//! Checks in containers (docs/code/ci.md). With Docker on this host every check runs in a
//! container of its own on the [`Pool`]: warm on the repo's blessed state when the tree is the
//! repo's own, cold otherwise. Elsewhere (Fargate) on the node's [`Isolation`]: a tree is copied
//! in, the check runs as `sh -c <run>` with resource limits and a timeout. Either way the tail of
//! its output becomes the check's summary, everything made for the run is removed, and a run
//! that never started says why and whose that is ([`code_control::RunOutcome::CouldntRun`]).

use crate::config::{CheckSpec, FILE, RollToml};
use crate::docker::{self, Tail};
use crate::isolation::{Couldnt, Isolation, Job, Kind, Watched};
use crate::pool::{self, Cold, End, Key, Pool, Size, Warmth};
use async_trait::async_trait;
use code_control::agents::sandbox::ResourceRates;
use code_control::ci::{RunLog, mask, mask_tail};
use code_control::ci_runners::hosted::{Asked, GB_PER_VCPU, HostedJob, Place};
use code_control::ci_runners::{Dispatched, RunnerEnd, RunnerRun};
use code_control::db::now;
use code_control::model::{Change, ChangeState, Check, CheckStatus, Preview, RepoRow};
use code_control::{About, Billing, Cause, JobEnd, PreviewKeys, Ran, Refused, RunOutcome, Runner, SecretEnv, Timings, Tree, Warmth as RanWarmth};
use parking_lot::Mutex;
use std::collections::HashSet;
use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

/// The check that reports a broken `roll.toml`.
pub const CONFIG_CHECK: &str = "roll.toml";
/// Summaries are stored up to 4000 characters; leave room for the status line.
const SUMMARY_BYTES: usize = 3500;

pub struct CheckRunner {
    isolation: Arc<dyn Isolation>,
    /// Docker on this host: every check on the pool. `None` where each run is a task of its own.
    pool: Option<Arc<Pool>>,
    /// Runs at once from this node without a pool.
    slots: Semaphore,
    secrets: Option<Arc<dyn SecretEnv>>,
    /// roll previews' keys, for checks that run on their change's preview (`preview = true`).
    preview_keys: Option<Arc<dyn PreviewKeys>>,
    /// What runs cost where they run (docs/code/ci-runs.md, "Metering"); none: nothing.
    rates: Option<RunnerRates>,
}

/// The variable a check on its change's preview gets the preview's address in (its first
/// service's; each web service's also in `ROLL_PREVIEW_URL_<NAME>`).
pub const PREVIEW_URL_ENV: &str = "ROLL_PREVIEW_URL";
/// The variable it gets its run's key in, to send as `x-roll-preview-bypass`: the repo's own
/// code only.
pub const PREVIEW_KEY_ENV: &str = "ROLL_PREVIEW_BYPASS";
/// How often a check waiting for its change's preview, or running on it, reads the change again.
const PREVIEW_POLL: Duration = Duration::from_secs(1);
/// What a run's key for its preview is good for past the check's timeout: preparing its
/// container ([`PREPARE_TIMEOUT`]) and a minute. It ends with the run whatever is left of it.
const PREVIEW_KEY_MARGIN: Duration = Duration::from_secs(PREPARE_TIMEOUT.as_secs() + 60);

/// A change's preview, up at the head a check runs for.
struct OnPreview {
    /// `pv_…`.
    id: String,
    /// roll's variables for it: [`PREVIEW_URL_ENV`] and each web service's.
    env: Vec<(String, String)>,
    /// How long the check waited for it.
    waited: Duration,
}

/// Where a change's preview stands for the change's head, as the change's own record says it
/// (roll previews reports it there: `code_control::model::PreviewEnvironment`).
enum Stands {
    Up { id: String, env: Vec<(String, String)> },
    /// It failed at this head.
    Failed,
    /// None is coming at this head: why.
    Never(String),
    /// Not yet: what it waits for.
    Waiting(String),
}

fn stands(c: &Change) -> Stands {
    let Some(e) = c.preview.as_ref().and_then(|p| p.environment.as_ref()) else {
        // Its project's own filters left it out at this head: no preview is coming.
        let left = c.preview_hold.as_ref().and_then(|h| h.left_out.values().find(|l| Preview::is_head(&l.head, &c.head)));
        return match left {
            Some(l) => Stands::Never(format!("its project's filters leave this change out of previews ({}): put [preview] in its title for one, or give the check paths", one_line(&l.why))),
            None => Stands::Waiting("the change has no preview (does a project with previews on have its repo, and do its rules take this change?)".into()),
        };
    };
    if !e.head.as_deref().is_some_and(|at| Preview::is_head(at, &c.head)) {
        return Stands::Waiting(format!("its preview isn't at this head yet ({})", e.state));
    }
    match e.state.as_str() {
        // A sleeping one is up: its first request wakes it.
        "ready" | "sleeping" => {
            let Some(first) = e.services.first() else {
                return Stands::Never("its preview has no service at this head (no [preview] in roll.toml, no roll apps service): there's nothing to test".into());
            };
            let mut env = vec![(PREVIEW_URL_ENV.to_string(), first.url.clone())];
            for s in &e.services {
                let name: String = s.name.chars().map(|ch| if ch.is_ascii_alphanumeric() { ch.to_ascii_uppercase() } else { '_' }).collect();
                env.push((format!("{PREVIEW_URL_ENV}_{name}"), s.url.clone()));
            }
            Stands::Up { id: e.id.clone(), env }
        }
        "failed" => Stands::Failed,
        "awaiting_approval" => Stands::Waiting("its preview waits for a writer to approve this head".into()),
        state => Stands::Waiting(format!("its preview is {state}")),
    }
}

/// The first line of what another product said, bounded, for a check's summary.
fn one_line(text: &str) -> String {
    text.lines().next().unwrap_or("").chars().take(300).collect()
}

/// The change as it is now, while `change`'s head is still the one a check runs for.
fn still(tree: &Tree<'_>, change: &Change) -> Option<Change> {
    tree.code.change_or_404(&change.id).ok().filter(|c| c.head == change.head && matches!(c.state, ChangeState::Open | ChangeState::Queued))
}

/// A run's key for its preview, ended when the run is ([`PreviewKeys::end`]): on every way out
/// of the run, a caller that gives up on it included.
struct PreviewKey {
    keys: Arc<dyn PreviewKeys>,
    key: String,
}

impl Drop for PreviewKey {
    fn drop(&mut self) {
        self.keys.end(&self.key);
    }
}

/// What a node's check runs cost their provider: an hour of a vCPU and of a GB of memory
/// (nano-dollars), and how the provider counts time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunnerRates {
    pub rates: ResourceRates,
    /// Fargate: each run is billed at the task size it rounds up to, by the second, a minute at
    /// least. Otherwise (the operator's own node) at the size it asks for, by the millisecond.
    pub fargate: bool,
}

impl RunnerRates {
    /// The node's rates: `ROLL_CODE_RUNNER_RATES` (`vcpu=USD,memory_gb=USD`, dollars an hour) when
    /// set; on Fargate, AWS's published ones for the region (`AWS_REGION`) when roll has them;
    /// otherwise none (an operator's own node costs what they say, and nothing until they do).
    pub fn from_lookup(isolation: &str, get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Option<RunnerRates>> {
        let fargate = isolation == "fargate";
        if let Some(r) = get("ROLL_CODE_RUNNER_RATES").filter(|v| !v.trim().is_empty()) {
            let rates = ResourceRates::parse(&r).map_err(|e| anyhow::anyhow!("ROLL_CODE_RUNNER_RATES: {e}"))?;
            return Ok(Some(RunnerRates { rates, fargate }));
        }
        if !fargate {
            return Ok(None);
        }
        let region = get("AWS_REGION").or_else(|| get("AWS_DEFAULT_REGION"));
        Ok(region.as_deref().and_then(crate::sandbox::fargate_rates).map(|rates| RunnerRates { rates, fargate }))
    }

    pub fn billing(&self, cpus: f64, memory_mb: u32) -> Billing {
        let round = |n: i128, d: i128| ((n + d / 2) / d) as i64;
        let (vcpu, gb) = (self.rates.vcpu as i128, self.rates.memory_gb as i128);
        let billed = roll_billing::ci::billed_millicpus(cpus, memory_mb.into());
        if self.fargate {
            let (cpu, mem) = crate::fargate::fargate_size(cpus, memory_mb);
            Billing { hourly_cost: round(vcpu * cpu as i128, 1024) + round(gb * mem as i128, 1024), step: Duration::from_secs(1), minimum: Duration::from_secs(60), millicpus: billed }
        } else {
            let millis = (cpus.max(0.0) * 1000.0).round() as i128;
            Billing { hourly_cost: round(vcpu * millis, 1000) + round(gb * memory_mb as i128, 1024), step: Duration::from_millis(1), minimum: Duration::ZERO, millicpus: billed }
        }
    }
}

impl CheckRunner {
    /// Every run a container (or task) of its own on `isolation`, `concurrency` at once.
    pub fn new(isolation: Arc<dyn Isolation>, concurrency: usize) -> CheckRunner {
        CheckRunner { isolation, pool: None, slots: Semaphore::new(concurrency.max(1)), secrets: None, preview_keys: None, rates: None }
    }

    /// Every run on `pool` (`isolation` only clears what an older process left).
    pub fn pooled(isolation: Arc<dyn Isolation>, pool: Arc<Pool>) -> CheckRunner {
        CheckRunner { isolation, pool: Some(pool), slots: Semaphore::new(1), secrets: None, preview_keys: None, rates: None }
    }

    /// roll secrets, for checks that name an environment (`secrets = "development"`).
    pub fn with_secrets(mut self, s: Arc<dyn SecretEnv>) -> CheckRunner {
        self.secrets = Some(s);
        self
    }

    /// roll previews' keys, for checks that run on their change's preview (`preview = true`).
    pub fn with_preview_keys(mut self, k: Arc<dyn PreviewKeys>) -> CheckRunner {
        self.preview_keys = Some(k);
        self
    }

    /// What runs cost their provider here.
    pub fn with_rates(mut self, rates: RunnerRates) -> CheckRunner {
        self.rates = Some(rates);
        self
    }

    pub fn pool(&self) -> Option<&Arc<Pool>> {
        self.pool.as_ref()
    }
}

pub fn queued(name: &str) -> Check {
    Check { name: name.into(), status: CheckStatus::Queued, source: "runner".into(), url: None, summary: None, started_at: None, finished_at: None, decision: None, diagnosis: None }
}

fn finished(name: &str, status: CheckStatus, summary: String, started: i64) -> Check {
    Check {
        name: name.into(),
        status,
        source: "runner".into(),
        url: None,
        summary: Some(summary),
        started_at: Some(started),
        finished_at: Some(now()),
        decision: None,
        diagnosis: None,
    }
}

/// Room for a run, held until it ends: on a machine of roll's, on the pool, or one of this node's
/// slots.
enum Room<'a> {
    Hosted(Box<Place>),
    Pool(#[allow(dead_code)] pool::Reservation),
    Slot(#[allow(dead_code)] tokio::sync::SemaphorePermit<'a>),
}

/// A check that couldn't run, its summary saying so plainly.
fn couldnt_run(name: &str, cause: Cause, about: Option<About>, why: String, started: i64) -> Ran {
    let line = match cause {
        Cause::Roll => format!("roll couldn't run this check: {why}"),
        Cause::Spec => format!("this check can't run: {why}"),
        Cause::Plan => why,
    };
    Ran::couldnt_run(finished(name, CheckStatus::Failure, line, started), cause, about)
}

/// How a pooled run got its workspace: warm or not, and what its summary says (`warm, 3 paths
/// written`).
fn how(w: Warmth) -> (bool, String) {
    match w {
        Warmth::Warm { files: 0 } => (true, "warm, nothing to write".into()),
        Warmth::Warm { files: 1 } => (true, "warm, 1 path written".into()),
        Warmth::Warm { files } => (true, format!("warm, {files} paths written")),
        Warmth::Cold(why) => (false, format!(
            "cold: {}",
            match why {
                Cold::Untrusted => "code from outside the repo",
                Cold::Fresh => "fresh = true",
                Cold::Fallback => "layered volumes don't work on this node",
                Cold::NoHead => "the repo has no default branch head yet",
                Cold::Ignores => "it changes a .gitignore",
                Cold::Deep => "the blessed state is being flattened",
            }
        )),
    }
}

#[async_trait]
impl Runner for CheckRunner {
    async fn plan(&self, _repo: &RepoRow, tree: &Tree<'_>) -> anyhow::Result<Vec<Check>> {
        Ok(match RollToml::load_at(tree).await? {
            Ok(None) => Vec::new(),
            Ok(Some(t)) => t.checks.keys().map(|n| queued(n)).collect(),
            Err(e) => vec![finished(CONFIG_CHECK, CheckStatus::Failure, e, now())],
        })
    }

    fn validate(&self, text: &str) -> Option<String> {
        RollToml::parse(text).err()
    }

    async fn remove_leftovers(&self) {
        self.isolation.remove_leftovers(Kind::Check).await;
        if let Some(p) = &self.pool {
            p.adopt().await;
        }
    }

    async fn drop_repo(&self, repo: &str) {
        if let Some(p) = &self.pool {
            p.drop_repo(repo).await;
        }
    }

    async fn run(&self, repo: &RepoRow, change: Option<&Change>, tree: &Tree<'_>, check: &Check, log: &RunLog) -> anyhow::Result<Ran> {
        let spec = match RollToml::load_at(tree).await {
            Ok(Ok(Some(t))) => t.checks.get(&check.name).cloned(),
            Ok(Ok(None)) => None,
            Ok(Err(e)) => return Ok(couldnt_run(&check.name, Cause::Spec, Some(About::Table), e, now())),
            Err(e) => return Ok(couldnt_run(&check.name, Cause::Roll, None, format!("reading {FILE}: {e:#}"), now())),
        };
        let Some(spec) = spec else {
            return Ok(finished(&check.name, CheckStatus::Skipped, format!("{FILE} no longer declares this check"), now()).into());
        };
        if !spec.preview {
            return self.run_spec(repo, change, tree, check, log, spec, None).await;
        }
        // A check on the change's preview (docs/previews.md, "Your own tests on the preview"):
        // nothing of it starts (no room, no secret, no key) until the preview is up at this head.
        let Some(change) = change else {
            return Ok(finished(&check.name, CheckStatus::Skipped, "it runs on a change's preview (preview = true), and this run isn't a change's".into(), now()).into());
        };
        let (started, size) = (now(), (spec.cpus, spec.memory_mb));
        let up = match self.await_preview(change, tree, &spec, &check.name).await {
            Ok(up) => up,
            Err(ran) => return Ok(*ran),
        };
        // A new head ends it: the preview it tests moves on with the change.
        let moved = async {
            while still(tree, change).is_some() {
                tokio::time::sleep(PREVIEW_POLL).await;
            }
        };
        tokio::select! {
            ran = self.run_spec(repo, Some(change), tree, check, log, spec, Some(up)) => ran,
            () = moved => {
                // Charged for the time its job had, as a run a person stops is.
                let timings = log.metered().map(|(billing, had)| Timings { queued: Duration::ZERO, sync: Duration::ZERO, run: had, first_output: None, cpus: size.0, memory_mb: size.1, billing: Some(billing) });
                let check = finished(&check.name, CheckStatus::Cancelled, "stopped: the change moved on while it ran on its preview".into(), started);
                Ok(Ran { check, timings, outcome: RunOutcome::Ran, warmth: None, end: None, runner: None, used: None })
            }
        }
    }
}

impl CheckRunner {
    /// Wait until `change`'s preview is up at the change's head, for the check's `timeout` at
    /// most. `Err`: the check's result without it (its preview failed, none is coming, it didn't
    /// come up in time, or the change moved on), saying which.
    async fn await_preview(&self, change: &Change, tree: &Tree<'_>, spec: &CheckSpec, name: &str) -> Result<OnPreview, Box<Ran>> {
        let (started, begun) = (now(), Instant::now());
        let failed = |why: String| Box::new(Ran::from(finished(name, CheckStatus::Failure, why, started)));
        loop {
            let Some(c) = still(tree, change) else {
                return Err(Box::new(finished(name, CheckStatus::Cancelled, "not run: the change moved on while it waited for its preview".into(), started).into()));
            };
            let waits = match stands(&c) {
                Stands::Up { id, env } => return Ok(OnPreview { id, env, waited: begun.elapsed() }),
                // Not why: a public repo's checks are everybody's to read, the preview's reason isn't.
                Stands::Failed => return Err(failed("not run: its preview failed at this head. People who can write to the repository see why on the change".into())),
                Stands::Never(why) => return Err(failed(format!("not run: it runs on the change's preview (preview = true), and {why}"))),
                Stands::Waiting(what) => what,
            };
            if begun.elapsed() >= spec.timeout {
                return Err(failed(format!("not run: its preview wasn't ready at this head within {} (timeout): {waits}", secs(spec.timeout))));
            }
            tokio::time::sleep(PREVIEW_POLL).await;
        }
    }

    /// Run `spec` in a container of its own; `on_preview`: on its change's preview, which is up.
    #[allow(clippy::too_many_arguments)]
    async fn run_spec(&self, repo: &RepoRow, change: Option<&Change>, tree: &Tree<'_>, check: &Check, log: &RunLog, spec: CheckSpec, on_preview: Option<OnPreview>) -> anyhow::Result<Ran> {
        let begun = Instant::now();
        // A trusted tree of a repo whose managers enabled a runner of the owner's goes to it
        // (docs/code/ci-runners.md): its values are read, and its log armed, there. Never a
        // check on a preview: its key is made for a job roll starts itself, and stays on roll's
        // runner.
        if tree.trusted && on_preview.is_none() {
            let env: Vec<(String, String)> = spec.env.iter().map(|(k, v)| (k.clone(), v.clone())).chain(roll_env(repo, check, change)).collect();
            let tail = Arc::new(Mutex::new(Tail::new(SUMMARY_BYTES).logging(log.clone())));
            let push = |b: &[u8]| tail.lock().push(b);
            let command = crate::config::build_then_run(spec.setup.as_deref(), &spec.run);
            let job = code_control::ci_runners::RunnerJob {
                repo,
                cs: tree.cs,
                check: &check.name,
                trusted: tree.trusted,
                environment: spec.secrets.as_deref(),
                image: &spec.image,
                command: &command,
                watch: Some(code_control::ci_runners::Watch { setup: spec.setup.clone(), run: spec.run.clone() }),
                env,
                cpus: spec.cpus,
                memory_mb: spec.memory_mb,
                timeout: spec.timeout,
            };
            match tree.code.ci_on_runner(job, log, &push, self.secrets.as_ref()).await {
                Dispatched::Here => {}
                Dispatched::Couldnt { cause, about, why, runner } => {
                    let mut r = couldnt_run(&check.name, cause, about, why, now());
                    r.runner = runner;
                    return Ok(r);
                }
                Dispatched::Ran(rr) => return Ok(on_runner(&check.name, &spec, *rr, &tail, begun)),
            }
        }
        // From here it's a machine of roll's: the owner's plan has to allow it.
        if (self.rates.is_some() || tree.code.config.ci_hosted.is_some())
            && let Some(no) = tree.code.ci_refused(&repo.owner_id)
        {
            return Ok(couldnt_run(&check.name, Cause::Plan, None, no.says().into(), now()));
        }
        // Room first, and on the pool the image: every refusal that needs no secret is decided
        // before one is read, and values are read only for a run about to start (a run waiting
        // for room holds none: a protected or unlinked environment, a rotated value, isn't missed).
        // The repo's own code goes to a machine of roll's kept for this repo, when this server has
        // them (docs/code/ci-hosted.md); without one to be had, here.
        let place = match tree.trusted && on_preview.is_none() {
            true => tree.code.ci_place(repo, spec.secrets.as_deref(), spec.cpus, spec.memory_mb, &tree.cs, &|why| log.waits(why)).await,
            false => Asked::Elsewhere,
        };
        let room = match (place, &self.pool) {
            (Asked::Placed(p), _) => Room::Hosted(p),
            (Asked::OverPlan(vcpus), _) => {
                let why = format!("it asks for more than the {vcpus} vCPUs ({} GB) your plan runs at once: ask for less in {FILE}, or move to a paid plan", vcpus * GB_PER_VCPU);
                return Ok(couldnt_run(&check.name, Cause::Plan, None, why, now()));
            }
            (Asked::Elsewhere, Some(pool)) => match pool.admit(Size::new(spec.cpus, spec.memory_mb), &spec.image).await {
                Ok(r) => Room::Pool(r),
                Err(c) => {
                    let mut r = couldnt_run(&check.name, c.cause, c.about, c.why, now());
                    r.timings = Some(Timings { queued: begun.elapsed(), sync: Duration::ZERO, run: Duration::ZERO, first_output: None, cpus: spec.cpus, memory_mb: spec.memory_mb, billing: None });
                    return Ok(r);
                }
            },
            (Asked::Elsewhere, None) => Room::Slot(self.slots.acquire().await?),
        };
        let queued = begun.elapsed();
        // An environment's secrets go under roll.toml's own env, which wins.
        let mut spec = spec;
        let mut masks: Vec<String> = vec![];
        // Which of its env are secrets: sealed on their way to a machine.
        let mut secret = HashSet::new();
        if let Some(environment) = &spec.secrets {
            let consumer = format!("check:{}#{}", repo.full_name(), check.name);
            let got = match &self.secrets {
                Some(s) => s.for_repo(&repo.full_name(), environment, &consumer).await,
                None => Err(anyhow::anyhow!("roll secrets isn't on this server")),
            };
            match got {
                Ok(values) => {
                    for (k, v) in values {
                        // Short values would mask ordinary words.
                        if v.len() >= 6 {
                            masks.push(v.clone());
                        }
                        if let std::collections::btree_map::Entry::Vacant(e) = spec.env.entry(k) {
                            secret.insert(e.key().clone());
                            e.insert(v);
                        }
                    }
                }
                Err(e) => {
                    // roll secrets refuses (missing, protected, not the repo's to read): the
                    // table's `secrets`. Anything else (not here, starting, erroring) is roll's.
                    let (cause, about) = match e.downcast_ref::<Refused>() {
                        Some(_) => (Cause::Spec, Some(About::Secrets)),
                        None => (Cause::Roll, None),
                    };
                    return Ok(couldnt_run(&check.name, cause, about, format!("couldn't get the secrets of {environment}: {e}"), now()));
                }
            }
        }
        let mut env = roll_env(repo, check, change);
        // Its preview's addresses and, for the repo's own code, a key for this one run, made
        // last: a run waiting for room holds none. Code from outside the repo (a fork's approved
        // head) never gets one: whoever wrote it could carry it out. roll previews refuses too.
        let mut preview_key = None;
        if let Some(p) = &on_preview {
            env.extend(p.env.iter().cloned());
            if tree.trusted
                && let Some(keys) = &self.preview_keys
            {
                match keys.mint(&p.id, spec.timeout + PREVIEW_KEY_MARGIN) {
                    Ok(Some(key)) => {
                        masks.push(key.clone());
                        env.push((PREVIEW_KEY_ENV.to_string(), key.clone()));
                        preview_key = Some(PreviewKey { keys: keys.clone(), key });
                    }
                    Ok(None) => {}
                    Err(e) => return Ok(couldnt_run(&check.name, Cause::Roll, None, format!("couldn't get a key for its preview: {e:#}"), now())),
                }
            }
        }
        // Values roll can't mask (too many, too long) mean the job doesn't run: never unmasked.
        if let Some(why) = code_control::ci::logs::too_many_to_mask(&masks) {
            return Ok(couldnt_run(&check.name, Cause::Spec, Some(About::Secrets), why, now()));
        }
        // The whole output goes to the run's log, masked there as the summary is here.
        log.mask(&masks);
        let billing = match &room {
            // roll's own machines: by the time and the size alone.
            Room::Hosted(_) => Some(Billing { hourly_cost: 0, step: Duration::from_millis(1), minimum: Duration::ZERO, millicpus: roll_billing::ci::billed_millicpus(spec.cpus, spec.memory_mb.into()) }),
            _ => self.rates.map(|r| r.billing(spec.cpus, spec.memory_mb)),
        };
        let started = now();
        let tail = Arc::new(Mutex::new(Tail::new(SUMMARY_BYTES).logging(log.clone())));
        // From here the job's time is its own: a run stopped part-way is charged for it.
        if let Some(b) = billing {
            log.meter(b);
        }
        let hosted = matches!(room, Room::Hosted(_));
        let (end, how, mut timings, used) = match (&self.pool, room) {
            (_, Room::Hosted(place)) => {
                let (secrets, plain): (Vec<_>, Vec<_>) = spec.env.iter().map(|(k, v)| (k.clone(), v.clone())).partition(|(k, _)| secret.contains(k));
                let job = HostedJob {
                    check: &check.name,
                    image: &spec.image,
                    command: &crate::config::build_then_run(spec.setup.as_deref(), &spec.run),
                    watch: Some(code_control::ci_runners::Watch { setup: spec.setup.clone(), run: spec.run.clone() }),
                    env: plain.into_iter().chain(env.iter().cloned()).collect(),
                    secrets,
                    timeout: spec.timeout,
                };
                let push = |b: &[u8]| tail.lock().push(b);
                let r = place.run(job, log, &push).await;
                let end = match r.end {
                    RunnerEnd::Exited(c) => End::Exited(c.into()),
                    RunnerEnd::TimedOut => End::TimedOut,
                    RunnerEnd::OutOfMemory => End::OutOfMemory,
                    RunnerEnd::Stopped => End::Stopped,
                    RunnerEnd::Couldnt { cause, about, why } => End::Couldnt(Couldnt { cause, about, why }),
                };
                (end, None, Timings { queued, sync: r.prepare, run: r.run, first_output: None, cpus: spec.cpus, memory_mb: spec.memory_mb, billing }, r.used)
            }
            (Some(pool), Room::Pool(room)) => {
                let key = Key { repo: repo.id.clone(), check: check.name.clone(), image: spec.image.clone(), secrets: spec.secrets.clone() };
                let job = pool::Job {
                    image: spec.image.clone(),
                    setup: spec.setup.clone(),
                    run: spec.run.clone(),
                    // A pass on a preview stands for nothing (its data is an input no file names),
                    // nor does one of code from outside the repo.
                    watch: pool.config().watch && tree.trusted && on_preview.is_none(),
                    env: spec.env.iter().map(|(k, v)| (k.clone(), v.clone())).chain(env.iter().cloned()).collect(),
                    size: Size::new(spec.cpus, spec.memory_mb),
                    timeout: spec.timeout,
                };
                let r = pool.run(&key, tree, &repo.default_branch, &job, spec.fresh, room, tail.clone()).await;
                let t = Timings { queued, sync: r.sync, run: r.run, first_output: None, cpus: spec.cpus, memory_mb: spec.memory_mb, billing };
                let how = r.warmth.map(how).map(|(warm, h)| match r.note {
                    Some(n) => (warm, format!("{h}; {n}")),
                    None => (warm, h),
                });
                (r.end, how, t, r.used)
            }
            (_, room) => {
                let _room = room;
                // The work tree is leased only while it's copied in.
                let watch = tree.trusted && on_preview.is_none();
                let out = run_job(&self.isolation, &spec, tree.checkout(), &env, None, true, watch, &tail).await;
                let end = match out.result {
                    Outcome::Exited(c) => End::Exited(c.into()),
                    Outcome::TimedOut => End::TimedOut,
                    Outcome::Stopped => End::Stopped,
                    Outcome::OutOfMemory => End::OutOfMemory,
                    Outcome::CouldntRun(c) => End::Couldnt(c),
                };
                (end, None, Timings { queued, sync: out.prepare, run: out.run, first_output: None, cpus: spec.cpus, memory_mb: spec.memory_mb, billing }, out.used)
            }
        };
        timings.first_output = tail.lock().first().map(|t| t.saturating_duration_since(begun));
        // Masked, then (a tail cut from a longer output can start inside a value) without the
        // end of a value at its start.
        let log = {
            let t = tail.lock();
            mask_tail(&t.text(), &masks, t.cut())
        };
        let with_log = |line: String| if log.is_empty() { line } else { format!("{line}\n\n{log}") };
        // What the check took: preparing its container and running it.
        let took = secs(timings.sync + timings.run);
        let warmth = hosted.then(|| RanWarmth { warm: true, why: "warm: on a machine kept for this repo".into() }).or_else(|| how.as_ref().map(|(warm, why)| RanWarmth { warm: *warm, why: why.clone() })).or_else(|| (self.pool.is_none()).then(|| RanWarmth { warm: false, why: "cold: every run on this node copies its tree".into() }));
        let (status, line, job_end) = match end {
            End::Exited(0) => (CheckStatus::Success, format!("passed in {took}"), JobEnd::Exited(0)),
            End::Exited(code) => (CheckStatus::Failure, format!("failed with exit code {code} after {took}"), JobEnd::Exited(code.clamp(i32::MIN as i64, i32::MAX as i64) as i32)),
            End::TimedOut => (CheckStatus::Failure, format!("timed out after {}", secs(spec.timeout)), JobEnd::TimedOut),
            End::OutOfMemory => (CheckStatus::Failure, format!("ran out of memory (memory = {} MiB) after {took}", spec.memory_mb), JobEnd::OutOfMemory),
            // A person stopped it: roll CI records the run as cancelled by them, not this.
            End::Stopped => {
                let check = finished(&check.name, CheckStatus::Cancelled, with_log(format!("stopped after {took}")), started);
                return Ok(Ran { check, timings: Some(timings), outcome: RunOutcome::Ran, warmth, end: None, runner: None, used: None });
            }
            End::Couldnt(c) => {
                let mut r = couldnt_run(&check.name, c.cause, c.about, mask(&c.why, &masks), started);
                r.check.summary = r.check.summary.map(with_log);
                r.timings = Some(timings);
                r.warmth = warmth;
                return Ok(r);
            }
        };
        let line = match how {
            Some((_, h)) => format!("{line}, {h}"),
            None => line,
        };
        let line = match &on_preview {
            Some(p) if preview_key.is_some() => format!("{line}, on its preview (ready after {})", secs(p.waited)),
            Some(_) => format!("{line}, on its preview without a key (code from outside the repo gets none)"),
            None => line,
        };
        Ok(Ran { check: finished(&check.name, status, with_log(line), started), timings: Some(timings), outcome: RunOutcome::Ran, warmth, end: Some(job_end), runner: None, used })
    }
}

/// roll's own variables for a check's job.
fn roll_env(repo: &RepoRow, check: &Check, change: Option<&Change>) -> Vec<(String, String)> {
    let mut env = vec![("CI".to_string(), "true".to_string()), ("ROLL_REPO".into(), repo.full_name()), ("ROLL_CHECK".into(), check.name.clone())];
    if let Some(c) = change {
        env.push(("ROLL_CHANGE".into(), c.id.clone()));
        env.push(("ROLL_CHANGESET".into(), c.head.clone()));
    }
    env
}

/// A check one of the owner's runners ran, as roll's own runs say it: its summary names the
/// runner, it's cold (the runner copies its tree), and it costs nothing (no rates).
fn on_runner(name: &str, spec: &CheckSpec, rr: RunnerRun, tail: &Arc<Mutex<Tail>>, begun: Instant) -> Ran {
    let first = tail.lock().first().map(|t| t.saturating_duration_since(begun));
    let timings = Timings { queued: rr.queued, sync: rr.prepare, run: rr.run, first_output: first, cpus: spec.cpus, memory_mb: spec.memory_mb, billing: None };
    let log = {
        let t = tail.lock();
        mask_tail(&t.text(), &rr.masks, t.cut())
    };
    let with_log = |line: String| if log.is_empty() { line } else { format!("{line}\n\n{log}") };
    let took = secs(rr.prepare + rr.run);
    let on = format!("on runner {}", rr.runner.name);
    let warmth = Some(RanWarmth { warm: false, why: format!("cold: {on}, which copies each job's tree") });
    let started = now();
    let (status, line, end) = match rr.end {
        RunnerEnd::Exited(0) => (CheckStatus::Success, format!("passed in {took}, {on}"), JobEnd::Exited(0)),
        RunnerEnd::Exited(code) => (CheckStatus::Failure, format!("failed with exit code {code} after {took}, {on}"), JobEnd::Exited(code)),
        RunnerEnd::TimedOut => (CheckStatus::Failure, format!("timed out after {}, {on}", secs(spec.timeout)), JobEnd::TimedOut),
        RunnerEnd::OutOfMemory => (CheckStatus::Failure, format!("ran out of memory (memory = {} MiB) after {took}, {on}", spec.memory_mb), JobEnd::OutOfMemory),
        // A person stopped it: roll CI records the run as cancelled by them, not this.
        RunnerEnd::Stopped => {
            let check = finished(name, CheckStatus::Cancelled, with_log(format!("stopped after {took}, {on}")), started);
            return Ran { check, timings: Some(timings), outcome: RunOutcome::Ran, warmth, end: None, runner: Some(rr.runner), used: None };
        }
        RunnerEnd::Couldnt { cause, about, why } => {
            let mut r = couldnt_run(name, cause, about, mask(&why, &rr.masks), started);
            r.check.summary = r.check.summary.map(with_log);
            r.timings = Some(timings);
            r.warmth = warmth;
            r.runner = Some(rr.runner);
            return r;
        }
    };
    Ran { check: finished(name, status, with_log(line), started), timings: Some(timings), outcome: RunOutcome::Ran, warmth, end: Some(end), runner: Some(rr.runner), used: rr.used }
}

fn secs(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 60 { format!("{}m{}s", s / 60, s % 60) } else { format!("{}.{}s", s, d.subsec_millis() / 100) }
}

pub enum Outcome {
    /// The job's process started and ended with this code.
    Exited(i32),
    TimedOut,
    /// A person stopped it (its run log's stop) while it ran.
    Stopped,
    /// Killed for its memory limit.
    OutOfMemory,
    /// It never started.
    CouldntRun(Couldnt),
}

pub struct RunOutput {
    pub result: Outcome,
    pub log: String,
    /// Preparing: the image, the container, the tree copied in.
    pub prepare: Duration,
    /// The job itself.
    pub run: Duration,
    /// From the start to the job's first output, when it printed any.
    pub first_output: Option<Duration>,
    /// What it used, when it was watched and exited 0.
    pub used: Option<ci_watch::Report>,
}

/// How long a stopped job's attach is read on for what it printed up to the stop.
const STOP_DRAIN: Duration = Duration::from_secs(5);

/// Longest preparing a check's container (pulling its image, copying the tree in) may take.
pub const PREPARE_TIMEOUT: Duration = Duration::from_secs(600);

/// [`run_check`] on `network` (its preview's own: on Docker a job without one is refused), made
/// as a preview's containers are ([`crate::docker::preview_hardening`]). Its whole output goes to
/// `watch` as it comes, when one is given.
pub async fn run_check_on<T: AsRef<Path>>(
    isolation: &Arc<dyn Isolation>,
    spec: &CheckSpec,
    tree: impl Future<Output = anyhow::Result<T>>,
    env: &[(String, String)],
    network: Option<crate::isolation::Network>,
    watch: Option<crate::docker::Watch>,
) -> RunOutput {
    let tail = Arc::new(Mutex::new(Tail::new(SUMMARY_BYTES).watching(watch)));
    run_job(isolation, spec, tree, env, network, false, false, &tail).await
}

/// Prepare the container from `tree` (a lease on a work tree, or a directory, held only while it's
/// copied in), run it attached, and always remove it. The check's timeout covers the run, not
/// preparing: a timeout that cut `docker create` (or `RunTask`) short could let the container
/// appear after it was removed, so it's removed again once it could have. `watch`: record what it
/// uses, where the isolation can.
#[allow(clippy::too_many_arguments)]
async fn run_job<T: AsRef<Path>>(
    isolation: &Arc<dyn Isolation>,
    spec: &CheckSpec,
    tree: impl Future<Output = anyhow::Result<T>>,
    env: &[(String, String)],
    network: Option<crate::isolation::Network>,
    hardened: bool,
    watch: bool,
    tail: &Arc<Mutex<Tail>>,
) -> RunOutput {
    let job = Job {
        kind: Kind::Check,
        name: format!("roll-check-{}", docker::random_suffix()),
        image: spec.image.clone(),
        run: crate::config::build_then_run(spec.setup.as_deref(), &spec.run),
        env: spec.env.iter().map(|(k, v)| (k.clone(), v.clone())).chain(env.iter().cloned()).collect(),
        memory_mb: spec.memory_mb,
        cpus: spec.cpus,
        port: None,
        change: None,
        deadline: PREPARE_TIMEOUT + spec.timeout + Duration::from_secs(60),
        cache: None,
        network,
        hardened,
        disk_bytes: None,
        keep: false,
        own_image: false,
        watch: watch.then(|| Watched { setup: spec.setup.clone(), run: spec.run.clone() }),
    };
    let name = job.name.clone();
    // A run whose caller gives up (a person cancels it, the queue's timeout) still has its
    // container removed.
    let mut gone = RemoveOnDrop { isolation: isolation.clone(), name: name.clone(), armed: true };
    let start = Instant::now();
    let prepare = async {
        let tree = tree.await?;
        isolation.prepare(&job, tree.as_ref()).await
    };
    let (result, prepared) = match tokio::time::timeout(PREPARE_TIMEOUT, prepare).await {
        Ok(Ok(())) => {
            let prepared = start.elapsed();
            let attach = isolation.attach(&name, tail.clone());
            tokio::pin!(attach);
            let mut stopping = tail.lock().stopping();
            let stopped = async {
                if let Some(rx) = stopping.as_mut()
                    && rx.wait_for(|s| *s).await.is_ok()
                {
                    return;
                }
                std::future::pending::<()>().await
            };
            let attached = tokio::select! {
                a = tokio::time::timeout(spec.timeout, &mut attach) => a.ok(),
                () = stopped => None,
            };
            let result = match attached {
                Some(Ok(137)) if isolation.oom_killed(&name).await => Outcome::OutOfMemory,
                Some(Ok(code)) => Outcome::Exited(code),
                Some(Err(e)) => Outcome::CouldntRun(Couldnt::of(e)),
                // Still running: stopped where the isolation can, and its attach read on for what
                // it printed up to then; else the attach is dropped and the log says it stops short.
                None => {
                    let read = isolation.stop(&name).await && tokio::time::timeout(STOP_DRAIN, &mut attach).await.is_ok();
                    if !read {
                        tail.lock().short("roll stopped the job and couldn't read what it printed after its output was last read");
                    }
                    if stopping.as_ref().is_some_and(|rx| *rx.borrow()) { Outcome::Stopped } else { Outcome::TimedOut }
                }
            };
            (result, prepared)
        }
        Ok(Err(e)) => (Outcome::CouldntRun(Couldnt::of(e)), start.elapsed()),
        Err(_) => (Outcome::CouldntRun(Couldnt::roll(format!("preparing its container took over {}", secs(PREPARE_TIMEOUT)))), start.elapsed()),
    };
    let ended = start.elapsed();
    let used = if watch && matches!(result, Outcome::Exited(0)) { isolation.used(&name).await } else { None };
    isolation.remove(&name).await;
    gone.armed = false;
    if matches!(result, Outcome::TimedOut | Outcome::CouldntRun(_)) {
        late_remove(isolation, name);
    }
    let tail = tail.lock();
    let first_output = tail.first().map(|t| t.saturating_duration_since(start));
    RunOutput { result, log: tail.text(), prepare: prepared, run: ended.saturating_sub(prepared), first_output, used }
}

struct RemoveOnDrop {
    isolation: Arc<dyn Isolation>,
    name: String,
    armed: bool,
}

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        let (isolation, name) = (self.isolation.clone(), std::mem::take(&mut self.name));
        rt.spawn(async move {
            isolation.remove(&name).await;
            tokio::time::sleep(Duration::from_secs(60)).await;
            isolation.remove(&name).await;
        });
    }
}

/// Remove a run again a minute later: a create (or `RunTask`) cut short may still finish.
fn late_remove(isolation: &Arc<dyn Isolation>, name: String) {
    let isolation = isolation.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(60)).await;
        isolation.remove(&name).await;
    });
}
