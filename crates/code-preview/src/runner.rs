//! Checks in containers (docs/code/ci.md). With Docker on this host every check runs in a
//! container of its own on the [`Pool`]: warm on the repo's blessed state when the tree is the
//! repo's own, cold otherwise. Elsewhere (Fargate) on the node's [`Isolation`]: a tree is copied
//! in, the check runs as `sh -c <run>` with resource limits and a timeout. Either way the tail of
//! its output becomes the check's summary, everything made for the run is removed, and a run
//! that never started says why and whose that is ([`code_control::RunOutcome::CouldntRun`]).

use crate::config::{CheckSpec, FILE, RollToml};
use crate::docker::{self, Tail};
use crate::isolation::{Couldnt, Isolation, Job, Kind};
use crate::pool::{self, Cold, End, Key, Pool, Size, Warmth};
use async_trait::async_trait;
use code_control::db::now;
use code_control::model::{Change, Check, CheckStatus, RepoRow};
use code_control::{About, Cause, Ran, Refused, RunOutcome, Runner, SecretEnv, Timings, Tree};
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
    /// Docker on this host: every check on the pool. `None` where each run is a task of its own.
    pool: Option<Arc<Pool>>,
    /// Runs at once from this node without a pool.
    slots: Semaphore,
    secrets: Option<Arc<dyn SecretEnv>>,
}

impl CheckRunner {
    /// Every run a container (or task) of its own on `isolation`, `concurrency` at once.
    pub fn new(isolation: Arc<dyn Isolation>, concurrency: usize) -> CheckRunner {
        CheckRunner { isolation, pool: None, slots: Semaphore::new(concurrency.max(1)), secrets: None }
    }

    /// Every run on `pool` (`isolation` only clears what an older process left).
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

/// Room for a run, held until it ends: on the pool, or one of this node's slots.
enum Room<'a> {
    Pool(#[allow(dead_code)] pool::Reservation),
    Slot(#[allow(dead_code)] tokio::sync::SemaphorePermit<'a>),
}

/// A check that couldn't run, its summary saying so plainly.
fn couldnt_run(name: &str, cause: Cause, about: Option<About>, why: String, started: i64) -> Ran {
    let line = match cause {
        Cause::Roll => format!("roll couldn't run this check: {why}"),
        Cause::Spec => format!("this check can't run: {why}"),
    };
    Ran::couldnt_run(finished(name, CheckStatus::Failure, line, started), cause, about)
}

/// How a pooled run got its workspace, for its summary: `warm, 3 paths written`.
fn how(w: Warmth) -> String {
    match w {
        Warmth::Warm { files: 0 } => "warm, nothing to write".into(),
        Warmth::Warm { files: 1 } => "warm, 1 path written".into(),
        Warmth::Warm { files } => format!("warm, {files} paths written"),
        Warmth::Cold(why) => format!(
            "cold: {}",
            match why {
                Cold::Untrusted => "code from outside the repo",
                Cold::Fresh => "fresh = true",
                Cold::Fallback => "layered volumes don't work on this node",
                Cold::NoHead => "the repo has no default branch head yet",
                Cold::Ignores => "it changes a .gitignore",
                Cold::Deep => "the blessed state is being flattened",
            }
        ),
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

    async fn run(&self, repo: &RepoRow, change: Option<&Change>, tree: &Tree<'_>, check: &Check) -> anyhow::Result<Ran> {
        let spec = match RollToml::load_at(tree).await {
            Ok(Ok(Some(t))) => t.checks.get(&check.name).cloned(),
            Ok(Ok(None)) => None,
            Ok(Err(e)) => return Ok(couldnt_run(&check.name, Cause::Spec, Some(About::Table), e, now())),
            Err(e) => return Ok(couldnt_run(&check.name, Cause::Roll, None, format!("reading {FILE}: {e:#}"), now())),
        };
        let Some(spec) = spec else {
            return Ok(finished(&check.name, CheckStatus::Skipped, format!("{FILE} no longer declares this check"), now()).into());
        };
        let begun = Instant::now();
        // Room first, and on the pool the image: every refusal that needs no secret is decided
        // before one is read, and values are read only for a run about to start (a run waiting
        // for room holds none: a protected or unlinked environment, a rotated value, isn't missed).
        let room = match &self.pool {
            Some(pool) => match pool.admit(Size::new(spec.cpus, spec.memory_mb), &spec.image).await {
                Ok(r) => Room::Pool(r),
                Err(c) => {
                    let mut r = couldnt_run(&check.name, c.cause, c.about, c.why, now());
                    r.timings = Some(Timings { queued: begun.elapsed(), sync: Duration::ZERO, run: Duration::ZERO, first_output: None, cpus: spec.cpus, memory_mb: spec.memory_mb });
                    return Ok(r);
                }
            },
            None => Room::Slot(self.slots.acquire().await?),
        };
        let queued = begun.elapsed();
        // An environment's secrets go under roll.toml's own env, which wins.
        let mut spec = spec;
        let mut masks: Vec<String> = vec![];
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
                        spec.env.entry(k).or_insert(v);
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
        let tail = Arc::new(Mutex::new(Tail::new(SUMMARY_BYTES)));
        let (end, how, mut timings) = match (&self.pool, room) {
            (Some(pool), Room::Pool(room)) => {
                let key = Key { repo: repo.id.clone(), check: check.name.clone(), image: spec.image.clone(), secrets: spec.secrets.clone() };
                let job = pool::Job {
                    image: spec.image.clone(),
                    run: spec.run.clone(),
                    env: spec.env.iter().map(|(k, v)| (k.clone(), v.clone())).chain(env.iter().cloned()).collect(),
                    size: Size::new(spec.cpus, spec.memory_mb),
                    timeout: spec.timeout,
                };
                let r = pool.run(&key, tree, &repo.default_branch, &job, spec.fresh, room, tail.clone()).await;
                let t = Timings { queued, sync: r.sync, run: r.run, first_output: None, cpus: spec.cpus, memory_mb: spec.memory_mb };
                let how = r.warmth.map(how).map(|h| match r.note {
                    Some(n) => format!("{h}; {n}"),
                    None => h,
                });
                (r.end, how, t)
            }
            (_, room) => {
                let _room = room;
                // The work tree is leased only while it's copied in.
                let out = run_job(&self.isolation, &spec, tree.checkout(), &env, None, true, &tail).await;
                let end = match out.result {
                    Outcome::Exited(c) => End::Exited(c.into()),
                    Outcome::TimedOut => End::TimedOut,
                    Outcome::OutOfMemory => End::OutOfMemory,
                    Outcome::CouldntRun(c) => End::Couldnt(c),
                };
                (end, None, Timings { queued, sync: out.prepare, run: out.run, first_output: None, cpus: spec.cpus, memory_mb: spec.memory_mb })
            }
        };
        timings.first_output = tail.lock().first().map(|t| t.saturating_duration_since(begun));
        let log = mask(&tail.lock().text(), &masks);
        let with_log = |line: String| if log.is_empty() { line } else { format!("{line}\n\n{log}") };
        // What the check took: preparing its container and running it.
        let took = secs(timings.sync + timings.run);
        let (status, line) = match end {
            End::Exited(0) => (CheckStatus::Success, format!("passed in {took}")),
            End::Exited(code) => (CheckStatus::Failure, format!("failed with exit code {code} after {took}")),
            End::TimedOut => (CheckStatus::Failure, format!("timed out after {}", secs(spec.timeout))),
            End::OutOfMemory => (CheckStatus::Failure, format!("ran out of memory (memory = {} MiB) after {took}", spec.memory_mb)),
            End::Couldnt(c) => {
                let mut r = couldnt_run(&check.name, c.cause, c.about, mask(&c.why, &masks), started);
                r.check.summary = r.check.summary.map(with_log);
                r.timings = Some(timings);
                return Ok(r);
            }
        };
        let line = match how {
            Some(h) => format!("{line}, {h}"),
            None => line,
        };
        Ok(Ran { check: finished(&check.name, status, with_log(line), started), timings: Some(timings), outcome: RunOutcome::Ran })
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
    /// The job's process started and ended with this code.
    Exited(i32),
    TimedOut,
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
}

/// Longest preparing a check's container (pulling its image, copying the tree in) may take.
pub const PREPARE_TIMEOUT: Duration = Duration::from_secs(600);

/// [`run_check`] on `network` (a preview's own, with no route out) when one is given, with the
/// flags roll previews' seeds always had (hardening them is roll previews' call).
pub async fn run_check_on<T: AsRef<Path>>(
    isolation: &Arc<dyn Isolation>,
    spec: &CheckSpec,
    tree: impl Future<Output = anyhow::Result<T>>,
    env: &[(String, String)],
    network: Option<crate::isolation::Network>,
) -> RunOutput {
    let tail = Arc::new(Mutex::new(Tail::new(SUMMARY_BYTES)));
    run_job(isolation, spec, tree, env, network, false, &tail).await
}

/// Prepare the container from `tree` (a lease on a work tree, or a directory, held only while it's
/// copied in), run it attached, and always remove it. The check's timeout covers the run, not
/// preparing: a timeout that cut `docker create` (or `RunTask`) short could let the container
/// appear after it was removed, so it's removed again once it could have.
async fn run_job<T: AsRef<Path>>(
    isolation: &Arc<dyn Isolation>,
    spec: &CheckSpec,
    tree: impl Future<Output = anyhow::Result<T>>,
    env: &[(String, String)],
    network: Option<crate::isolation::Network>,
    hardened: bool,
    tail: &Arc<Mutex<Tail>>,
) -> RunOutput {
    let job = Job {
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
    };
    let name = job.name.clone();
    let start = Instant::now();
    let prepare = async {
        let tree = tree.await?;
        isolation.prepare(&job, tree.as_ref()).await
    };
    let (result, prepared) = match tokio::time::timeout(PREPARE_TIMEOUT, prepare).await {
        Ok(Ok(())) => {
            let prepared = start.elapsed();
            let result = match tokio::time::timeout(spec.timeout, isolation.attach(&name, tail.clone())).await {
                Ok(Ok(137)) if isolation.oom_killed(&name).await => Outcome::OutOfMemory,
                Ok(Ok(code)) => Outcome::Exited(code),
                Ok(Err(e)) => Outcome::CouldntRun(Couldnt::of(e)),
                Err(_) => Outcome::TimedOut,
            };
            (result, prepared)
        }
        Ok(Err(e)) => (Outcome::CouldntRun(Couldnt::of(e)), start.elapsed()),
        Err(_) => (Outcome::CouldntRun(Couldnt::roll(format!("preparing its container took over {}", secs(PREPARE_TIMEOUT)))), start.elapsed()),
    };
    let ended = start.elapsed();
    isolation.remove(&name).await;
    if matches!(result, Outcome::TimedOut | Outcome::CouldntRun(_)) {
        late_remove(isolation, name);
    }
    let tail = tail.lock();
    let first_output = tail.first().map(|t| t.saturating_duration_since(start));
    RunOutput { result, log: tail.text(), prepare: prepared, run: ended.saturating_sub(prepared), first_output }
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
