//! Checks, on whichever [`Isolation`] the node uses (docs/code/ci.md). With Docker, a check
//! runs in a warm runner of the repo's ([`crate::pool`]): a slot's tree is synced to the
//! changeset by what changed, the check starts inside the running container, and the slot goes
//! back. A head from outside the repo, a check with `fresh = true`, a lost job's second try and
//! every check on Fargate get a container (or task) of their own instead: the tree is copied in,
//! the check runs as `sh -c <run>` with resource limits and a timeout, and everything made for
//! it is removed. Either way the tail of its output becomes the check's summary.

use crate::config::{CheckSpec, FILE, RollToml};
use crate::docker::{self, Tail};
use crate::isolation::{CACHE_ENV, Isolation, Job, Kind};
use crate::pool::{Ended, Key, Pool, PoolJob, Size, SyncKind, Synced, Warmth};
use async_trait::async_trait;
use code_control::db::now;
use code_control::model::{Change, Check, CheckStatus, RepoRow};
use code_control::{About, Cause, Ran, RunOutcome, Runner, SecretEnv, Timings, Tree};
use parking_lot::Mutex;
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
    /// Warm runners, on Docker; `None` where every run is a task of its own (Fargate).
    pool: Option<Arc<Pool>>,
    /// Runs at once from this node without a pool.
    slots: Semaphore,
    secrets: Option<Arc<dyn SecretEnv>>,
}

impl CheckRunner {
    /// Every run a container (or task) of its own, `concurrency` at once from this node.
    pub fn new(isolation: Arc<dyn Isolation>, concurrency: usize) -> CheckRunner {
        CheckRunner { isolation, pool: None, slots: Semaphore::new(concurrency.max(1)), secrets: None }
    }

    /// Checks in `pool`'s warm runners; containers of their own on `isolation` for those that
    /// never share one. Both count against the pool's node bound.
    pub fn pooled(isolation: Arc<dyn Isolation>, pool: Arc<Pool>) -> CheckRunner {
        CheckRunner { isolation, pool: Some(pool), slots: Semaphore::new(1), secrets: None }
    }

    /// roll secrets, for checks that name an environment (`secrets = "development"`).
    pub fn with_secrets(mut self, s: Arc<dyn SecretEnv>) -> CheckRunner {
        self.secrets = Some(s);
        self
    }

    pub fn pool(&self) -> Option<&Arc<Pool>> {
        self.pool.as_ref()
    }

    /// A container of its own for one run, within the node's bound.
    async fn alone(&self, spec: &CheckSpec, tree: &Tree<'_>, env: &[(String, String)], tail: &Arc<Mutex<Tail>>) -> Alone {
        let begun = Instant::now();
        let _room = match &self.pool {
            Some(p) => match p.reserve(Size::new(spec.cpus, spec.memory_mb)).await {
                Ok(r) => Room::Reserved(r),
                Err(e) => return Alone { outcome: Outcome::Error(format!("{e:#}")), queued: begun.elapsed(), prepare: Duration::ZERO, run: Duration::ZERO },
            },
            None => match self.slots.acquire().await {
                Ok(p) => Room::Slot(p),
                Err(e) => return Alone { outcome: Outcome::Error(e.to_string()), queued: begun.elapsed(), prepare: Duration::ZERO, run: Duration::ZERO },
            },
        };
        let queued = begun.elapsed();
        let job = check_job(spec, env, None, true);
        // The work tree is leased only while it's copied in.
        let prepare = async {
            let co = tree.checkout().await?;
            self.isolation.prepare(&job, co.path()).await
        };
        let (outcome, prepare, run) = run_job(&self.isolation, &job, spec.timeout, tail, prepare).await;
        Alone { outcome, queued, prepare, run }
    }
}

/// Room on the node for a container of its own, held while it runs.
enum Room<'a> {
    Reserved(#[allow(dead_code)] crate::pool::Reservation),
    Slot(#[allow(dead_code)] tokio::sync::SemaphorePermit<'a>),
}

struct Alone {
    outcome: Outcome,
    queued: Duration,
    prepare: Duration,
    run: Duration,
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

/// How a pooled run got its runner and its tree, for its summary: `warm, 3 files synced`.
fn how(warmth: Warmth, synced: Synced) -> String {
    let w = match warmth {
        Warmth::Warm => "warm",
        Warmth::Woken => "woke its runner",
        Warmth::Cold => "new runner",
    };
    let n = synced.files;
    let files = if n == 1 { "1 file".to_string() } else { format!("{n} files") };
    let s = match synced.kind {
        SyncKind::Delta if n == 0 => "nothing to sync".to_string(),
        SyncKind::Delta => format!("{files} synced"),
        SyncKind::Full => format!("{files} synced in full"),
        SyncKind::Fresh => format!("{files} copied"),
    };
    format!("{w}, {s}")
}

#[async_trait]
impl Runner for CheckRunner {
    async fn plan(&self, _repo: &RepoRow, tree: &Tree<'_>) -> anyhow::Result<Vec<Check>> {
        Ok(match RollToml::load_at(tree).await {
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

    async fn run(&self, repo: &RepoRow, change: Option<&Change>, tree: &Tree<'_>, check: &Check) -> anyhow::Result<Ran> {
        let spec = match RollToml::load_at(tree).await {
            Ok(Some(t)) => t.checks.get(&check.name).cloned(),
            Ok(None) => None,
            // The tree's own roll.toml.
            Err(e) => return Ok(Ran::couldnt_run(finished(&check.name, CheckStatus::Failure, e, now()), Cause::Spec, Some(About::Table))),
        };
        let Some(spec) = spec else {
            return Ok(finished(&check.name, CheckStatus::Skipped, format!("{FILE} no longer declares this check"), now()).into());
        };
        // An environment's secrets go under roll.toml's own env, which wins.
        let mut spec = spec;
        let mut masks: Vec<String> = vec![];
        if let Some(environment) = &spec.secrets {
            let consumer = format!("check:{}#{}", repo.full_name(), check.name);
            let got = match &self.secrets {
                Some(s) => s.for_repo(&repo.full_name(), environment, &consumer).await.map_err(|e| (e, None)),
                None => Err((anyhow::anyhow!("roll secrets isn't on this server"), Some(Cause::Roll))),
            };
            match got {
                Ok(values) => {
                    for (k, v) in values {
                        // Short values would mask ordinary words.
                        if v.len() >= 6 {
                            masks.push(v.clone());
                        }
                        spec.env.entry(k).or_insert(v);
                    }
                }
                Err((e, cause)) => {
                    // roll secrets not there yet is roll's; anything else about the environment
                    // the tree named (missing, protected, not the repo's to read) is the tree's.
                    let cause = cause.unwrap_or(if format!("{e:#}").contains("is starting") { Cause::Roll } else { Cause::Spec });
                    let about = (cause == Cause::Spec).then_some(About::Secrets);
                    return Ok(Ran::couldnt_run(finished(&check.name, CheckStatus::Failure, format!("couldn't get the secrets of {environment}: {e}"), now()), cause, about));
                }
            }
        }
        let mut env = vec![
            ("CI".to_string(), "true".to_string()),
            ("ROLL_REPO".into(), repo.full_name()),
            ("ROLL_CHECK".into(), check.name.clone()),
        ];
        if let Some(c) = change {
            env.push(("ROLL_CHANGE".into(), c.id.clone()));
            env.push(("ROLL_CHANGESET".into(), c.head.clone()));
        }
        let started = now();
        let begun = Instant::now();
        let tail = Arc::new(Mutex::new(Tail::new(SUMMARY_BYTES)));
        // A tree holding code from outside the repo (a fork's change, a queue batch or bisect
        // holding one) never shares a runner, a cache or a tree with anything: the caller says
        // so on the tree, wherever it's tested.
        let pooled = self.pool.as_ref().filter(|_| !spec.fresh && tree.trusted);
        let (outcome, how, mut timings) = match pooled {
            Some(pool) => {
                let key = Key { repo: repo.id.clone(), stage: tree.stage, image: spec.image.clone(), secrets: spec.secrets.clone() };
                // The cache's variables first: the check's own env wins.
                let job_env: Vec<(String, String)> =
                    CACHE_ENV.iter().map(|(k, v)| (k.to_string(), v.to_string())).chain(spec.env.iter().map(|(k, v)| (k.clone(), v.clone()))).chain(env.iter().cloned()).collect();
                let job = PoolJob { check: check.name.clone(), run: spec.run.clone(), env: job_env, size: Size::new(spec.cpus, spec.memory_mb), timeout: spec.timeout };
                let r = pool.run(&key, tree, &job, tail.clone()).await;
                let timings = Timings { queued: r.queued, sync: r.sync, run: r.run, cpus: spec.cpus, memory_mb: spec.memory_mb, first_output: None };
                match r.ended {
                    // Its runner ran out of memory or went away: not a result. Once more, alone,
                    // where what happens is its own doing.
                    Ended::Lost(why) => {
                        *tail.lock() = Tail::new(SUMMARY_BYTES);
                        let a = self.alone(&spec, tree, &env, &tail).await;
                        let t = Timings { queued: timings.queued + a.queued, sync: timings.sync + a.prepare, run: timings.run + a.run, ..timings };
                        (a.outcome, Some(format!("{why}; ran again in a container of its own")), t)
                    }
                    ended => {
                        let outcome = match ended {
                            Ended::Exited(c) => Outcome::Exited(c),
                            Ended::TimedOut => Outcome::TimedOut,
                            Ended::Error(e) | Ended::Lost(e) => Outcome::Error(e),
                        };
                        let how = r.warmth.zip(r.synced).map(|(w, s)| how(w, s));
                        (outcome, how, timings)
                    }
                }
            }
            None => {
                let a = self.alone(&spec, tree, &env, &tail).await;
                (a.outcome, None, Timings { queued: a.queued, sync: a.prepare, run: a.run, cpus: spec.cpus, memory_mb: spec.memory_mb, first_output: None })
            }
        };
        timings.first_output = tail.lock().first().map(|t| t.saturating_duration_since(begun));
        let ran = secs(timings.run);
        // Couldn't run it (a lost check that couldn't run alone either ends here too).
        let ran_at_all = match &outcome {
            Outcome::Error(e) => {
                let (cause, about) = cause(e);
                RunOutcome::CouldntRun { cause, about }
            }
            _ => RunOutcome::Ran,
        };
        let (status, mut line) = match outcome {
            Outcome::Exited(0) => (CheckStatus::Success, format!("passed in {ran}")),
            Outcome::Exited(code) => (CheckStatus::Failure, format!("failed with exit code {code} after {ran}")),
            Outcome::TimedOut => (CheckStatus::Failure, format!("timed out after {}", secs(spec.timeout))),
            Outcome::OutOfMemory => (CheckStatus::Failure, format!("ran out of memory (memory = {} MiB) after {ran}", spec.memory_mb)),
            Outcome::Error(e) => (CheckStatus::Failure, format!("couldn't run: {e}")),
        };
        if let Some(how) = how {
            line = format!("{line}, {how}");
        }
        let log = mask(&tail.lock().text(), &masks);
        let summary = if log.is_empty() { line } else { format!("{line}\n\n{log}") };
        Ok(Ran { check: finished(&check.name, status, summary, started), timings: Some(timings), outcome: ran_at_all })
    }
}

/// Whose a "couldn't run" is, from what Docker (or the pool) said: an image the registry says
/// doesn't exist or denies, or a size nothing here can hold, is the tree's `roll.toml`'s; anything
/// else (the daemon, the network, a registry erroring, I/O, roll's own timeouts) is roll's.
pub fn cause(error: &str) -> (Cause, Option<About>) {
    const IMAGE: [&str; 6] = ["pull access denied", "manifest unknown", "repository does not exist", "not found: manifest", "unauthorized", "denied: requested access"];
    if IMAGE.iter().any(|s| error.contains(s)) {
        (Cause::Spec, Some(About::Image))
    } else if error.contains("asks for more than this node runs at once") {
        (Cause::Spec, Some(About::Size))
    } else {
        (Cause::Roll, None)
    }
}

/// `log` with every secret value replaced by `***`: a check's output is stored as its summary.
/// Longest first, so a value inside another is still masked whole.
pub fn mask(log: &str, values: &[String]) -> String {
    let mut values: Vec<&String> = values.iter().collect();
    values.sort_by_key(|v| std::cmp::Reverse(v.len()));
    let mut out = log.to_string();
    for v in values {
        for line in v.lines().filter(|l| l.trim().len() >= 6) {
            out = out.replace(line, "***");
        }
    }
    out
}

fn secs(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 60 { format!("{}m{}s", s / 60, s % 60) } else { format!("{}.{}s", s, d.subsec_millis() / 100) }
}

pub enum Outcome {
    Exited(i32),
    TimedOut,
    /// Killed for its memory limit (a container of its own).
    OutOfMemory,
    Error(String),
}

pub struct RunOutput {
    pub result: Outcome,
    pub log: String,
    pub elapsed: Duration,
}

/// Longest preparing a check's container (pulling its image, copying the tree in) may take.
pub const PREPARE_TIMEOUT: Duration = Duration::from_secs(600);

/// A single-use container for a check.
fn check_job(spec: &CheckSpec, env: &[(String, String)], network: Option<crate::isolation::Network>, hardened: bool) -> Job {
    Job {
        kind: Kind::Check,
        name: format!("roll-check-{}", docker::random_suffix()),
        image: spec.image.clone(),
        run: spec.run.clone(),
        env: spec.env.iter().map(|(k, v)| (k.clone(), v.clone())).chain(env.iter().cloned()).collect(),
        memory_mb: spec.memory_mb,
        cpus: spec.cpus,
        port: None,
        change: None,
        deadline: PREPARE_TIMEOUT + spec.timeout + Duration::from_secs(60),
        cache: None,
        network,
        hardened,
    }
}

/// Run `spec` in a container of its own made from `dir` (on `network`, a preview's own with no
/// route out, when one is given), and always remove it. roll previews' seeds: run with the flags
/// they always had (hardening them is roll previews' call).
pub async fn run_check_on(isolation: &Arc<dyn Isolation>, spec: &CheckSpec, dir: &Path, env: &[(String, String)], network: Option<crate::isolation::Network>) -> RunOutput {
    let job = check_job(spec, env, network, false);
    let tail = Arc::new(Mutex::new(Tail::new(SUMMARY_BYTES)));
    let start = Instant::now();
    let (result, _, _) = run_job(isolation, &job, spec.timeout, &tail, isolation.prepare(&job, dir)).await;
    let log = tail.lock().text();
    RunOutput { result, log, elapsed: start.elapsed() }
}

/// Prepare the container (`prepare`), run it attached, and always remove it: the outcome, how
/// long preparing took and how long it ran. The check's timeout covers the run, not preparing:
/// a timeout that cut `docker create` (or `RunTask`) short could let the container appear after
/// it was removed, so it's removed again once it could have.
async fn run_job(isolation: &Arc<dyn Isolation>, job: &Job, timeout: Duration, tail: &Arc<Mutex<Tail>>, prepare: impl Future<Output = anyhow::Result<()>>) -> (Outcome, Duration, Duration) {
    let name = job.name.clone();
    let preparing = Instant::now();
    let prepared = tokio::time::timeout(PREPARE_TIMEOUT, prepare).await;
    let prepare_took = preparing.elapsed();
    let running = Instant::now();
    let result = match prepared {
        Ok(Ok(())) => match tokio::time::timeout(timeout, isolation.attach(&name, tail.clone())).await {
            Ok(Ok(137)) if isolation.oom_killed(&name).await => Outcome::OutOfMemory,
            Ok(Ok(code)) => Outcome::Exited(code),
            Ok(Err(e)) => Outcome::Error(format!("{e:#}")),
            Err(_) => Outcome::TimedOut,
        },
        Ok(Err(e)) => Outcome::Error(format!("{e:#}")),
        Err(_) => Outcome::Error(format!("creating the container took over {}", secs(PREPARE_TIMEOUT))),
    };
    let run_took = running.elapsed();
    isolation.remove(&name).await;
    if matches!(result, Outcome::TimedOut | Outcome::Error(_)) {
        late_remove(isolation, name);
    }
    (result, prepare_took, run_took)
}

/// Remove a run again a minute later: a create (or `RunTask`) cut short may still finish.
fn late_remove(isolation: &Arc<dyn Isolation>, name: String) {
    let isolation = isolation.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(60)).await;
        isolation.remove(&name).await;
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn secret_values_are_masked_in_a_checks_summary() {
        let secrets = ["sk_live_abcdef".to_string(), "-----BEGIN KEY-----\nMIIBOgIBAAJBAKj34GkxFhD9\n-----END KEY-----".to_string(), "abc".to_string()];
        let log = "key sk_live_abcdef\nMIIBOgIBAAJBAKj34GkxFhD9\nabc is fine";
        assert_eq!(super::mask(log, &secrets), "key ***\n***\nabc is fine");
    }
}
