//! roll CI's runs as records (docs/code/ci-runs.md). Every decision about a check on a head is a
//! row of `ci_runs`, numbered per repo: run, skipped, reused, deferred… and every run of one (a
//! flaky retry and a person's rerun each get their own). A row says what the run was for, what
//! was decided and why, how it ended, how it ran, its timings, where its log is and what it cost.
//!
//! - Rows are written as the work goes: created when decided (one write for a head's settled
//!   checks), started, finished with the run's usage in the same transaction. Write closures only
//!   touch the database.
//! - Kept per repo: the newest [`RunsConfig::keep_runs`] rows, none older than
//!   [`RunsConfig::keep_days`], pruned in the background with their logs. Usage
//!   (`ci_usage`) isn't pruned with them: it's what the owner is charged.
//! - Nothing here reads history or the tree: the lander never waits on it.

use super::logs::{LogProgress, RunLog};
use crate::db::{Db, now};
use crate::model::{CheckStatus, DecisionKind};
use crate::pricing::{self, Markup};
use crate::{Code, Result};
use code_sql::{OptionalExtension, params};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::watch;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS ci_runs (
    repo_id TEXT NOT NULL,
    number INTEGER NOT NULL,
    check_name TEXT NOT NULL,
    stage TEXT NOT NULL,
    change_id TEXT,
    changes TEXT NOT NULL,
    changeset TEXT NOT NULL,
    tree TEXT,
    trusted INTEGER NOT NULL,
    decision TEXT NOT NULL,
    reason TEXT NOT NULL,
    from_changeset TEXT,
    from_stage TEXT,
    from_run INTEGER,
    retry_of INTEGER,
    rerun_by TEXT,
    status TEXT NOT NULL,
    outcome TEXT,
    exit_code INTEGER,
    whose TEXT,
    about TEXT,
    summary TEXT,
    warm INTEGER,
    warm_why TEXT,
    node TEXT,
    process TEXT,
    cpus REAL,
    memory_mb INTEGER,
    queued_ms INTEGER,
    preparing_ms INTEGER,
    running_ms INTEGER,
    first_output_ms INTEGER,
    log_bytes INTEGER NOT NULL DEFAULT 0,
    log_cut INTEGER NOT NULL DEFAULT 0,
    log_incomplete INTEGER NOT NULL DEFAULT 0,
    log_short_why TEXT,
    billed_ms INTEGER,
    cost_nanos INTEGER,
    price_nanos INTEGER,
    charged_to TEXT,
    free_why TEXT,
    free_kind TEXT,
    stopped_by TEXT,
    runner TEXT,
    runner_name TEXT,
    created_at INTEGER NOT NULL,
    started_at INTEGER,
    finished_at INTEGER,
    PRIMARY KEY (repo_id, number)
);
CREATE INDEX IF NOT EXISTS ci_runs_change ON ci_runs (change_id, number);
CREATE INDEX IF NOT EXISTS ci_runs_check ON ci_runs (repo_id, check_name, number);
CREATE INDEX IF NOT EXISTS ci_runs_created ON ci_runs (repo_id, created_at);
CREATE INDEX IF NOT EXISTS ci_runs_status ON ci_runs (repo_id, status, number);
CREATE INDEX IF NOT EXISTS ci_runs_going ON ci_runs (status);
CREATE INDEX IF NOT EXISTS ci_runs_age ON ci_runs (created_at);
CREATE TABLE IF NOT EXISTS ci_run_numbers (
    repo_id TEXT PRIMARY KEY,
    next INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS ci_usage (
    owner_id TEXT NOT NULL,
    repo_id TEXT NOT NULL,
    check_name TEXT NOT NULL,
    month TEXT NOT NULL,
    repo_name TEXT NOT NULL,
    runs INTEGER NOT NULL DEFAULT 0,
    not_run INTEGER NOT NULL DEFAULT 0,
    free_runs INTEGER NOT NULL DEFAULT 0,
    free_no_rates INTEGER NOT NULL DEFAULT 0,
    free_roll INTEGER NOT NULL DEFAULT 0,
    free_probe INTEGER NOT NULL DEFAULT 0,
    free_unrunnable INTEGER NOT NULL DEFAULT 0,
    free_stopped INTEGER NOT NULL DEFAULT 0,
    free_own_runner INTEGER NOT NULL DEFAULT 0,
    preparing_ms INTEGER NOT NULL DEFAULT 0,
    running_ms INTEGER NOT NULL DEFAULT 0,
    billed_ms INTEGER NOT NULL DEFAULT 0,
    cost_nanos INTEGER NOT NULL DEFAULT 0,
    price_nanos INTEGER NOT NULL DEFAULT 0,
    roll_cost_nanos INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (owner_id, repo_id, check_name, month)
);
CREATE INDEX IF NOT EXISTS ci_usage_month ON ci_usage (owner_id, month);
"#;

/// How roll CI keeps and charges runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunsConfig {
    /// roll's markup on what a run's provider charges (`ROLL_CODE_RUNNER_MARKUP_PERCENT`, 20).
    pub markup: Markup,
    /// Rows a repo keeps (its newest).
    pub keep_runs: i64,
    /// Rows older than this go, however few.
    pub keep_days: i64,
    /// The most of a run's output kept, in bytes: past it the log says where it was cut.
    pub log_cap: u64,
}

impl Default for RunsConfig {
    fn default() -> Self {
        RunsConfig { markup: Markup::default(), keep_runs: 10_000, keep_days: 90, log_cap: 16 << 20 }
    }
}

/// Where a run happened, as a record says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunStage {
    /// A change's head.
    Change,
    /// The merge queue: a batch's tip, a bisecting step, a change's deferred check.
    Queue,
    /// The default branch after a landing (post-merge), and finding the culprit of a red one.
    Main,
    /// roll asking whether a check runs at all now (the base a batch failed against): roll's cost.
    Probe,
}

impl RunStage {
    pub fn as_str(&self) -> &'static str {
        match self {
            RunStage::Change => "change",
            RunStage::Queue => "queue",
            RunStage::Main => "main",
            RunStage::Probe => "probe",
        }
    }
}

/// A record to make: one decided check on one head.
#[derive(Clone, Debug)]
pub struct NewRun {
    pub check: String,
    pub stage: RunStage,
    pub change_id: Option<String>,
    pub changes: Vec<u64>,
    pub changeset: String,
    pub tree: Option<String>,
    pub trusted: bool,
    pub decision: DecisionKind,
    pub reason: String,
    pub from_changeset: Option<String>,
    pub from_stage: Option<String>,
    pub from_run: Option<i64>,
    pub retry_of: Option<i64>,
    pub rerun_by: Option<String>,
    /// `Queued` for a run; a settled decision's own status otherwise (finished at once, free).
    pub status: CheckStatus,
    pub summary: Option<String>,
}

/// How a run ended, for its record.
#[derive(Clone, Debug, Default)]
pub struct Finished {
    pub status: Option<CheckStatus>,
    /// `passed`, `failed`, `timed_out`, `out_of_memory`, `couldnt_run`, `cancelled`, `lost`.
    pub outcome: String,
    pub exit_code: Option<i32>,
    /// `roll` or `spec`, when it couldn't run.
    pub whose: Option<&'static str>,
    pub about: Option<&'static str>,
    pub summary: Option<String>,
    pub warm: Option<(bool, String)>,
    pub cpus: Option<f64>,
    pub memory_mb: Option<u32>,
    pub queued_ms: Option<i64>,
    pub preparing_ms: Option<i64>,
    pub running_ms: Option<i64>,
    pub first_output_ms: Option<i64>,
    pub log: LogProgress,
    /// Why the log stops short of the job's output, when it does.
    pub log_short: Option<String>,
    pub charge: Charge,
    pub stopped_by: Option<String>,
    /// The owner's own runner it ran on; none: roll's.
    pub runner: Option<crate::RanOn>,
}

/// What a run is charged, and to whom.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Charge {
    pub billed_ms: i64,
    /// What its provider charged for it (nano-dollars).
    pub cost: i64,
    /// What the owner is charged: the cost plus roll's markup; zero when it isn't theirs.
    pub price: i64,
    /// `owner`, `roll` (its own failure, or a probe roll asked for), or `none`.
    pub to: &'static str,
    /// Why it's free, when it is: the kind, and the reason as the record says it.
    pub free: Option<(Free, String)>,
}

impl Charge {
    pub fn free(kind: Free, why: impl Into<String>) -> Charge {
        Charge { to: "none", free: Some((kind, why.into())), ..Charge::default() }
    }
}

/// Why a run cost its owner nothing (docs/code/ci-runs.md, "Metering"), as a record and the
/// owner's usage count it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Free {
    /// It ran, on a node with no runner rates set (`ROLL_CODE_RUNNER_RATES`).
    NoRates,
    /// roll couldn't run it: its own failure (roll's cost when something ran).
    Roll,
    /// roll ran it on the base to decide a batch's failure: roll's cost.
    Probe,
    /// What its roll.toml asks for can't run (no such image, a size beyond the node…): nothing ran.
    Unrunnable,
    /// Stopped or cancelled before its job started.
    Stopped,
    /// Decided without running: skipped, reused, tested tree, deferred, blocked, removed.
    NotRun,
    /// Its node went away before it ended.
    Lost,
    /// It ran on the owner's own runner (docs/code/ci-runners.md): their machine, not roll's.
    OwnRunner,
}

impl Free {
    pub fn as_str(self) -> &'static str {
        match self {
            Free::NoRates => "no_rates",
            Free::Roll => "roll",
            Free::Probe => "probe",
            Free::Unrunnable => "unrunnable",
            Free::Stopped => "stopped",
            Free::NotRun => "not_run",
            Free::Lost => "lost",
            Free::OwnRunner => "own_runner",
        }
    }
}

/// The runs going on this node: their logs (for readers following them) and how to stop them.
#[derive(Default)]
pub struct Live {
    runs: Mutex<HashMap<(String, i64), LiveRun>>,
    /// When each repo was last pruned here.
    pruned: Mutex<HashMap<String, std::time::Instant>>,
}

#[derive(Clone)]
struct LiveRun {
    log: RunLog,
    stop: watch::Sender<Option<String>>,
    /// Only a change's runs may be stopped by a person: the queue's and the default branch's
    /// stop with the queue, or not at all.
    stoppable: bool,
}

impl Live {
    pub(crate) fn add(&self, repo: &str, number: i64, log: RunLog, stoppable: bool) -> watch::Receiver<Option<String>> {
        let (stop, rx) = watch::channel(None);
        self.runs.lock().insert((repo.to_string(), number), LiveRun { log, stop, stoppable });
        rx
    }

    /// Whether a repo is due a prune (and it's now taken).
    pub(crate) fn prune_due(&self, repo: &str) -> bool {
        let mut p = self.pruned.lock();
        if p.len() > 100_000 {
            p.clear();
        }
        let due = p.get(repo).is_none_or(|at| at.elapsed() >= std::time::Duration::from_secs(600));
        if due {
            p.insert(repo.to_string(), std::time::Instant::now());
        }
        due
    }

    pub(crate) fn remove(&self, repo: &str, number: i64) {
        self.runs.lock().remove(&(repo.to_string(), number));
    }

    pub(crate) fn log(&self, repo: &str, number: i64) -> Option<RunLog> {
        self.runs.lock().get(&(repo.to_string(), number)).map(|r| r.log.clone())
    }

    /// Ask a run going here to stop: what closes once its record is written (it leaves the live
    /// runs), or `None` when it isn't going here.
    pub(crate) fn stop(&self, repo: &str, number: i64, by: &str) -> std::result::Result<Option<watch::Receiver<Option<String>>>, &'static str> {
        let runs = self.runs.lock();
        let Some(r) = runs.get(&(repo.to_string(), number)) else { return Ok(None) };
        if !r.stoppable {
            return Err("only a change's runs can be cancelled: the merge queue's stop when it's paused or the change is dequeued, and the default branch's run to their end");
        }
        r.stop.send_replace(Some(by.to_string()));
        Ok(Some(r.stop.subscribe()))
    }
}

fn process_id() -> String {
    let started = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    format!("{}-{started:x}", std::process::id())
}

/// This process: a record started by another one that isn't going here is lost when this node
/// restarts or takes its repo over.
pub(crate) static PROCESS: std::sync::LazyLock<String> = std::sync::LazyLock::new(process_id);

/// A run record as the API shows it.
#[derive(Clone, Debug)]
pub struct RunRow {
    pub repo_id: String,
    pub number: i64,
    pub check: String,
    pub stage: String,
    pub change_id: Option<String>,
    pub changes: Vec<u64>,
    pub changeset: String,
    pub tree: Option<String>,
    pub trusted: bool,
    pub decision: String,
    pub reason: String,
    pub from_changeset: Option<String>,
    pub from_stage: Option<String>,
    pub from_run: Option<i64>,
    pub retry_of: Option<i64>,
    pub rerun_by: Option<String>,
    pub status: String,
    pub outcome: Option<String>,
    pub exit_code: Option<i64>,
    pub whose: Option<String>,
    pub about: Option<String>,
    pub summary: Option<String>,
    pub warm: Option<bool>,
    pub warm_why: Option<String>,
    pub node: Option<String>,
    pub process: Option<String>,
    pub cpus: Option<f64>,
    pub memory_mb: Option<i64>,
    pub queued_ms: Option<i64>,
    pub preparing_ms: Option<i64>,
    pub running_ms: Option<i64>,
    pub first_output_ms: Option<i64>,
    pub log_bytes: i64,
    pub log_cut: bool,
    pub log_incomplete: bool,
    pub log_short_why: Option<String>,
    pub billed_ms: Option<i64>,
    pub cost_nanos: Option<i64>,
    pub price_nanos: Option<i64>,
    pub charged_to: Option<String>,
    pub free_why: Option<String>,
    pub free_kind: Option<String>,
    pub stopped_by: Option<String>,
    /// The owner's own runner it ran on (its id and name); none: roll's.
    pub runner: Option<(String, String)>,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
}

const COLUMNS: &str = "repo_id, number, check_name, stage, change_id, changes, changeset, tree, trusted, decision, reason, from_changeset, from_stage, from_run, retry_of, rerun_by, \
    status, outcome, exit_code, whose, about, summary, warm, warm_why, node, process, cpus, memory_mb, queued_ms, preparing_ms, running_ms, first_output_ms, log_bytes, log_cut, \
    billed_ms, cost_nanos, price_nanos, charged_to, free_why, stopped_by, created_at, started_at, finished_at, log_incomplete, log_short_why, free_kind, runner, runner_name";

fn row(r: &code_sql::Row<'_>) -> code_sql::Result<RunRow> {
    Ok(RunRow {
        repo_id: r.get(0)?,
        number: r.get(1)?,
        check: r.get(2)?,
        stage: r.get(3)?,
        change_id: r.get(4)?,
        changes: serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or_default(),
        changeset: r.get(6)?,
        tree: r.get(7)?,
        trusted: r.get::<_, i64>(8)? != 0,
        decision: r.get(9)?,
        reason: r.get(10)?,
        from_changeset: r.get(11)?,
        from_stage: r.get(12)?,
        from_run: r.get(13)?,
        retry_of: r.get(14)?,
        rerun_by: r.get(15)?,
        status: r.get(16)?,
        outcome: r.get(17)?,
        exit_code: r.get(18)?,
        whose: r.get(19)?,
        about: r.get(20)?,
        summary: r.get(21)?,
        warm: r.get::<_, Option<i64>>(22)?.map(|w| w != 0),
        warm_why: r.get(23)?,
        node: r.get(24)?,
        process: r.get(25)?,
        cpus: r.get(26)?,
        memory_mb: r.get(27)?,
        queued_ms: r.get(28)?,
        preparing_ms: r.get(29)?,
        running_ms: r.get(30)?,
        first_output_ms: r.get(31)?,
        log_bytes: r.get(32)?,
        log_cut: r.get::<_, i64>(33)? != 0,
        billed_ms: r.get(34)?,
        cost_nanos: r.get(35)?,
        price_nanos: r.get(36)?,
        charged_to: r.get(37)?,
        free_why: r.get(38)?,
        stopped_by: r.get(39)?,
        created_at: r.get(40)?,
        started_at: r.get(41)?,
        finished_at: r.get(42)?,
        log_incomplete: r.get::<_, i64>(43)? != 0,
        log_short_why: r.get(44)?,
        free_kind: r.get(45)?,
        runner: match (r.get::<_, Option<String>>(46)?, r.get::<_, Option<String>>(47)?) {
            (Some(id), name) => Some((id, name.unwrap_or_default())),
            _ => None,
        },
    })
}

/// What to list ([`Db::ci_runs`]).
#[derive(Clone, Debug, Default)]
pub struct RunFilter {
    pub change_id: Option<String>,
    pub check: Option<String>,
    pub status: Option<String>,
    pub stage: Option<String>,
    pub changeset: Option<String>,
    /// Rows numbered below this (the page before).
    pub before: Option<i64>,
    pub limit: i64,
}

/// A repo's usage to add when a run finishes.
pub(crate) struct UsageAdd<'a> {
    pub owner_id: &'a str,
    pub repo_name: &'a str,
}

pub(crate) fn month_of(t: i64) -> String {
    crate::ai::month_of(t)
}

impl Db {
    /// Make records for `runs` (one head's decided checks), numbered in order. Settled ones (not
    /// queued) are finished at once and counted as not run in the owner's usage.
    pub(crate) fn create_ci_runs(&self, repo_id: &str, usage: &UsageAdd<'_>, runs: &[NewRun]) -> Result<Vec<i64>> {
        if runs.is_empty() {
            return Ok(Vec::new());
        }
        let t = now();
        let month = month_of(t);
        Ok(self.sql().write(|c| {
            let first: i64 = c.query_row(
                "INSERT INTO ci_run_numbers (repo_id, next) VALUES (?, ?) ON CONFLICT (repo_id) DO UPDATE SET next = ci_run_numbers.next + ? RETURNING next",
                params![repo_id, runs.len() as i64 + 1, runs.len() as i64],
                |r| r.get::<_, i64>(0),
            )? - runs.len() as i64;
            let mut numbers = Vec::with_capacity(runs.len());
            for (i, n) in runs.iter().enumerate() {
                let number = first + i as i64;
                let settled = n.status != CheckStatus::Queued;
                c.execute(
                    "INSERT INTO ci_runs (repo_id, number, check_name, stage, change_id, changes, changeset, tree, trusted, decision, reason, from_changeset, from_stage, from_run, \
                     retry_of, rerun_by, status, outcome, summary, charged_to, free_why, free_kind, process, created_at, finished_at) \
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    params![
                        repo_id,
                        number,
                        n.check,
                        n.stage.as_str(),
                        n.change_id,
                        serde_json::to_string(&n.changes).unwrap_or_else(|_| "[]".into()),
                        n.changeset,
                        n.tree,
                        n.trusted as i64,
                        n.decision.as_str(),
                        n.reason,
                        n.from_changeset,
                        n.from_stage,
                        n.from_run,
                        n.retry_of,
                        n.rerun_by,
                        n.status.as_str(),
                        settled.then_some("not_run"),
                        n.summary,
                        settled.then_some("none"),
                        settled.then(|| format!("it didn't run ({})", n.decision.as_str())),
                        settled.then_some(Free::NotRun.as_str()),
                        PROCESS.as_str(),
                        t,
                        settled.then_some(t),
                    ],
                )?;
                if settled {
                    c.execute(
                        "INSERT INTO ci_usage (owner_id, repo_id, check_name, month, repo_name, not_run) VALUES (?, ?, ?, ?, ?, 1) \
                         ON CONFLICT (owner_id, repo_id, check_name, month) DO UPDATE SET not_run = ci_usage.not_run + 1, repo_name = excluded.repo_name",
                        params![usage.owner_id, repo_id, n.check, month, usage.repo_name],
                    )?;
                }
                numbers.push(number);
            }
            Ok::<_, code_sql::Error>(numbers)
        })?)
    }

    /// A record's decision changed before it ran (blocked by a need).
    pub(crate) fn redecide_ci_run(&self, repo_id: &str, number: i64, decision: Option<(&str, &str)>) -> Result<()> {
        if let Some((kind, reason)) = decision {
            self.sql().execute("UPDATE ci_runs SET decision = ?, reason = ? WHERE repo_id = ? AND number = ?", params![kind, reason, repo_id, number])?;
        }
        Ok(())
    }

    /// Whether the run may start: its record was still queued (a person can cancel it before).
    pub(crate) fn start_ci_run(&self, repo_id: &str, number: i64, node: &str) -> Result<bool> {
        let n = self.sql().execute(
            "UPDATE ci_runs SET status = 'running', started_at = ?, node = ?, process = ? WHERE repo_id = ? AND number = ? AND status = 'queued'",
            params![now(), node, PROCESS.as_str(), repo_id, number],
        )?;
        Ok(n > 0)
    }

    /// Cancel a change's run that hasn't started: it never will, and costs nothing. Whether it was
    /// still queued.
    pub(crate) fn cancel_queued_ci_run(&self, repo_id: &str, number: i64, by: &str) -> Result<bool> {
        let n = self.sql().execute(
            "UPDATE ci_runs SET status = 'cancelled', outcome = 'cancelled', stopped_by = ?, summary = ?, charged_to = 'none', free_why = 'it was cancelled before it started', free_kind = 'stopped', finished_at = ? \
             WHERE repo_id = ? AND number = ? AND status = 'queued' AND stage = 'change' AND change_id IS NOT NULL",
            params![by, format!("cancelled by {by} before it started"), now(), repo_id, number],
        )?;
        Ok(n > 0)
    }

    /// A run ended: its record and, when it's charged, the owner's usage, in one transaction.
    pub(crate) fn finish_ci_run(&self, repo_id: &str, number: i64, check: &str, f: &Finished, usage: &UsageAdd<'_>) -> Result<()> {
        let t = now();
        let month = month_of(t);
        let status = f.status.map(|s| s.as_str()).unwrap_or("failure");
        Ok(self.sql().write(|c| {
            c.execute(
                "UPDATE ci_runs SET status = ?, outcome = ?, exit_code = ?, whose = ?, about = ?, summary = COALESCE(?, summary), warm = ?, warm_why = ?, cpus = ?, memory_mb = ?, \
                 queued_ms = ?, preparing_ms = ?, running_ms = ?, first_output_ms = ?, log_bytes = ?, log_cut = ?, log_incomplete = ?, log_short_why = ?, billed_ms = ?, cost_nanos = ?, price_nanos = ?, \
                 charged_to = ?, free_why = ?, free_kind = ?, stopped_by = ?, runner = ?, runner_name = ?, finished_at = ? WHERE repo_id = ? AND number = ?",
                params![
                    status,
                    f.outcome,
                    f.exit_code.map(i64::from),
                    f.whose,
                    f.about,
                    f.summary,
                    f.warm.as_ref().map(|w| w.0 as i64),
                    f.warm.as_ref().map(|w| w.1.clone()),
                    f.cpus,
                    f.memory_mb.map(i64::from),
                    f.queued_ms,
                    f.preparing_ms,
                    f.running_ms,
                    f.first_output_ms,
                    f.log.bytes as i64,
                    f.log.cut as i64,
                    f.log.incomplete as i64,
                    f.log_short,
                    f.charge.billed_ms,
                    f.charge.cost,
                    f.charge.price,
                    f.charge.to,
                    f.charge.free.as_ref().map(|(_, why)| why.clone()),
                    f.charge.free.as_ref().map(|(kind, _)| kind.as_str()),
                    f.stopped_by,
                    f.runner.as_ref().map(|r| r.id.clone()),
                    f.runner.as_ref().map(|r| r.name.clone()),
                    t,
                    repo_id,
                    number,
                ],
            )?;
            // Charged to the owner, decided without running (a need blocked it), or ran or was
            // tried at no charge to the owner (roll's failure, a probe, cancelled).
            let owner = f.charge.to == "owner";
            let not_run = f.outcome == "not_run";
            let (charged, unrun, free) = (owner as i64, not_run as i64, (!owner && !not_run) as i64);
            // A free run is counted once more under its reason.
            let kind = f.charge.free.as_ref().map(|(k, _)| *k).filter(|_| free == 1);
            let is = |k: Free| (kind == Some(k)) as i64;
            c.execute(
                "INSERT INTO ci_usage (owner_id, repo_id, check_name, month, repo_name, runs, not_run, free_runs, free_no_rates, free_roll, free_probe, free_unrunnable, free_stopped, \
                 free_own_runner, preparing_ms, running_ms, billed_ms, cost_nanos, price_nanos, roll_cost_nanos) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (owner_id, repo_id, check_name, month) DO UPDATE SET repo_name = excluded.repo_name, runs = ci_usage.runs + excluded.runs, \
                 not_run = ci_usage.not_run + excluded.not_run, free_runs = ci_usage.free_runs + excluded.free_runs, \
                 free_no_rates = ci_usage.free_no_rates + excluded.free_no_rates, free_roll = ci_usage.free_roll + excluded.free_roll, \
                 free_probe = ci_usage.free_probe + excluded.free_probe, free_unrunnable = ci_usage.free_unrunnable + excluded.free_unrunnable, \
                 free_stopped = ci_usage.free_stopped + excluded.free_stopped, free_own_runner = ci_usage.free_own_runner + excluded.free_own_runner, preparing_ms = ci_usage.preparing_ms + excluded.preparing_ms, \
                 running_ms = ci_usage.running_ms + excluded.running_ms, billed_ms = ci_usage.billed_ms + excluded.billed_ms, \
                 cost_nanos = ci_usage.cost_nanos + excluded.cost_nanos, price_nanos = ci_usage.price_nanos + excluded.price_nanos, \
                 roll_cost_nanos = ci_usage.roll_cost_nanos + excluded.roll_cost_nanos",
                params![
                    usage.owner_id,
                    repo_id,
                    check,
                    month,
                    usage.repo_name,
                    charged,
                    unrun,
                    free,
                    is(Free::NoRates),
                    is(Free::Roll),
                    is(Free::Probe),
                    is(Free::Unrunnable),
                    is(Free::Stopped),
                    is(Free::OwnRunner),
                    if owner { f.preparing_ms.unwrap_or(0) } else { 0 },
                    if owner { f.running_ms.unwrap_or(0) } else { 0 },
                    if owner { f.charge.billed_ms } else { 0 },
                    if owner { f.charge.cost } else { 0 },
                    if owner { f.charge.price } else { 0 },
                    if f.charge.to == "roll" { f.charge.cost } else { 0 },
                ],
            )?;
            Ok::<_, code_sql::Error>(())
        })?)
    }

    pub fn ci_run(&self, repo_id: &str, number: i64) -> Result<Option<RunRow>> {
        Ok(self.sql().query_row(&format!("SELECT {COLUMNS} FROM ci_runs WHERE repo_id = ? AND number = ?"), params![repo_id, number], row).optional()?)
    }

    pub fn ci_runs(&self, repo_id: &str, f: &RunFilter) -> Result<Vec<RunRow>> {
        let mut sql = format!("SELECT {COLUMNS} FROM ci_runs WHERE repo_id = ?");
        let mut args: Vec<&dyn code_sql::ToValue> = vec![&repo_id];
        if let Some(c) = &f.change_id {
            sql.push_str(" AND change_id = ?");
            args.push(c);
        }
        if let Some(c) = &f.check {
            sql.push_str(" AND check_name = ?");
            args.push(c);
        }
        if let Some(s) = &f.status {
            sql.push_str(" AND status = ?");
            args.push(s);
        }
        if let Some(s) = &f.stage {
            sql.push_str(" AND stage = ?");
            args.push(s);
        }
        if let Some(s) = &f.changeset {
            sql.push_str(" AND changeset = ?");
            args.push(s);
        }
        if let Some(b) = &f.before {
            sql.push_str(" AND number < ?");
            args.push(b);
        }
        let limit = f.limit.clamp(1, 200);
        sql.push_str(" ORDER BY number DESC LIMIT ?");
        args.push(&limit);
        Ok(self.sql().query(&sql, &args[..], row)?)
    }

    /// Records queued or running that no process is going on with: started by another process
    /// (this node restarted, or took the repo over) and not live here.
    pub(crate) fn ci_runs_going(&self, repo_id: Option<&str>) -> Result<Vec<RunRow>> {
        let (sql, repo) = match repo_id {
            Some(r) => (format!("SELECT {COLUMNS} FROM ci_runs WHERE repo_id = ? AND status IN ('queued', 'running') AND (process IS NULL OR process <> ?)"), Some(r)),
            None => (format!("SELECT {COLUMNS} FROM ci_runs WHERE status IN ('queued', 'running') AND (process IS NULL OR process <> ?)"), None),
        };
        Ok(match repo {
            Some(r) => self.sql().query(&sql, params![r, PROCESS.as_str()], row)?,
            None => self.sql().query(&sql, params![PROCESS.as_str()], row)?,
        })
    }

    /// Mark a record whose process went away as lost, unless something finished it meanwhile.
    pub(crate) fn lose_ci_run(&self, repo_id: &str, number: i64, log_bytes: u64) -> Result<()> {
        self.sql().execute(
            "UPDATE ci_runs SET status = 'cancelled', outcome = 'lost', log_bytes = ?, charged_to = 'none', billed_ms = 0, cost_nanos = 0, price_nanos = 0, \
             free_why = 'the node running it stopped, or the repo moved to another node, before it ended', free_kind = 'lost', finished_at = ? \
             WHERE repo_id = ? AND number = ? AND status IN ('queued', 'running')",
            params![log_bytes as i64, now(), repo_id, number],
        )?;
        Ok(())
    }

    /// Drop a repo's records past what it keeps (its newest `keep`, none older than `cutoff`),
    /// never one going: returns their numbers, whose logs go next.
    /// A repo's records past what it keeps (all but its newest `keep`, any older than `cutoff`),
    /// never one going, oldest first.
    pub(crate) fn ci_runs_to_prune(&self, repo_id: &str, keep: i64, cutoff: i64) -> Result<Vec<i64>> {
        let next: i64 = self.sql().query_row("SELECT next FROM ci_run_numbers WHERE repo_id = ?", [repo_id], |r| r.get(0)).optional()?.unwrap_or(1);
        Ok(self.sql().query(
            "SELECT number FROM ci_runs WHERE repo_id = ? AND (number < ? OR created_at < ?) AND status NOT IN ('queued', 'running') ORDER BY number LIMIT 1000",
            params![repo_id, next - keep, cutoff],
            |r| r.get(0),
        )?)
    }

    /// Records whose logs are gone.
    pub(crate) fn delete_ci_runs(&self, repo_id: &str, numbers: &[i64]) -> Result<()> {
        Ok(self.sql().write(|c| {
            for n in numbers {
                c.execute("DELETE FROM ci_runs WHERE repo_id = ? AND number = ?", params![repo_id, n])?;
            }
            Ok::<_, code_sql::Error>(())
        })?)
    }

    /// Up to `limit` repos after `after` (by id) with a record older than `cutoff`: a quiet repo's
    /// old records still go, and a walk by id reaches every repo however many there are.
    pub(crate) fn repos_with_old_ci_runs(&self, cutoff: i64, after: &str, limit: i64) -> Result<Vec<String>> {
        Ok(self.sql().query(
            "SELECT DISTINCT repo_id FROM ci_runs WHERE created_at < ? AND repo_id > ? ORDER BY repo_id LIMIT ?",
            params![cutoff, after, limit],
            |r| r.get(0),
        )?)
    }

    pub(crate) fn delete_repo_ci_runs(c: &code_sql::Conn<'_>, repo_id: &str) -> code_sql::Result<()> {
        c.execute("DELETE FROM ci_runs WHERE repo_id = ?", [repo_id])?;
        c.execute("DELETE FROM ci_run_numbers WHERE repo_id = ?", [repo_id])?;
        Ok(())
    }

    /// An owner's usage in `month`, a row per repo and check (`repo_id` narrows it to one repo).
    pub(crate) fn ci_usage(&self, owner_id: &str, month: &str, repo_id: Option<&str>) -> Result<Vec<UsageRow>> {
        let cols = "repo_id, repo_name, check_name, runs, not_run, free_runs, preparing_ms, running_ms, billed_ms, cost_nanos, price_nanos, roll_cost_nanos, \
            free_no_rates, free_roll, free_probe, free_unrunnable, free_stopped, free_own_runner";
        let map = |r: &code_sql::Row<'_>| {
            Ok(UsageRow {
                repo_id: r.get(0)?,
                repo: r.get(1)?,
                check: r.get(2)?,
                runs: r.get(3)?,
                not_run: r.get(4)?,
                free_runs: r.get(5)?,
                preparing_ms: r.get(6)?,
                running_ms: r.get(7)?,
                billed_ms: r.get(8)?,
                cost_nanos: r.get(9)?,
                price_nanos: r.get(10)?,
                roll_cost_nanos: r.get(11)?,
                free_no_rates: r.get(12)?,
                free_roll: r.get(13)?,
                free_probe: r.get(14)?,
                free_unrunnable: r.get(15)?,
                free_stopped: r.get(16)?,
                free_own_runner: r.get(17)?,
            })
        };
        Ok(match repo_id {
            Some(repo) => self.sql().query(&format!("SELECT {cols} FROM ci_usage WHERE owner_id = ? AND month = ? AND repo_id = ? ORDER BY repo_name, check_name"), params![owner_id, month, repo], map)?,
            None => self.sql().query(&format!("SELECT {cols} FROM ci_usage WHERE owner_id = ? AND month = ? ORDER BY repo_name, check_name"), params![owner_id, month], map)?,
        })
    }
}

#[derive(Clone, Debug)]
pub struct UsageRow {
    pub repo_id: String,
    pub repo: String,
    pub check: String,
    pub runs: i64,
    pub not_run: i64,
    pub free_runs: i64,
    pub preparing_ms: i64,
    pub running_ms: i64,
    pub billed_ms: i64,
    pub cost_nanos: i64,
    pub price_nanos: i64,
    pub roll_cost_nanos: i64,
    /// Free runs by reason ([`Free`]): ran with no rates set, roll's failure, a probe, an
    /// unrunnable roll.toml, stopped before its job started. Usage from before roll kept the
    /// reason counts its free runs in none of them.
    pub free_no_rates: i64,
    pub free_roll: i64,
    pub free_probe: i64,
    pub free_unrunnable: i64,
    pub free_stopped: i64,
    pub free_own_runner: i64,
}

/// Nano-dollars as the API shows them: the exact integer, and dollars to the micro-dollar.
pub fn money(cost: i64, price: i64) -> Value {
    json!({
        "cost_nanos": cost,
        "markup_nanos": price - cost,
        "price_nanos": price,
        "cost_usd": pricing::usd(cost),
        "markup_usd": pricing::usd(price - cost),
        "price_usd": pricing::usd(price),
    })
}

impl RunRow {
    /// As the API shows it (docs/code/http-api.md, "CI runs"). `live`: the log's progress on this
    /// node while the run goes.
    pub fn view(&self, repo: &str, change_number: Option<u64>, live: Option<(LogProgress, Option<String>)>) -> Value {
        let ended = self.finished_at.is_some();
        let log = match live {
            Some((p, why)) if !ended => json!({ "bytes": p.bytes, "cut": p.cut, "incomplete": p.incomplete, "short_why": why, "live": true }),
            _ => json!({ "bytes": self.log_bytes, "cut": self.log_cut, "incomplete": self.log_incomplete, "short_why": self.log_short_why, "live": false }),
        };
        let outcome = self.outcome.as_ref().map(|kind| {
            json!({ "kind": kind, "exit_code": self.exit_code, "whose": self.whose, "about": self.about, "stopped_by": self.stopped_by })
        });
        let timings = self.started_at.map(|_| {
            json!({ "queued_ms": self.queued_ms, "preparing_ms": self.preparing_ms, "running_ms": self.running_ms, "first_output_ms": self.first_output_ms })
        });
        let cost = self.charged_to.as_ref().map(|to| {
            let mut m = money(self.cost_nanos.unwrap_or(0), self.price_nanos.unwrap_or(0));
            m["billed_ms"] = json!(self.billed_ms.unwrap_or(0));
            m["charged_to"] = json!(to);
            m["free"] = json!(self.free_why);
            m["free_kind"] = json!(self.free_kind);
            m
        });
        json!({
            "repo": repo,
            "number": self.number,
            "check": self.check,
            "stage": self.stage,
            "change": self.change_id.as_ref().map(|id| json!({ "id": id, "number": change_number })),
            "changes": self.changes,
            "changeset": self.changeset,
            "tree": self.tree,
            "trusted": self.trusted,
            // What an untrusted tree's run printed is its outside author's text (MCP's lockdown
            // withholds `summary`).
            "outside": !self.trusted,
            "decision": {
                "kind": self.decision,
                "reason": self.reason,
                "from": self.from_changeset.as_ref().map(|cs| json!({ "changeset": cs, "stage": self.from_stage, "run": self.from_run })),
                "retry_of": self.retry_of,
                "rerun_by": self.rerun_by,
            },
            "status": self.status,
            "outcome": outcome,
            "summary": self.summary,
            "warm": self.warm.map(|w| json!({ "warm": w, "why": self.warm_why })),
            "node": self.node,
            // Where it ran: roll's own runner, or the owner's (`self`).
            "runner": match &self.runner {
                Some((id, name)) => json!({ "class": "self", "id": id, "name": name }),
                None => json!({ "class": "roll" }),
            },
            "size": self.cpus.map(|c| json!({ "cpus": c, "memory_mb": self.memory_mb })),
            "timings": timings,
            "log": log,
            "cost": cost,
            "created_at": self.created_at,
            "started_at": self.started_at,
            "finished_at": self.finished_at,
        })
    }
}

impl Code {
    /// Every `n`th record made prunes its repo's, off the run's path.
    /// A repo just made records: prune it, at most every ten minutes per repo, on its owner.
    pub(crate) fn ci_prune_later(&self, repo_id: &str) {
        if !self.owns_repo(repo_id) || !self.ci_live.prune_due(repo_id) {
            return;
        }
        let Some(code) = self.me.upgrade() else { return };
        let repo = repo_id.to_string();
        tokio::spawn(async move { code.ci_prune(&repo).await });
    }

    /// Drop a repo's records past what it keeps, each one's log first: a log whose delete fails
    /// keeps its record (tried again next time), so no object is ever left without a record that
    /// names it.
    pub async fn ci_prune(self: &Arc<Self>, repo_id: &str) {
        let cfg = self.config.ci_runs;
        let cutoff = now() - cfg.keep_days * 86_400;
        let (code, repo) = (self.clone(), repo_id.to_string());
        let numbers = match tokio::task::spawn_blocking(move || code.db.ci_runs_to_prune(&repo, cfg.keep_runs, cutoff)).await {
            Ok(Ok(n)) => n,
            Ok(Err(e)) => return tracing::warn!(repo = %repo_id, error = %e, "listing CI runs to prune"),
            Err(e) => return tracing::warn!(repo = %repo_id, error = %e, "listing CI runs to prune"),
        };
        if numbers.is_empty() {
            return;
        }
        let gone = self.delete_logs(repo_id, &numbers).await;
        let (code, repo) = (self.clone(), repo_id.to_string());
        match tokio::task::spawn_blocking(move || code.db.delete_ci_runs(&repo, &gone)).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => tracing::warn!(repo = %repo_id, error = %e, "pruning CI runs"),
            Err(e) => tracing::warn!(repo = %repo_id, error = %e, "pruning CI runs"),
        }
    }

    /// Prune the repos this node owns: once soon after it starts, then hourly, so a repo that went
    /// quiet still loses records past their age. Each repo prunes on its owner only.
    pub fn start_ci_pruning(self: &Arc<Self>) {
        let me = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            // Where this node's walk over repos is: each look takes the next page, so every repo
            // comes up however many there are.
            let mut after = String::new();
            loop {
                let Some(code) = me.upgrade() else { return };
                let cutoff = now() - code.config.ci_runs.keep_days * 86_400;
                const PAGE: i64 = 1000;
                let (c, from) = (code.clone(), after.clone());
                match tokio::task::spawn_blocking(move || c.db.repos_with_old_ci_runs(cutoff, &from, PAGE)).await {
                    Ok(Ok(repos)) => {
                        after = if (repos.len() as i64) < PAGE { String::new() } else { repos.last().cloned().unwrap_or_default() };
                        for r in repos.iter().filter(|r| code.owns_repo(r)) {
                            code.ci_prune(r).await;
                        }
                    }
                    Ok(Err(e)) => tracing::warn!(error = %e, "listing repos with old CI runs"),
                    Err(e) => tracing::warn!(error = %e, "listing repos with old CI runs"),
                }
                drop(code);
                // A full page means more are waiting: the next page soon, then hourly.
                let wait = if after.is_empty() { 3600 } else { 60 };
                tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
            }
        });
    }

    /// Records left queued or running by a process that's gone (a restart, a repo taken over):
    /// lost, with whatever of their logs reached object storage. A run another node is still
    /// finishing writes its own end over this.
    pub async fn ci_runs_lost(&self, repo_id: Option<&str>) {
        let rows = match self.db.ci_runs_going(repo_id) {
            Ok(rows) => rows,
            Err(e) => return tracing::warn!(error = %e, "listing CI runs left going"),
        };
        for r in rows {
            if self.ci_live.log(&r.repo_id, r.number).is_some() {
                continue;
            }
            let bytes = self.stored_log_bytes(&r.repo_id, r.number).await;
            if let Err(e) = self.db.lose_ci_run(&r.repo_id, r.number, bytes) {
                tracing::warn!(repo = %r.repo_id, run = r.number, error = %e, "marking a CI run lost");
            }
        }
    }
}
