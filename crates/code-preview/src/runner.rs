//! Checks in containers, on whichever [`Isolation`] the node uses. A tree is copied in, the
//! check runs as `sh -c <run>` with resource limits and a timeout, and the tail of its output
//! becomes the check's summary. Whatever happens, everything made for the run is removed. A run
//! that never started says why and whose that is ([`code_control::RunOutcome::CouldntRun`]).

use crate::config::{CheckSpec, FILE, RollToml};
use crate::docker::{self, Tail};
use crate::isolation::{Couldnt, Isolation, Job, Kind};
use async_trait::async_trait;
use code_control::{About, Cause, Ran, Refused, RunOutcome, Runner, SecretEnv, Timings, Tree};
use code_control::db::now;
use code_control::model::{Change, Check, CheckStatus, RepoRow};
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
    slots: Semaphore,
    secrets: Option<Arc<dyn SecretEnv>>,
}

impl CheckRunner {
    /// `concurrency`: checks running at once from this node (each gets its own memory limit).
    pub fn new(isolation: Arc<dyn Isolation>, concurrency: usize) -> CheckRunner {
        CheckRunner { isolation, slots: Semaphore::new(concurrency.max(1)), secrets: None }
    }

    /// roll secrets, for checks that name an environment (`secrets = "development"`).
    pub fn with_secrets(mut self, s: Arc<dyn SecretEnv>) -> CheckRunner {
        self.secrets = Some(s);
        self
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

/// A check that couldn't run, its summary saying so plainly.
fn couldnt_run(name: &str, cause: Cause, about: Option<About>, why: String, started: i64) -> Ran {
    let line = match cause {
        Cause::Roll => format!("roll couldn't run this check: {why}"),
        Cause::Spec => format!("this check can't run: {why}"),
    };
    Ran::couldnt_run(finished(name, CheckStatus::Failure, line, started), cause, about)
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
        let _slot = self.slots.acquire().await?;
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
        let before = begun.elapsed();
        // The work tree is leased only while it's copied in.
        let out = run_check(&self.isolation, &spec, tree.checkout(), &env).await;
        let timings = Timings {
            queued,
            sync: out.prepare,
            run: out.run,
            first_output: out.first_output.map(|d| d + before),
            cpus: spec.cpus,
            memory_mb: spec.memory_mb,
        };
        let log = mask(&out.log, &masks);
        let with_log = |line: String| if log.is_empty() { line } else { format!("{line}\n\n{log}") };
        let took = secs(out.prepare + out.run);
        let (status, line, outcome) = match out.result {
            Outcome::Exited(0) => (CheckStatus::Success, format!("passed in {took}"), RunOutcome::Ran),
            Outcome::Exited(code) => (CheckStatus::Failure, format!("failed with exit code {code} after {took}"), RunOutcome::Ran),
            Outcome::TimedOut => (CheckStatus::Failure, format!("timed out after {}", secs(spec.timeout)), RunOutcome::Ran),
            Outcome::CouldntRun(c) => {
                let mut ran = couldnt_run(&check.name, c.cause, c.about, mask(&c.why, &masks), started);
                ran.check.summary = ran.check.summary.map(with_log);
                ran.timings = Some(timings);
                return Ok(ran);
            }
        };
        Ok(Ran { check: finished(&check.name, status, with_log(line), started), timings: Some(timings), outcome })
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

/// Prepare the container from `tree` (a lease on a work tree, or a directory, held only while it's
/// copied in), run it attached, and always remove it. The check's timeout covers the run, not
/// preparing: a timeout that cut `docker create` (or `RunTask`) short could let the container
/// appear after it was removed, so it's removed again once it could have.
pub async fn run_check<T: AsRef<Path>>(isolation: &Arc<dyn Isolation>, spec: &CheckSpec, tree: impl Future<Output = anyhow::Result<T>>, env: &[(String, String)]) -> RunOutput {
    run_check_on(isolation, spec, tree, env, None).await
}

/// [`run_check`] on `network` (a preview's own, with no route out) when one is given.
pub async fn run_check_on<T: AsRef<Path>>(
    isolation: &Arc<dyn Isolation>,
    spec: &CheckSpec,
    tree: impl Future<Output = anyhow::Result<T>>,
    env: &[(String, String)],
    network: Option<crate::isolation::Network>,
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
    };
    let name = job.name.clone();
    let tail = Arc::new(Mutex::new(Tail::new(SUMMARY_BYTES)));
    let start = Instant::now();
    let prepare = async {
        let tree = tree.await?;
        isolation.prepare(&job, tree.as_ref()).await
    };
    let (result, prepared) = match tokio::time::timeout(PREPARE_TIMEOUT, prepare).await {
        Ok(Ok(())) => {
            let prepared = start.elapsed();
            let result = match tokio::time::timeout(spec.timeout, isolation.attach(&name, tail.clone())).await {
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
