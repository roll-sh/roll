//! roll CI's deciding half (docs/code/ci-decisions.md). Before anything runs, every check on a
//! head is decided: run it, skip it (nothing it reads changed, or a check it needs failed), take
//! a pass on the same inputs instead (reuse; on the very same tree, the tested-tree rule), or
//! leave it to a later stage (`[ci] select = "auto"`, from its history). The decision and its
//! reason go on the check.
//!
//! - The rules (`paths`, `needs`, `reuse`, `[ci]`) are the default branch's head's
//!   ([`Code::settings`]), never the head's under test. A head that changes `roll.toml` runs
//!   every check, and a check the default branch doesn't declare yet always runs.
//! - Inputs are named by git tree ids, which hash everything under them (names, modes and
//!   contents): two trees with the same root id are the same files, and a check whose `paths`
//!   all sit under fixed directories (`crates/**`, `/Cargo.lock`) has the same inputs wherever
//!   those directories' ids are equal. Finding them reads a few tree objects per pattern, never
//!   the whole tree or the history.
//! - A pass also stands wherever nothing its run used differs ([`proof`]), with no `paths` to
//!   write. One such answer in [`RunsConfig::audit_one_in`] is run anyway, at roll's cost, and counted.
//! - Untrusted heads (a fork's change, a queue batch holding one) neither read nor write passes
//!   or history: a result is only ever taken from roll's own runs of trusted code.
//! - A check is left to a later stage only when that stage still runs it before the tree lands
//!   (the merge queue's batch) or right after, with the change reverted if it breaks it
//!   (post-merge with `[main] auto_revert`); never a check a rule requires of the change.
//! - The runner is asked only when something runs: a head whose checks are all settled (a landed
//!   batch's tree, a docs-only change) costs a few metadata reads, and no plan, sync or sandbox.

pub mod api;
mod assist;
pub mod bill;
mod estimate;
mod green;
pub mod look;
pub mod risk;
pub mod strict;
pub mod proof;
mod receipt;
pub mod reports;
pub mod history;
pub mod logs;
pub mod runs;
pub(crate) mod starter;
pub(crate) mod store;
pub(crate) mod writes;

pub use history::Stats;
pub use logs::{LogProgress, Masker, RunLog, mask, mask_tail};
pub use runs::{Live, RunFilter, RunRow, RunStage, RunsConfig};
pub use store::{Counters, SCHEMA};

use crate::db::now;
use crate::model::{Change, Check, CheckStatus, Decision, DecisionKind, LandPolicy, RepoRow};
use crate::places::{Asker, SHORTLY};
use crate::review::pattern::{Pattern, any_match};
use crate::settings::{CheckRule, FILE, Select, Settings};
use crate::{Code, Runner, cs_id};
use code_store::ChangesetId;
use futures::future::join_all;
use serde_json::{Value, json};
use roll_crypto::sha2::{Digest, Sha256};
use proof::{Differs, Kept, Proof};
use writes::Learned;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::warn;

/// Where a head is being checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// A change's head (paths since its merge base).
    Change,
    /// The merge queue's batch (paths since the head it's built on: every member's).
    Queue,
    /// The default branch after a landing (and bisecting it).
    Main,
}

impl Stage {
    pub fn as_str(&self) -> &'static str {
        match self {
            Stage::Change => "change",
            Stage::Queue => "queue",
            Stage::Main => "main",
        }
    }
}

fn stage_said(stage: &str) -> &'static str {
    match stage {
        "queue" => "the merge queue's batch",
        "main" => "the default branch",
        _ => "a change's head",
    }
}

/// One head to check.
pub struct Job<'a> {
    pub repo: &'a RepoRow,
    /// The repo's settings, from its default branch.
    pub settings: &'a Settings,
    pub stage: Stage,
    pub cs: ChangesetId,
    /// Whether passes and history may be read and written for it.
    pub trusted: bool,
    /// The change, at [`Stage::Change`] (its checks get `ROLL_CHANGE`).
    pub change: Option<&'a Change>,
    /// At [`Stage::Queue`]: the head the batch is built on.
    pub base: Option<ChangesetId>,
    /// Only these checks (the merge queue's); planned checks outside it are dropped.
    pub only: Option<&'a BTreeSet<String>>,
    /// Run every check, taking no substitute (no skip, reuse, tested tree or deferral): the
    /// merge queue asking whether a check runs on the default branch at all, now.
    pub probe: bool,
    /// The changes the head is for: the change's own number, a batch's (in landing order).
    pub changes: &'a [u64],
    /// A person asked for this check to run again ([`Code::ci_rerun`]): it runs, under the record
    /// already made for it.
    pub rerun: Option<Rerun<'a>>,
    /// A second look ([`look`]): a tree made to ask one question. It's recorded and charged as a
    /// run, and nothing is learned or kept from it.
    pub look: bool,
}

/// A run a person asked for ([`Job::rerun`]).
#[derive(Clone, Copy, Debug)]
pub struct Rerun<'a> {
    pub check: &'a str,
    pub by: &'a str,
    /// Its record, made when it was asked for.
    pub number: i64,
}

/// One check, decided.
struct Decided {
    check: Check,
    /// Its inputs (trusted heads only).
    key: Option<String>,
    rank: f64,
    /// Its run record.
    run: Option<i64>,
}

/// The files that differ between two trees, and how; `None`: they couldn't be read.
type Differing = Option<Arc<Vec<(String, Differs)>>>;

/// What a head's decisions read once.
struct Ctx {
    /// The root tree's git id; `None` when it couldn't be derived (then nothing is reused or kept).
    tree: Option<String>,
    specs: BTreeMap<String, String>,
    /// Paths changed (change: since its merge base; queue: since the batch's base); `None` when
    /// they can't be known in full, and then every check is affected.
    touched: Option<Vec<String>>,
    /// What the head is compared with: its merge base, or the batch's base.
    base: Option<ChangesetId>,
    since: String,
    stats: BTreeMap<String, Stats>,
    /// What differs between a kept pass's changeset and this head, once per changeset.
    differs: parking_lot::Mutex<BTreeMap<String, Differing>>,
}

/// What a check's kept passes say of a head.
enum Stands {
    /// This one holds: nothing it used differs.
    Yes(Box<Kept>),
    /// None does; why the newest doesn't, when there is one.
    No(Option<String>),
}

/// What a head's runs share.
struct Shared<'a> {
    job: &'a Job<'a>,
    /// What its decisions read (none when its roll.toml couldn't be).
    ctx: Option<&'a Ctx>,
    runner: &'a dyn Runner,
    tree: &'a crate::Tree<'a>,
    /// The head's git tree id, for its records.
    tree_id: Option<&'a str>,
    live: &'a (dyn Fn() -> bool + Sync),
    report: &'a (dyn Fn(&Check) + Sync),
    /// The prefixes a change touches, for its checks' history.
    prefixes: &'a [String],
    /// Each check's table in the tree's roll.toml (for a failure's diagnosis).
    specs: &'a BTreeMap<String, String>,
    counters: parking_lot::Mutex<Counters>,
}

fn short(cs: &str) -> String {
    cs.chars().take(15).collect()
}

fn ago(at: i64) -> String {
    let s = (now() - at).max(0);
    match s {
        0..60 => "just now".into(),
        60..7200 => format!("{} minutes ago", s / 60),
        _ => format!("{} hours ago", s / 3600),
    }
}

fn listed(paths: &[String]) -> String {
    let shown: Vec<&str> = paths.iter().take(3).map(String::as_str).collect();
    let more = if paths.len() > 3 { format!(" and {} more", paths.len() - 3) } else { String::new() };
    format!("{}{more}", shown.join(", "))
}

/// The directory or file every path `pattern` matches lies under (`crates/**` → `crates`,
/// `/Cargo.lock` → `Cargo.lock`), or `None` when it can match anywhere (`*.md`, `Cargo.lock`
/// without a leading `/`).
pub fn literal_prefix(pattern: &str) -> Option<String> {
    let raw = pattern.trim().trim_end_matches('/');
    let anchored = raw.starts_with('/') || raw.contains('/');
    if !anchored {
        return None;
    }
    let fixed: Vec<&str> = raw.trim_start_matches('/').split('/').filter(|s| !s.is_empty()).take_while(|s| !s.contains(['*', '?', '[', '\\'])).collect();
    (!fixed.is_empty()).then(|| fixed.join("/"))
}

/// A check's `roll.toml` table as kept passes name it.
fn spec_id(spec: &str) -> String {
    hex::encode(Sha256::digest(spec.as_bytes()))
}

/// Whether this answer is one roll checks: one in `one_in`, by the check and the tree.
fn audited(repo: &str, check: &str, tree: &str, one_in: u64) -> bool {
    let h = Sha256::digest(format!("roll-ci-audit\0{repo}\0{check}\0{tree}").as_bytes());
    one_in > 0 && u64::from_be_bytes(h[..8].try_into().expect("8 bytes")) % one_in == 0
}

/// `v` as JSON with every object's keys sorted: the same table always hashes the same.
fn canonical(v: &Value) -> String {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys.iter().map(|k| format!("{}:{}", Value::String((*k).clone()), canonical(&m[*k]))).collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(a) => format!("[{}]", a.iter().map(canonical).collect::<Vec<_>>().join(",")),
        other => other.to_string(),
    }
}

fn finished(name: &str, status: CheckStatus, decision: Decision) -> Check {
    let t = now();
    Check {
        name: name.into(),
        status,
        source: "runner".into(),
        url: None,
        summary: Some(decision.reason.clone()),
        started_at: Some(t),
        finished_at: Some(t),
        decision: Some(decision),
        diagnosis: None,
    }
}

fn queued(name: &str, decision: Decision) -> Check {
    Check { name: name.into(), status: CheckStatus::Queued, source: "runner".into(), url: None, summary: None, started_at: None, finished_at: None, decision: Some(decision), diagnosis: None }
}

/// Passes kept since this process started: every [`PRUNE_EVERY`]th prunes its check's.
static KEPT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const PRUNE_EVERY: u64 = 32;
/// Passes a check keeps of each class (landing, change).
const KEEP_PASSES: usize = 256;

/// How another git host (GitLab, Gitea/Forgejo, Bitbucket, Azure DevOps) shows one of roll's
/// checks on a commit, and what it says instead of the check's summary. Their statuses have no
/// "skipped": a check is a success only when it's satisfied (it passed, or its paths didn't
/// change, or a change removed it); a deferred one is pending, saying which stage runs it;
/// anything else that didn't pass (blocked by a need, no longer declared, unrunnable) fails, and
/// one roll couldn't run is the host's "error".
pub fn host_state(check: &Check) -> (code_forge::CommitState, Option<String>) {
    use code_forge::CommitState::*;
    let deferred = check.decision.as_ref().filter(|d| d.kind == DecisionKind::Deferred);
    match check.status {
        CheckStatus::Queued | CheckStatus::Running => (Pending, None),
        _ if check.satisfied() => (Success, None),
        CheckStatus::Skipped if deferred.is_some() => {
            let to = if deferred.and_then(|d| d.stage.as_deref()) == Some("queue") { "the merge queue" } else { "the post-merge run" };
            (Pending, Some(format!("{}: deferred to {to}, which runs it", check.name)))
        }
        _ if check.errored() => (Error, None),
        CheckStatus::Cancelled => (Error, None),
        _ => (Failure, None),
    }
}

/// What roll CI says of a landed head of the default branch (its post-merge run), for a product
/// that waits on it (roll apps' `wait_for_ci`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Landed {
    /// roll runs no checks on it: no runner here, or the default branch declares none.
    None,
    Pending,
    /// Not decided, and why: it has no post-merge run of its own (a batch's member under its
    /// tip, or a landing a newer one replaced in the run's queue), and the checked head that
    /// contains it failed. A later head that passes decides it.
    Held(String),
    Passed,
    /// Passed as part of a later checked head that contains it (the git commit named): its own tree
    /// never ran its checks, so that head is what goes out.
    Covered(String),
    /// The check that didn't pass.
    Failed(String),
}

/// How many of the newest post-merge records [`Code::landed_ci`] reads for a landing with none
/// of its own.
const COVERING_RUNS: i64 = 200;

impl Code {
    /// roll CI's verdict on `rev` (a commit or changeset of `r`) from the post-merge run's records.
    /// Each check's newest record counts (a retry or a person's rerun replaces it). A check roll
    /// itself couldn't run is pending (its run is tried again). Anything else that didn't pass
    /// fails it, as it counts against the default branch.
    ///
    /// Post-merge runs check the branch's head and coalesce, so a landing can have no run of its
    /// own: a batch's member under its tip, or a landing a newer one replaced while a run was
    /// going (or while roll retried a check it couldn't run). Such a landing is decided by the heads
    /// checked after it that contain it, among the newest [`COVERING_RUNS`] records, each judged by
    /// all of its own records: covered by the first that passed (that head is what deploys), held
    /// while they failed, pending until one is decided.
    pub async fn landed_ci(&self, r: &RepoRow, rev: &str) -> crate::Result<Landed> {
        if self.runner.read().is_none() || self.settings(r).await.declared_checks.is_empty() {
            return Ok(Landed::None);
        }
        let cs = self.store.resolve(&r.id, rev.trim())?.ok_or_else(|| crate::Error::NotFound(format!("commit {rev}")))?;
        let main = || RunFilter { stage: Some(Stage::Main.as_str().into()), limit: COVERING_RUNS, ..Default::default() };
        let own = self.db.ci_runs(&r.id, &RunFilter { changeset: Some(cs_id(&cs)), ..main() })?;
        if !own.is_empty() {
            let verdict = main_verdict(&own);
            // Pending with nothing queued or running: only checks roll couldn't run, whose retry a
            // newer landing replaced. The heads after it decide, as for a landing with no records.
            let going = own.iter().any(|row| matches!(row.status.as_str(), "queued" | "running"));
            if verdict != Landed::Pending || going {
                return Ok(verdict);
            }
        }
        // The heads checked since, oldest first, as far as the newest records reach.
        let rows = self.db.ci_runs(&r.id, &main())?;
        let mut heads: Vec<&str> = Vec::new();
        for row in rows.iter().rev() {
            if !heads.contains(&row.changeset.as_str()) {
                heads.push(&row.changeset);
            }
        }
        let mut held = None;
        for head in heads {
            let Ok(id) = head.parse::<ChangesetId>() else { continue };
            if !self.store.is_ancestor(&r.id, &cs, &id).unwrap_or(false) {
                continue;
            }
            if id == cs {
                continue;
            }
            // Judged by its own records, never the window's slice of them: the oldest head in
            // the window can have some of its checks past its edge.
            let of = self.db.ci_runs(&r.id, &RunFilter { changeset: Some(head.to_string()), ..main() })?;
            match main_verdict(&of) {
                Landed::Passed => return Ok(Landed::Covered(self.store.derive_git(&r.id, &id)?.0.hex())),
                Landed::Failed(check) => {
                    held = Some(format!("it has no post-merge run of its own, and the head checked with it ({}) failed {check}", &id.hex()[..12]));
                }
                _ => {}
            }
        }
        Ok(held.map_or(Landed::Pending, Landed::Held))
    }
}

/// One head's verdict from its post-merge records (any order; each check's newest counts).
fn main_verdict(rows: &[RunRow]) -> Landed {
    let mut newest: BTreeMap<&str, &RunRow> = BTreeMap::new();
    for row in rows {
        let kept = newest.entry(row.check.as_str()).or_insert(row);
        if row.number > kept.number {
            *kept = row;
        }
    }
    if newest.is_empty() {
        return Landed::Pending;
    }
    let mut pending = false;
    for (name, row) in newest {
        match row.status.as_str() {
            "queued" | "running" => pending = true,
            "success" => {}
            "skipped" if matches!(row.decision.as_str(), "skipped" | "removed") => {}
            _ if row.whose.as_deref() == Some("roll") => pending = true,
            _ => return Landed::Failed(name.to_string()),
        }
    }
    if pending { Landed::Pending } else { Landed::Passed }
}

/// The keys of a check's table `about` covers; `None`: the whole table.
fn about_keys(about: crate::About) -> Option<&'static [&'static str]> {
    match about {
        crate::About::Image => Some(&["image"]),
        crate::About::Secrets => Some(&["secrets"]),
        crate::About::Size => Some(&["memory", "cpus"]),
        crate::About::Table => None,
    }
}

/// A run the runner couldn't do, as it reported it ([`crate::RunOutcome::CouldntRun`]): whose
/// side it saw, and what part of the check's table it was about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CouldntRun {
    pub cause: crate::Cause,
    pub about: Option<crate::About>,
}

/// Whether a check's table (its canonical JSON, as [`Ctx::specs`] keeps it) says it runs on the
/// change's preview (`preview = true`; docs/previews.md, "Your own tests on the preview"). The
/// tree's own table says it, as its own `image` and `run` are what a run of it runs.
pub fn on_preview(table: &str) -> bool {
    serde_json::from_str::<Value>(table).is_ok_and(|t| t.get("preview").and_then(Value::as_bool) == Some(true))
}

/// A check table's keys that only roll CI's decisions read (`paths`, `needs`, `reuse`): changing
/// them changes nothing a runner is asked for.
const DECISION_KEYS: [&str; 3] = ["paths", "needs", "reuse"];

/// Whose a run that couldn't happen is. The runner reports facts; blame is decided here, against
/// the default branch's table: a `Spec` outcome about a part of the check's table the tree has
/// exactly as the default branch has it (an expired registry credential, an upstream image
/// deleted, a secrets environment someone else removed) isn't the tree's doing, so it's roll's to
/// retry and show. Only a part the tree changed, or a check the default branch doesn't have, is
/// the tree's failure. `tree` and `main`: the check's table in each (`None`: not there).
pub fn blame(c: CouldntRun, tree: Option<&toml::Table>, main: Option<&toml::Table>) -> crate::Cause {
    use crate::Cause::{Roll, Spec};
    if c.cause == Roll {
        return Roll;
    }
    let (Some(t), Some(m)) = (tree, main) else { return Spec };
    let same = match c.about.and_then(about_keys) {
        Some(keys) => keys.iter().all(|k| t.get(*k) == m.get(*k)),
        None => {
            let run = |x: &toml::Table| x.iter().filter(|(k, _)| !DECISION_KEYS.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect::<BTreeMap<_, _>>();
            run(t) == run(m)
        }
    };
    if same { Roll } else { Spec }
}

/// Why the runner couldn't run the check at all, when it couldn't (its `outcome`; an `Err` from
/// `run` is the caller's, and roll's side).
fn couldnt_run(ran: &crate::Ran) -> Option<CouldntRun> {
    match ran.outcome {
        crate::RunOutcome::Ran => None,
        crate::RunOutcome::CouldntRun { cause, about } => Some(CouldntRun { cause, about }),
    }
}

/// `GET …/ci`'s unmatched-patterns list, per repo and default-branch head.
type UnmatchedCache = parking_lot::Mutex<std::collections::HashMap<(String, ChangesetId), std::sync::Arc<Vec<String>>>>;
static UNMATCHED: std::sync::LazyLock<UnmatchedCache> = std::sync::LazyLock::new(Default::default);
/// Pattern-by-file matches one listing may do before it says it was cut short.
const UNMATCHED_BUDGET: usize = 2_000_000;

/// The largest `roll.toml` read (as the runner's parser).
const ROLL_TOML_BYTES: u64 = 64 << 10;
/// Why an audit is free.
const AUDIT_FREE: &str = "roll ran it to check its own answer, that nothing it uses changed: roll's cost";
/// Why a probe is free.
const PROBE_FREE: &str = "roll ran it to ask whether it runs at all (a probe of the base): roll's cost";
/// How long a run a person stopped may take to stop its job and keep what it printed up to then
/// (a runner that watches [`RunLog::stopping`]; the pool's Docker runs read on for up to 10 s).
const STOP_GRACE: Duration = Duration::from_secs(20);

/// A tree's `roll.toml`, as the store holds it.
pub enum RollTomlAt {
    None,
    Text(String),
    /// Why roll can't read it: a symlink or a directory, too big, not UTF-8.
    Unreadable(String),
}

/// How often roll tries again when it couldn't run a check itself (its runner, an image pull):
/// `attempts` tries, `first` apart and doubling, then a probe every `probe` until a run works.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Retry {
    pub first: std::time::Duration,
    pub attempts: u32,
    pub probe: std::time::Duration,
}

impl Default for Retry {
    fn default() -> Self {
        Retry { first: std::time::Duration::from_secs(5), attempts: 5, probe: std::time::Duration::from_secs(120) }
    }
}

impl Retry {
    /// How long to wait before attempt `n` (from 1); past the bound, the probe interval.
    pub fn wait(&self, n: u32) -> std::time::Duration {
        if n > self.attempts { self.probe } else { (self.first * 2u32.saturating_pow(n.saturating_sub(1))).min(self.probe) }
    }
}

/// roll couldn't run a check itself, for a repo's merge queue or its default branch: shown on
/// the queue, the repo's CI view and each waiting change, never blamed on a change.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Trouble {
    /// `queue` or `main`.
    pub scope: &'static str,
    /// `retrying` while within the bound, then `stalled` (probing until a run works).
    pub state: &'static str,
    pub check: String,
    pub attempt: u32,
    pub of: u32,
    pub why: String,
    pub since: i64,
    /// The queue's: the numbers of the changes in the batch it couldn't test, in landing order.
    pub changes: Vec<u64>,
}

impl Trouble {
    pub fn said(&self) -> String {
        let batch = match self.changes.as_slice() {
            [] => String::new(),
            [n] => format!(" for change #{n}"),
            ns => format!(" for changes {}", ns.iter().map(|n| format!("#{n}")).collect::<Vec<_>>().join(", ")),
        };
        match self.state {
            "retrying" => format!("retrying: roll couldn't run {}{batch}, attempt {} of {} ({})", self.check, self.attempt, self.of, self.why),
            _ => format!("stalled: roll couldn't run {}{batch} after {} attempts ({}); it tries again on its own", self.check, self.of, self.why),
        }
    }

    /// As the API shows it.
    pub fn view(&self) -> Value {
        json!({ "scope": self.scope, "state": self.state, "check": self.check, "attempt": self.attempt, "of": self.of, "why": self.why, "since": self.since, "changes": self.changes, "said": self.said() })
    }
}

/// A run's record and log while the run goes: dropped before the run ended (the merge queue's
/// timeout, a stopped queue drop the whole head's future), the record says it was stopped, the
/// log keeps what came, and the time its job had is charged.
struct Unfinished {
    code: std::sync::Arc<Code>,
    repo: String,
    check: String,
    number: i64,
    log: RunLog,
    owner: String,
    name: String,
    probe: bool,
    armed: bool,
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let (code, repo, check, number, log, owner, name, probe) = (self.code.clone(), self.repo.clone(), self.check.clone(), self.number, self.log.clone(), self.owner.clone(), self.name.clone(), self.probe);
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return };
        rt.spawn(async move {
            let charge = code.ci_stopped_charge(&log, probe);
            let progress = log.finish().await;
            let fin = runs::Finished {
                status: Some(CheckStatus::Cancelled),
                outcome: "cancelled".into(),
                summary: Some("stopped before it ended: roll stopped waiting for it (the merge queue's timeout, or its queue stopped)".into()),
                log: progress,
                log_short: log.short_why(),
                charge,
                stopped_by: Some("roll".into()),
                ..Default::default()
            };
            if let Err(e) = code.db.finish_ci_run(&repo, number, &check, &fin, &code.ci_usage_of(&owner, &name)) {
                warn!(repo = %repo, run = number, error = %e, "finishing a stopped CI run's record");
            }
            log.ended();
            code.ci_live.remove(&repo, number);
        });
    }
}

fn decision(kind: DecisionKind, reason: String) -> Decision {
    Decision { kind, reason, from: None, stage: None, retried: false, errored: false, unrunnable: false, run: None, from_run: None, from_runner: None, used: None, audit: false }
}

impl Code {
    /// `cs`'s `roll.toml`: the one reader every part of roll uses (the settings, CI's decisions,
    /// the runner's plan), so they agree on what a readable file is. A file, executable or not;
    /// never a symlink; its size checked before it's read (a pushed tree is hostile); UTF-8.
    pub async fn roll_toml_at(&self, repo: &str, cs: &ChangesetId) -> anyhow::Result<RollTomlAt> {
        let Some(e) = self.store.entry(repo, cs, FILE)? else { return Ok(RollTomlAt::None) };
        if !matches!(e.file_mode(), Some(code_store::Mode::Regular | code_store::Mode::Executable)) {
            return Ok(RollTomlAt::Unreadable(format!("{FILE} must be a file (not a symlink or a directory)")));
        }
        // A blob the tree names but the store has no row for is the store's failure (roll's,
        // retried, never kept), not the tree's.
        let size = self.store.blob_size(repo, &e.oid)?.ok_or_else(|| anyhow::anyhow!("{FILE}'s blob {} has no row in the store", e.oid.hex()))?;
        if size > ROLL_TOML_BYTES {
            return Ok(RollTomlAt::Unreadable(format!("{FILE} is larger than {} KiB", ROLL_TOML_BYTES >> 10)));
        }
        Ok(match self.store.read_file(repo, cs, FILE).await? {
            Some(f) => match String::from_utf8(f.data.to_vec()) {
                Ok(t) => RollTomlAt::Text(t),
                Err(_) => RollTomlAt::Unreadable(format!("{FILE} isn't valid UTF-8")),
            },
            None => RollTomlAt::None,
        })
    }

    /// What roll couldn't run lately in a repo (`queue` or `main`).
    pub fn ci_trouble(&self, repo: &str) -> Vec<Trouble> {
        self.ci_troubles.lock().iter().filter(|((r, _), _)| r == repo).map(|(_, t)| t.clone()).collect()
    }

    /// Set (or, with `None`, clear) what roll couldn't run for a repo's `scope`. It lives with
    /// this node's worker for the repo: cleared when the worker goes idle or the repo moves.
    pub fn set_ci_trouble(&self, repo: &str, scope: &'static str, t: Option<Trouble>) {
        let mut map = self.ci_troubles.lock();
        match t {
            Some(t) => {
                map.insert((repo.to_string(), scope), t);
            }
            None => {
                map.remove(&(repo.to_string(), scope));
            }
        }
    }

    /// Decide, then run what must run, for one head: `report` hears every check as it's decided,
    /// starts and finishes; `live` says whether the head still matters (a change revised while
    /// its checks waited). Returns every check's final state (a broken `roll.toml` as a failed
    /// check). Without a `roll.toml` in the tree, nothing.
    pub async fn ci_check(&self, job: &Job<'_>, runner: &dyn Runner, live: &(dyn Fn() -> bool + Sync), report: &(dyn Fn(&Check) + Sync)) -> anyhow::Result<Vec<Check>> {
        let repo = &job.repo.id;
        let text = match self.roll_toml_at(repo, &job.cs).await? {
            RollTomlAt::None => {
                self.ci_moved_on(job, &[]);
                return Ok(Vec::new());
            }
            RollTomlAt::Text(t) => Some(t),
            RollTomlAt::Unreadable(_) => None,
        };
        // The checks the tree declares, with their tables, when its roll.toml is one the runner
        // takes; otherwise the runner's plan says what's wrong with it.
        let table: Option<toml::Table> = text.as_deref().filter(|t| runner.validate(t).is_none()).and_then(|t| t.parse::<toml::Table>().ok());
        let mut decided: BTreeMap<String, Decided> = BTreeMap::new();
        let mut stats = BTreeMap::new();
        let mut prefixes = Vec::new();
        let mut specs = BTreeMap::new();
        let mut tree_id = None;
        let mut read = None;
        if let Some(table) = &table {
            let checks = table.get("checks").and_then(|c| c.as_table()).cloned().unwrap_or_default();
            let tables = checks.iter().map(|(n, t)| (n.clone(), canonical(&serde_json::to_value(t).unwrap_or(Value::Null)))).collect();
            let ctx = self.ci_context(job, tables);
            for name in checks.keys().filter(|n| job.only.is_none_or(|o| o.contains(*n))) {
                // A check on the change's preview is never probed: the default branch has none.
                let d = if job.probe && !ctx.specs.get(name).is_some_and(|s| on_preview(s)) {
                    Decided { check: queued(name, decision(DecisionKind::Run, format!("runs: does it run on {} at all?", job.repo.default_branch))), key: None, rank: 0.0, run: None }
                } else {
                    self.decide(job, &ctx, name)
                };
                decided.insert(name.clone(), d);
            }
            if job.stage == Stage::Change {
                prefixes = history::prefixes_of(ctx.touched.as_deref().unwrap_or_default());
            }
            stats = ctx.stats.clone();
            specs = ctx.specs.clone();
            tree_id = ctx.tree.clone();
            read = Some(ctx);
        }
        let mut counters = Counters::default();
        if !decided.is_empty() && decided.values().all(|d| d.check.status != CheckStatus::Queued) {
            // Every check is settled: the runner isn't asked at all.
            self.ci_moved_on(job, &[]);
            let mut settled: Vec<Decided> = decided.into_values().collect();
            self.ci_record(job, tree_id.as_deref(), &mut settled);
            let mut out = Vec::new();
            for d in settled {
                report(&d.check);
                self.ci_settled(job, &d, &stats, &mut counters);
                out.push(d.check);
            }
            self.ci_count(job, &counters);
            return Ok(out);
        }
        // The runner's class follows the stage: a change's head, or what decides a landing.
        let class = if job.stage == Stage::Change { crate::Stage::Change } else { crate::Stage::Landing };
        let tree = crate::Tree { code: self, repo, cs: job.cs, stage: class, trusted: job.trusted };
        let plan = runner.plan(job.repo, &tree).await?;
        let mut out = Vec::new();
        let mut runs = Vec::new();
        let mut settled = Vec::new();
        for k in plan {
            if k.status != CheckStatus::Queued {
                report(&k);
                out.push(k);
                continue;
            }
            if job.only.is_some_and(|o| !o.contains(&k.name)) {
                continue;
            }
            match decided.remove(&k.name) {
                Some(d) if d.check.status == CheckStatus::Queued => runs.push(d),
                Some(d) => settled.push(d),
                None => runs.push(Decided { check: queued(&k.name, decision(DecisionKind::Run, "runs: the runner planned it".into())), key: None, rank: 0.0, run: None }),
            }
        }
        self.ci_moved_on(job, &runs);
        // Likely and quick failures first: the runner's slots are taken in this order.
        runs.sort_by(|a, b| b.rank.total_cmp(&a.rank).then_with(|| a.check.name.cmp(&b.check.name)));
        // Every decision is a record before anything is reported or run.
        self.ci_record(job, tree_id.as_deref(), &mut settled);
        self.ci_record(job, tree_id.as_deref(), &mut runs);
        for d in settled {
            report(&d.check);
            self.ci_settled(job, &d, &stats, &mut counters);
            out.push(d.check);
        }
        for d in &runs {
            report(&d.check);
        }
        // `needs` only waits for checks that run here: one settled (skipped, reused, deferred)
        // or not planned has nothing to wait for.
        let names: BTreeSet<String> = runs.iter().map(|d| d.check.name.clone()).collect();
        // Finished runs: name → passed.
        let (tx, rx) = tokio::sync::watch::channel(BTreeMap::<String, bool>::new());
        let shared = Shared { job, ctx: read.as_ref(), runner, tree: &tree, tree_id: tree_id.as_deref(), live, report, prefixes: &prefixes, specs: &specs, counters: parking_lot::Mutex::new(counters) };
        let futs = runs.into_iter().map(|d| {
            let (tx, mut rx, names, stats, shared) = (&tx, rx.clone(), &names, &stats, &shared);
            async move {
                let name = d.check.name.clone();
                let needs: Vec<String> = job.settings.ci.checks.get(&name).map(|r| r.needs.iter().filter(|n| names.contains(*n)).cloned().collect()).unwrap_or_default();
                let done = rx.wait_for(|m| needs.iter().all(|n| m.contains_key(n))).await.map(|m| m.clone()).unwrap_or_default();
                // Only a change's head blocks on a failed need: where a landing is decided, `needs`
                // orders the checks and the dependent one still runs.
                let blocked = if job.stage == Stage::Change { needs.iter().find(|n| done.get(*n) == Some(&false)) } else { None };
                let result = match blocked {
                    Some(n) => {
                        let mut dec = decision(DecisionKind::Blocked, format!("not run: it needs {n}, which didn't pass"));
                        dec.run = d.run.map(|r| r as u64);
                        let k = finished(&name, CheckStatus::Skipped, dec);
                        if let Some(number) = d.run {
                            self.ci_end_unrun(job, number, &k);
                        }
                        report(&k);
                        shared.counters.lock().skipped += 1;
                        k
                    }
                    None => self.ci_run(shared, d, stats.get(&name)).await,
                };
                tx.send_modify(|m| {
                    m.insert(name, result.status == CheckStatus::Success);
                });
                result
            }
        });
        out.extend(join_all(futs).await);
        let counters = shared.counters.into_inner();
        self.ci_count(job, &counters);
        Ok(out)
    }

    /// Run one check (and once more when it failed and its history says it's flaky), then keep
    /// what it says: history, a pass to reuse, the default branch's last pass.
    async fn ci_run(&self, shared: &Shared<'_>, d: Decided, stats: Option<&Stats>) -> Check {
        let Shared { job, live, report, prefixes, specs, ref counters, .. } = *shared;
        let k = d.check;
        // The same check is running on the same inputs for another head: its pass will stand for
        // this one, so it isn't run twice. When it doesn't pass, this one runs.
        let mut _claim = None;
        if let Some(key) = d.key.as_deref().filter(|_| self.ci_would_keep(job, &k)) {
            match self.ci_live.claim(&job.repo.id, &k.name, key) {
                Ok(c) => _claim = Some(c),
                Err(mut going) if job.stage == Stage::Change => {
                    let _ = going.changed().await;
                    if let Some(k) = self.ci_joined(shared, &k.name, d.run) {
                        report(&k);
                        return k;
                    }
                }
                Err(_) => {}
            }
        }
        // Revised or landed while it waited: this head doesn't matter any more.
        if !live() {
            let k = Check { status: CheckStatus::Cancelled, summary: Some("not run: the change moved on before it started".into()), ..k };
            if let Some(number) = d.run {
                self.ci_end_unrun(job, number, &k);
            }
            return k;
        }
        let (mut done, ms, mut ran_on, used) = self.ci_attempt(shared, k.clone(), d.run, d.key.as_deref()).await;
        counters.lock().ran += 1;
        if done.status == CheckStatus::Cancelled || done.errored() || done.decision.as_ref().is_some_and(|d| d.unrunnable) {
            // Nothing to learn, retry or keep: someone stopped it, roll's runner failed, or the
            // check couldn't run for what its roll.toml asks; none is the check's own result.
            report(&done);
            return done;
        }
        if job.look {
            report(&done);
            return done;
        }
        self.ci_learn(job, &done, ms, prefixes, d.key.as_deref());
        let landing = job.stage != Stage::Change;
        // A tree with an untrusted member is never retried: its runs are no evidence of
        // anything, and nothing of its own may be counted for the repo's trusted runs.
        if done.status == CheckStatus::Failure
            && job.trusted
            && live()
            && let Some(s) = stats
            && let Some(why) = s.flaky(landing)
        {
            if let Some(since) = s.hid_too_often(landing, now()) {
                // Retries have hidden too many failures lately: it fails, and says so.
                let line = format!("flaky: {} retries hid failures since {}, so it isn't retried any more: fix it", history::HIDE_MAX, ago(since));
                done.summary = Some(match done.summary.as_deref() {
                    Some(t) if !t.is_empty() => format!("{line}\n\n{t}"),
                    _ => line,
                });
            } else {
                // The retry is a run of its own, with its own record.
                let first = d.run;
                let mut retry = k.clone();
                let number = first.and_then(|f| {
                    let mut one = vec![Decided { check: retry.clone(), key: None, rank: 0.0, run: None }];
                    self.ci_record_as(job, shared.tree_id, &mut one, Some(f), Some(format!("retried: it failed and its history says it's flaky ({why})")));
                    one.pop().and_then(|d| d.run)
                });
                if let Some(dec) = retry.decision.as_mut() {
                    dec.run = number.map(|n| n as u64);
                }
                let (again, ms, again_on, _) = self.ci_attempt(shared, retry, number, d.key.as_deref()).await;
                ran_on = again_on;
                {
                    let mut n = counters.lock();
                    n.ran += 1;
                    n.retried += 1;
                }
                if again.status == CheckStatus::Cancelled {
                    report(&again);
                    return again;
                }
                // The retry's own pass isn't evidence of flakiness (no inputs given), or a check
                // would turn flaky on its own retries; a retry that hid a failure is counted.
                self.ci_learn(job, &again, ms, prefixes, None);
                if again.status == CheckStatus::Success {
                    self.ci_hid(job, &again.name);
                }
                let line = if again.status == CheckStatus::Success {
                    format!("flaky: it failed, then passed on a retry ({why})")
                } else {
                    format!("failed twice: retried once because {why}")
                };
                let mut dec = again.decision.clone().unwrap_or_else(|| decision(DecisionKind::Run, String::new()));
                dec.retried = true;
                dec.reason = format!("{}; {line}", dec.reason);
                // Both runs' output, the retry's first, each tail bounded to fit the summary.
                let tail = |t: Option<&str>| -> String {
                    let t = t.unwrap_or("");
                    let n = t.chars().count();
                    t.chars().skip(n.saturating_sub(1700)).collect()
                };
                let runs_said = match (number, first) {
                    (Some(n), Some(f)) => format!(" (runs {f} and {n})"),
                    _ => String::new(),
                };
                let summary = format!("{line}{runs_said}\n\nThe retry:\n{}\n\nThe first run:\n{}", tail(again.summary.as_deref()), tail(done.summary.as_deref()));
                done = Check { summary: Some(summary), decision: Some(dec), ..again };
            }
        }
        let retried = done.decision.as_ref().is_some_and(|d| d.retried);
        // Someone who asked for it again and saw it fail may have found what a pass missed.
        let mut disproved = job.trusted && done.status == CheckStatus::Failure && job.rerun.is_some_and(|r| r.check == done.name);
        if done.decision.as_ref().is_some_and(|d| d.audit) {
            // roll's answer, checked: a pass that shouldn't have stood is counted, and none of the
            // check's stands any more. Its own flakiness counts against roll here: better too
            // many than too few.
            let wrong = done.status == CheckStatus::Failure || retried;
            {
                let mut n = counters.lock();
                n.audited += 1;
                n.audit_wrong += wrong as u64;
            }
            disproved = wrong;
        }
        if disproved && let Err(e) = self.db.distrust_ci_proofs(&job.repo.id, &done.name) {
            warn!(repo = %job.repo.id, check = %done.name, error = %e, "forgetting passes that shouldn't have stood");
        }
        if done.status == CheckStatus::Success
            && !retried
            && job.trusted
            && let (Some(run), Some(used)) = (d.run, used)
        {
            let standing = d.key.is_some() && job.settings.ci.checks.get(&done.name).is_some_and(|r| r.reuse);
            self.ci_keep_proof(job, &done.name, specs.get(&done.name).map(String::as_str).unwrap_or(""), run, standing, used, ran_on.as_ref().map(|r| r.id.clone())).await;
        }
        // Once what it used is kept: whoever reads the receipt because it ended finds it.
        report(&done);
        // A failure of a trusted change's head: a model's read of it, when the owner wants one.
        if done.status == CheckStatus::Failure
            && job.trusted
            && let Some(c) = job.change
        {
            self.ci_explain_later(job.repo, c, job.cs, &done, specs.get(&done.name).cloned().unwrap_or_default());
        }
        // A clean pass of a check the default branch knows may stand for the same inputs later.
        if done.status == CheckStatus::Success
            && let Some(key) = d.key.as_deref()
            && let Some(rule) = job.settings.ci.checks.get(&done.name)
        {
            // A pass that needed a retry stands for nothing: not reused, not main's last pass.
            if !retried {
                let on = ran_on.as_ref().map(|r| r.id.as_str());
                if rule.reuse {
                    self.ci_keep_pass(job, &done.name, key, d.run, on);
                }
                self.ci_main_pass(job, &done.name, key, on);
            }
        }
        done
    }

    /// Whether a pass of this run stands for another head with the same inputs ([`Code::ci_run`]
    /// keeps it, [`Code::decide`] takes it).
    fn ci_would_keep(&self, job: &Job<'_>, k: &Check) -> bool {
        let asked = job.look || job.probe || job.rerun.is_some_and(|r| r.check == k.name) || k.decision.as_ref().is_some_and(|d| d.audit);
        job.trusted && !asked && job.settings.ci.checks.get(&k.name).is_some_and(|r| r.reuse)
    }

    /// The run this one waited for ended: its pass, standing for this head, when it passed.
    fn ci_joined(&self, shared: &Shared<'_>, name: &str, number: Option<i64>) -> Option<Check> {
        let job = shared.job;
        let mut d = self.decide(job, shared.ctx?, name);
        if d.check.status != CheckStatus::Success {
            return None;
        }
        if let Some(n) = number {
            // Cancelled while it waited: that's what it came to.
            if self.db.ci_run(&job.repo.id, n).ok().flatten().is_none_or(|r| r.status != "queued") {
                return None;
            }
            if let Some(dec) = d.check.decision.as_mut() {
                dec.run = Some(n as u64);
            }
            self.ci_end_unrun(job, n, &d.check);
        }
        self.ci_settled(job, &d, &shared.ctx?.stats, &mut shared.counters.lock());
        Some(d.check)
    }

    /// A change's checks are decided at its new head: what still runs for an older one stops,
    /// unless a check here (`runs`) waits for its pass.
    fn ci_moved_on(&self, job: &Job<'_>, runs: &[Decided]) {
        let Some(c) = job.change.filter(|_| job.stage == Stage::Change && !job.probe && !job.look && job.only.is_none() && job.rerun.is_none()) else { return };
        let wanted = runs.iter().filter(|d| self.ci_would_keep(job, &d.check)).filter_map(|d| Some((d.check.name.as_str(), d.key.as_deref()?))).collect();
        self.ci_live.moved_on(&job.repo.id, &c.id, Some(&job.cs), &wanted);
    }

    /// A change was closed: what runs for it stops.
    pub fn ci_closed(&self, repo: &str, change: &str) {
        self.ci_live.moved_on(repo, change, None, &Default::default());
    }

    /// One run of a check, under its record (`number`; none when it couldn't be made): its log
    /// written as it comes, stoppable by a person while it goes (a change's), and its end, how it
    /// ran and what it cost written when it ends. Returns the check as it ended, the check's own
    /// run time (for its history), and what it used when it was watched.
    async fn ci_attempt(&self, shared: &Shared<'_>, k: Check, number: Option<i64>, key: Option<&str>) -> (Check, u64, Option<crate::RanOn>, Option<ci_watch::Report>) {
        let Shared { job, runner, tree, report, .. } = *shared;
        let repo = &job.repo.id;
        report(&Check { status: CheckStatus::Running, started_at: Some(now()), ..k.clone() });
        let t0 = Instant::now();
        let (log, mut stop, guard) = match (number, self.me.upgrade()) {
            (Some(n), Some(code)) => {
                let log = RunLog::start(&code, repo, n);
                // Only a change's own runs are a person's to stop: a check the merge queue runs on
                // a change's head for it (owed, `change` none) stops with the queue.
                let of = job.change.filter(|_| job.stage == Stage::Change && !job.probe).map(|c| runs::RunOf {
                    change: c.id.clone(),
                    head: job.cs,
                    check: k.name.clone(),
                    key: key.filter(|_| self.ci_would_keep(job, &k)).map(str::to_string),
                });
                // Live before its record says it runs: a follower that sees it running finds it.
                let stop = self.ci_live.add(repo, n, log.clone(), of);
                match self.db.start_ci_run(repo, n, &self.node_name()) {
                    // Someone cancelled it while it waited: it never starts.
                    Ok(false) => {
                        log.finish().await;
                        self.ci_live.remove(repo, n);
                        let by = self.db.ci_run(repo, n).ok().flatten().and_then(|r| r.stopped_by).unwrap_or_default();
                        return (Check { status: CheckStatus::Cancelled, summary: Some(format!("cancelled by {by} before it started")), finished_at: Some(now()), ..k }, 0, None, None);
                    }
                    Ok(true) => {}
                    Err(e) => warn!(repo = %repo, run = n, error = %e, "starting a CI run's record"),
                }
                let guard = Unfinished { code, repo: repo.clone(), check: k.name.clone(), number: n, log: log.clone(), owner: job.repo.owner_id.clone(), name: job.repo.full_name(), probe: job.probe, armed: true };
                (log, Some(stop), Some(guard))
            }
            _ => (RunLog::discard(), None, None),
        };
        // History keeps the check's own run time when the runner measured it (not the wait
        // for room or the sync, which say nothing of the check).
        // A person stopping it: who. Nothing else ends this wait.
        let stopped = async {
            match stop.as_mut() {
                Some(rx) => {
                    let by = rx.wait_for(|by| by.is_some()).await.map(|by| by.clone().unwrap_or_default());
                    match by {
                        Ok(by) => by,
                        Err(_) => std::future::pending().await,
                    }
                }
                None => std::future::pending().await,
            }
        };
        // Boxed so that dropping it drops the runner's future there and then.
        let mut run = Box::pin(runner.run(job.repo, job.change, tree, &k, &log));
        let got = tokio::select! {
            r = &mut run => Ok(r),
            by = stopped => Err(by),
        };
        // A stopped run is charged for the time its job had, read before the log's last write.
        let stopped_charge = got.is_err().then(|| self.ci_stopped_charge(&log, job.probe));
        // A runner that watches for a stop kills its job and keeps what it printed up to then
        // before it returns; any other is dropped (which removes what it made) at once.
        if got.is_err() && log.stop() {
            let _ = tokio::time::timeout(STOP_GRACE, &mut run).await;
        }
        drop(run);
        let mut got = got;
        let used = got.as_mut().ok().and_then(|r| r.as_mut().ok()).and_then(|r| r.used.take());
        let progress = log.finish().await;
        let ran_on = got.as_ref().ok().and_then(|r| r.as_ref().ok()).and_then(|r| r.runner.clone());
        let (done, ms, fin) = match got {
            // A person stopped it: the runner's future is dropped, which removes its container and
            // gives its room back.
            Err(by) => {
                let line = format!("cancelled by {by}");
                let done = Check { status: CheckStatus::Cancelled, summary: Some(line.clone()), finished_at: Some(now()), ..k.clone() };
                let fin = runs::Finished {
                    status: Some(CheckStatus::Cancelled),
                    outcome: "cancelled".into(),
                    summary: Some(line),
                    log: progress,
                    log_short: log.short_why(),
                    charge: stopped_charge.unwrap_or_default(),
                    stopped_by: Some(by),
                    ..Default::default()
                };
                (done, t0.elapsed().as_millis() as u64, fin)
            }
            Ok(Ok(ran)) => {
                let ms = ran.timings.as_ref().map_or(t0.elapsed(), |t| t.run).as_millis() as u64;
                let reported = couldnt_run(&ran);
                // roll's own inability to run it (the runner, an image pull, its secrets) is
                // marked `errored` and said so: it isn't the check's result.
                let cause = match reported {
                    Some(c) if c.cause == crate::Cause::Spec => Some(self.ci_blame(job, &k.name, c).await),
                    c => c.map(|c| c.cause),
                };
                let done = self.ci_judged(&k, ran.check.clone(), reported.map(|c| c.cause), cause);
                let mut fin = self.ci_finished(job, &ran, &done, reported, cause, progress);
                fin.log_short = log.short_why();
                (done, ms, fin)
            }
            Ok(Err(e)) => {
                // An error may quote what the check's environment holds.
                let summary = log.mask_text(&format!("{e:#}"));
                let raw = Check { status: CheckStatus::Failure, summary: Some(summary), finished_at: Some(now()), ..k.clone() };
                let done = self.ci_judged(&k, raw, Some(crate::Cause::Roll), Some(crate::Cause::Roll));
                let fin = runs::Finished {
                    status: Some(CheckStatus::Failure),
                    outcome: "couldnt_run".into(),
                    whose: Some("roll"),
                    summary: done.summary.clone(),
                    log: progress,
                    log_short: log.short_why(),
                    charge: runs::Charge::free(runs::Free::Roll, "roll couldn't run it: roll's failure isn't charged"),
                    ..Default::default()
                };
                (done, t0.elapsed().as_millis() as u64, fin)
            }
        };
        if let Some(mut g) = guard {
            g.armed = false;
            let name = job.repo.full_name();
            let usage = self.ci_usage_of(&job.repo.owner_id, &name);
            if let Err(e) = self.db.finish_ci_run(repo, g.number, &k.name, &fin, &usage) {
                warn!(repo = %repo, run = g.number, error = %e, "finishing a CI run's record");
            }
            log.ended();
            self.ci_live.remove(repo, g.number);
        }
        (done, ms, ran_on, used)
    }

    /// A run's check as roll CI judges it: roll's failure `errored`, the tree's `roll.toml`'s
    /// `unrunnable`, each said in its summary.
    fn ci_judged(&self, k: &Check, mut done: Check, reported: Option<crate::Cause>, cause: Option<crate::Cause>) -> Check {
        let mut decision = k.decision.clone();
        match cause {
            None => {}
            // roll's side: retried, shown, never blamed (`errored`).
            Some(crate::Cause::Roll) => {
                done.status = CheckStatus::Failure;
                let whose = if reported == Some(crate::Cause::Spec) {
                    "roll couldn't run this check, which this tree asks for as the default branch does, so it isn't the tree's failure"
                } else {
                    "roll couldn't run this check (its runner failed, not the check)"
                };
                done.summary = Some(format!("{whose}: {}", done.summary.as_deref().unwrap_or("")));
                if let Some(d) = decision.as_mut() {
                    d.errored = true;
                }
            }
            // The owner's plan: it waits for a person or the next month, and blames nobody.
            Some(crate::Cause::Plan) => {
                done.status = CheckStatus::Failure;
                done.summary = Some(format!("this check hasn't run: {}", done.summary.as_deref().unwrap_or("")));
                if let Some(d) = decision.as_mut() {
                    d.errored = true;
                }
            }
            // The tree's own roll.toml asks for what can't run: its failure, never retried.
            Some(crate::Cause::Spec) => {
                done.status = CheckStatus::Failure;
                done.summary = Some(format!("this check can't run: {}", done.summary.as_deref().unwrap_or("")));
                if let Some(d) = decision.as_mut() {
                    d.unrunnable = true;
                }
            }
        }
        Check { decision, ..done }
    }

    /// A finished run's record: how it ended, how it ran, and its charge. Only a job that ran is
    /// charged, at roll's list price for its size and time (`roll_billing::ci`); one roll couldn't
    /// run is roll's (its cost noted, nothing charged), a probe roll asked for is roll's too.
    fn ci_finished(&self, job: &Job<'_>, ran: &crate::Ran, done: &Check, reported: Option<CouldntRun>, cause: Option<crate::Cause>, log: LogProgress) -> runs::Finished {
        let t = ran.timings.as_ref();
        let (outcome, exit_code) = match (reported, ran.end) {
            (Some(_), _) => ("couldnt_run", None),
            (None, Some(crate::JobEnd::Exited(0))) => ("passed", Some(0)),
            (None, Some(crate::JobEnd::Exited(c))) => ("failed", Some(c)),
            (None, Some(crate::JobEnd::TimedOut)) => ("timed_out", None),
            (None, Some(crate::JobEnd::OutOfMemory)) => ("out_of_memory", None),
            (None, None) if done.status == CheckStatus::Success => ("passed", None),
            (None, None) if done.status == CheckStatus::Skipped => ("not_run", None),
            // The runner gave it up itself (a check on a preview whose change moved on).
            (None, None) if done.status == CheckStatus::Cancelled => ("cancelled", None),
            (None, None) => ("failed", None),
        };
        let about = reported.and_then(|c| c.about).map(|a| match a {
            crate::About::Image => "image",
            crate::About::Secrets => "secrets",
            crate::About::Size => "size",
            crate::About::Table => "table",
        });
        let whose = cause.map(|c| match c {
            crate::Cause::Roll => "roll",
            crate::Cause::Spec => "spec",
            crate::Cause::Plan => "plan",
        });
        let amount = |t: &crate::Timings| t.billing.map(|b| bill::Metered::of(&b, t.sync + t.run));
        let charge = match (reported, t.and_then(amount)) {
            (_, None) if t.is_some_and(|t| t.billing.is_none()) && reported.is_none() => {
                runs::Charge::free(runs::Free::NoRates, "no runner rates are set on this node (ROLL_CODE_RUNNER_RATES), so its runs cost nothing")
            }
            (Some(_), Some(m)) if cause == Some(crate::Cause::Roll) => m.rolls(runs::Free::Roll, "roll couldn't run it: roll's failure isn't charged"),
            (Some(_), _) if cause == Some(crate::Cause::Roll) => runs::Charge::free(runs::Free::Roll, "roll couldn't run it: roll's failure isn't charged"),
            (Some(_), _) if cause == Some(crate::Cause::Plan) => runs::Charge::free(runs::Free::NotRun, "it didn't run"),
            (Some(_), _) => runs::Charge::free(runs::Free::Unrunnable, "it couldn't run (what its roll.toml asks for), so nothing ran"),
            (None, None) => runs::Charge::free(runs::Free::NotRun, "nothing ran"),
            (None, Some(m)) if job.probe => m.rolls(runs::Free::Probe, PROBE_FREE),
            (None, Some(m)) if done.decision.as_ref().is_some_and(|d| d.audit) => m.rolls(runs::Free::Audit, AUDIT_FREE),
            (None, Some(m)) => m.owners(),
        };
        // A run on the owner's own machine costs roll nothing, and is charged nothing.
        let charge = match &ran.runner {
            Some(on) => runs::Charge::free(runs::Free::OwnRunner, format!("it ran on {}, the owner's own runner: roll doesn't charge for it", on.name)),
            None => charge,
        };
        let ms = |d: std::time::Duration| d.as_millis() as i64;
        runs::Finished {
            runner: ran.runner.clone(),
            status: Some(done.status),
            outcome: outcome.into(),
            exit_code,
            whose,
            about,
            summary: done.summary.clone(),
            warm: ran.warmth.as_ref().map(|w| (w.warm, w.why.clone())),
            cpus: t.map(|t| t.cpus),
            memory_mb: t.map(|t| t.memory_mb),
            queued_ms: t.map(|t| ms(t.queued)),
            preparing_ms: t.map(|t| ms(t.sync)),
            running_ms: t.map(|t| ms(t.run)),
            first_output_ms: t.and_then(|t| t.first_output).map(ms),
            log,
            log_short: None,
            charge,
            stopped_by: None,
        }
    }

    /// What a run stopped before it ended (a person's cancel, roll's queue timeout) is charged:
    /// the time its job had since it started preparing, at the list price; a probe's is roll's.
    /// One stopped before its job started preparing had nothing.
    pub(crate) fn ci_stopped_charge(&self, log: &RunLog, probe: bool) -> runs::Charge {
        let Some((b, had)) = log.metered() else { return runs::Charge::free(runs::Free::Stopped, "it was stopped before its job started") };
        let m = bill::Metered::of(&b, had);
        if probe { m.rolls(runs::Free::Probe, PROBE_FREE) } else { m.owners() }
    }

    /// A record made for a run that ended before it started (blocked by a need, its change moved
    /// on): free, said so.
    fn ci_end_unrun(&self, job: &Job<'_>, number: i64, k: &Check) {
        let kind = k.decision.as_ref().map_or("run", |d| d.kind.as_str());
        let fin = runs::Finished {
            status: Some(k.status),
            outcome: if k.status == CheckStatus::Cancelled { "cancelled".into() } else { "not_run".into() },
            summary: k.summary.clone(),
            charge: match k.status {
                CheckStatus::Cancelled => runs::Charge::free(runs::Free::Stopped, format!("it didn't run ({kind})")),
                _ => runs::Charge::free(runs::Free::NotRun, format!("it didn't run ({kind})")),
            },
            ..Default::default()
        };
        let name = job.repo.full_name();
        let usage = self.ci_usage_of(&job.repo.owner_id, &name);
        let reason = k.decision.as_ref().map(|d| (kind, d.reason.as_str()));
        if let Err(e) = self.db.end_ci_run(&job.repo.id, number, &k.name, reason, &fin, &usage) {
            warn!(repo = %job.repo.id, run = number, error = %e, "finishing a CI run's record");
        }
    }

    /// Records for decided checks, numbered (their decisions point at them).
    fn ci_record(&self, job: &Job<'_>, tree: Option<&str>, ds: &mut [Decided]) {
        self.ci_record_as(job, tree, ds, None, None)
    }

    fn ci_record_as(&self, job: &Job<'_>, tree: Option<&str>, ds: &mut [Decided], retry_of: Option<i64>, reason: Option<String>) {
        let stage = match (job.probe, job.stage) {
            (true, _) => RunStage::Probe,
            _ if job.look => RunStage::Look,
            (_, Stage::Change) => RunStage::Change,
            (_, Stage::Queue) => RunStage::Queue,
            (_, Stage::Main) => RunStage::Main,
        };
        // A rerun's record was made when it was asked for.
        let todo: Vec<usize> = (0..ds.len()).filter(|i| ds[*i].run.is_none()).collect();
        let new: Vec<runs::NewRun> = todo
            .iter()
            .map(|i| {
                let k = &ds[*i].check;
                let d = k.decision.clone().unwrap_or_else(|| decision(DecisionKind::Run, String::new()));
                runs::NewRun {
                    check: k.name.clone(),
                    stage,
                    change_id: job.change.map(|c| c.id.clone()),
                    changes: job.changes.to_vec(),
                    changeset: cs_id(&job.cs),
                    tree: tree.map(str::to_string),
                    trusted: job.trusted,
                    decision: d.kind,
                    reason: reason.clone().unwrap_or(d.reason),
                    from_changeset: d.from.clone(),
                    from_stage: d.stage.clone().filter(|_| matches!(d.kind, DecisionKind::Reused | DecisionKind::TestedTree | DecisionKind::Skipped)),
                    from_run: d.from_run.map(|r| r as i64),
                    retry_of,
                    rerun_by: None,
                    status: k.status,
                    summary: k.summary.clone().filter(|_| k.status != CheckStatus::Queued),
                }
            })
            .collect();
        let name = job.repo.full_name();
        let usage = self.ci_usage_of(&job.repo.owner_id, &name);
        match self.db.create_ci_runs(&job.repo.id, &usage, &new) {
            Ok(numbers) => {
                for (i, n) in todo.into_iter().zip(numbers) {
                    ds[i].run = Some(n);
                    if let Some(d) = ds[i].check.decision.as_mut() {
                        d.run = Some(n as u64);
                    }
                }
                self.ci_prune_later(&job.repo.id);
            }
            // The checks still run; they're just not on record.
            Err(e) => warn!(repo = %job.repo.id, error = %e, "recording CI decisions"),
        }
        for d in ds.iter_mut() {
            if let (Some(n), Some(dec)) = (d.run, d.check.decision.as_mut()) {
                dec.run = Some(n as u64);
            }
        }
    }

    /// A check decided without running: counted, and on the default branch a pass taken from
    /// elsewhere is its last pass too.
    fn ci_settled(&self, job: &Job<'_>, decided: &Decided, stats: &BTreeMap<String, Stats>, n: &mut Counters) {
        let k = &decided.check;
        let Some(d) = &k.decision else { return };
        let avoided = stats.get(&k.name).map_or(0, |s| s.mean_ms);
        match d.kind {
            DecisionKind::Run | DecisionKind::Removed => return,
            DecisionKind::Skipped | DecisionKind::Blocked => n.skipped += 1,
            DecisionKind::Reused => n.reused += 1,
            DecisionKind::TestedTree => n.tested_tree += 1,
            DecisionKind::Deferred => n.deferred += 1,
        }
        n.saved_ms += avoided;
        if k.status == CheckStatus::Success
            && let Some(key) = &decided.key
        {
            self.ci_main_pass(job, &k.name, key, d.from_runner.as_deref());
        }
    }

    fn ci_count(&self, job: &Job<'_>, n: &Counters) {
        // An untrusted tree's runs are counted nowhere, the counters included.
        if !job.trusted {
            return;
        }
        let repo = &job.repo.id;
        if let Err(e) = self.db.add_ci_counters(repo, n) {
            warn!(repo, error = %e, "counting CI decisions");
        }
    }

    /// Count a run in the check's history (trusted heads only: a fork's runs can't make a check
    /// look safe to leave for later).
    fn ci_learn(&self, job: &Job<'_>, k: &Check, ms: u64, prefixes: &[String], key: Option<&str>) {
        // Only checks the default branch declares get a history row.
        // Nor does a run roll couldn't do: it says nothing of the check.
        if !job.trusted || k.errored() || !matches!(k.status, CheckStatus::Success | CheckStatus::Failure) || !job.settings.ci.checks.contains_key(&k.name) {
            return;
        }
        let passed = k.status == CheckStatus::Success;
        let what = Learned::Ran { passed, ms, prefixes: prefixes.to_vec(), key: key.map(str::to_string), landing: job.stage != Stage::Change };
        if let Err(e) = self.db.learn_ci(&job.repo.id, &k.name, what) {
            warn!(repo = %job.repo.id, check = %k.name, error = %e, "recording a check's history");
        }
    }

    /// A retry passed where the first run failed: one more failure hidden as flaky.
    fn ci_hid(&self, job: &Job<'_>, name: &str) {
        if !job.trusted || !job.settings.ci.checks.contains_key(name) {
            return;
        }
        let landing = job.stage != Stage::Change;
        if let Err(e) = self.db.learn_ci(&job.repo.id, name, Learned::Hid { landing, at: now() }) {
            warn!(repo = %job.repo.id, check = %name, error = %e, "recording a hidden failure");
        }
    }

    /// Keep a pass for reuse: under the owner's runner it ran on (`runner`), where only runs that
    /// would go to that runner take it, or as roll's own.
    fn ci_keep_pass(&self, job: &Job<'_>, name: &str, key: &str, run: Option<i64>, runner: Option<&str>) {
        // The tree id the decision derived (`ci_context`); none, nothing is kept.
        let Ok(Some((_, tree))) = self.store.git_of(&job.repo.id, &job.cs) else { return };
        let landing = job.stage != Stage::Change;
        let pass = store::Pass { tree: tree.hex(), changeset: cs_id(&job.cs), stage: job.stage.as_str().into(), at: now(), landing, run };
        if let Some(runner) = runner {
            if let Err(e) = crate::ci_runners::store::put_pass(self.db.sql(), &job.repo.id, name, key, runner, &pass) {
                warn!(repo = %job.repo.id, check = %name, error = %e, "keeping a runner's pass");
            }
            return;
        }
        if let Err(e) = self.db.put_ci_pass(&job.repo.id, name, key, &pass) {
            warn!(repo = %job.repo.id, check = %name, error = %e, "keeping a pass");
        }
        // Now and then, off the run's path: nothing reuses a pass older than the longest
        // `reuse_hours`, and a check keeps its newest few hundred of each class.
        if KEPT.fetch_add(1, std::sync::atomic::Ordering::Relaxed).is_multiple_of(PRUNE_EVERY)
            && let Some(code) = self.me.upgrade()
        {
            let (repo, name) = (job.repo.id.clone(), name.to_string());
            let declared: Vec<String> = job.settings.ci.checks.keys().cloned().collect();
            tokio::task::spawn_blocking(move || {
                let oldest = now() - i64::from(crate::settings::MAX_REUSE_HOURS) * 3600;
                // And the passes of checks the default branch no longer declares.
                if let Err(e) = code.db.prune_ci_passes(&repo, &name, landing, KEEP_PASSES, oldest).and_then(|()| code.db.prune_undeclared_passes(&repo, &declared)) {
                    warn!(repo = %repo, check = %name, error = %e, "pruning kept passes");
                }
            });
        }
    }

    /// Keep what a passing run used, as the head's own files: its pass then stands for later
    /// heads where none of them differ, when `standing`, and a change's receipt shows them.
    /// `runner`: the owner's runner that ran it and said so, when one did.
    #[allow(clippy::too_many_arguments)]
    async fn ci_keep_proof(&self, job: &Job<'_>, name: &str, spec: &str, run: i64, standing: bool, report: ci_watch::Report, runner: Option<String>) {
        let (store, repo, cs) = (self.store.clone(), job.repo.id.clone(), job.cs);
        // Reads a tree object per directory it used: off the async threads.
        let proof = match tokio::task::spawn_blocking(move || Proof::of(&store, &repo, &cs, report)).await {
            Ok(Ok(p)) => p,
            Ok(Err(e)) => return warn!(repo = %job.repo.id, check = name, error = %format!("{e:#}"), "reading what a check used"),
            Err(_) => return,
        };
        let k = Kept {
            run,
            check: name.into(),
            landing: job.stage != Stage::Change,
            standing: standing && proof.unfit().is_none(),
            spec: spec_id(spec),
            changeset: cs_id(&job.cs),
            stage: job.stage.as_str().into(),
            at: now(),
            proof,
            runner,
        };
        if let Err(e) = self.db.put_ci_proof(&job.repo.id, &k) {
            warn!(repo = %job.repo.id, check = name, error = %e, "keeping what a check used");
        }
    }

    /// Whether one of a check's kept passes stands for this head: the same table in `roll.toml`,
    /// from a stage that may stand for this one, and nothing its run used differs. `runner`: the
    /// owner's runner this run would go to, whose own passes count too.
    fn ci_stands(&self, job: &Job<'_>, ctx: &Ctx, name: &str, runner: Option<&str>) -> Stands {
        let repo = &job.repo.id;
        let Some(spec) = ctx.specs.get(name) else { return Stands::No(None) };
        let fresh = now() - i64::from(job.settings.ci.reuse_hours) * 3600;
        let kept = match self.db.ci_proofs(repo, name, &spec_id(spec), fresh, job.stage != Stage::Change, runner) {
            Ok(k) => k,
            Err(e) => {
                warn!(repo = %repo, check = name, error = %e, "reading a check's kept passes");
                return Stands::No(None);
            }
        };
        let mut why = None;
        for k in kept {
            let not = if !k.standing {
                k.proof.unfit().map(|u| format!("run {} can't stand for it: {u}", k.run))
            } else {
                let Ok(Some(then)) = self.store.resolve(repo, &k.changeset) else { continue };
                let differs = ctx.differs.lock().entry(k.changeset.clone()).or_insert_with(|| {
                    let d = self.store.compare(repo, &then, &job.cs).ok()?;
                    Some(Arc::new(d.iter().map(|f| (f.path.as_str().to_string(), Differs::of(f))).collect()))
                }).clone();
                let Some(differs) = differs else { continue };
                let is_dir = |cs: &ChangesetId, dir: &str| self.store.entry(repo, cs, dir).ok().flatten().is_some_and(|e| e.is_tree());
                match k.proof.touched(&differs, |d| is_dir(&then, d), |d| is_dir(&job.cs, d)) {
                    None => return Stands::Yes(Box::new(k)),
                    Some(hit) => Some(format!("{hit} since it passed in run {}", k.run)),
                }
            };
            why = why.or(not);
        }
        Stands::No(why)
    }

    fn ci_main_pass(&self, job: &Job<'_>, name: &str, key: &str, runner: Option<&str>) {
        if job.stage != Stage::Main || !job.settings.ci.checks.contains_key(name) {
            return;
        }
        let cs = cs_id(&job.cs);
        // An owner's runner's pass is its own: kept apart from roll's (which `ci_history` holds,
        // and a node of an older release reads as roll's), only while it's still enabled.
        if let Some(runner) = runner {
            if let Err(e) = crate::ci_runners::store::put_main(self.db.sql(), &job.repo.id, name, runner, key, &cs) {
                warn!(repo = %job.repo.id, check = %name, error = %e, "recording a runner's pass on the default branch");
            }
            return;
        }
        if let Err(e) = self.db.learn_ci(&job.repo.id, name, Learned::MainPassed { key: key.into(), changeset: cs }) {
            warn!(repo = %job.repo.id, check = %name, error = %e, "recording the default branch's pass");
        }
    }

    /// [`blame`] for a run of `name` the runner says the tree's `roll.toml` made impossible,
    /// against the default branch's table: its head (a change), the batch's base (the queue), or
    /// its last green head (the default branch's own run). A default `roll.toml` that's missing,
    /// unreadable or doesn't parse, or has no such check, compares as no table: the tree's
    /// (`Spec`). Only a store that didn't answer, which says nothing either way, gives `Roll`.
    async fn ci_blame(&self, job: &Job<'_>, name: &str, c: CouldntRun) -> crate::Cause {
        let repo = &job.repo.id;
        let main = match job.stage {
            Stage::Change => self.head(job.repo).ok().flatten(),
            Stage::Queue => job.base.or_else(|| self.head(job.repo).ok().flatten()),
            Stage::Main => self.db.repo_queue(repo).ok().and_then(|q| q.last_green).and_then(|g| self.store.resolve(repo, &g).ok().flatten()),
        };
        // Nothing to compare with but the tree itself: its first parent's table.
        let main = match main {
            Some(m) if m != job.cs => Some(m),
            _ => self.store.meta(repo, &job.cs).ok().flatten().and_then(|m| m.cs.parents.first().copied()),
        };
        let table_at = |cs: ChangesetId| async move {
            match self.roll_toml_at(repo, &cs).await? {
                RollTomlAt::Text(t) => Ok::<_, anyhow::Error>(t.parse::<toml::Table>().ok().and_then(|t| t.get("checks")?.get(name)?.as_table().cloned())),
                RollTomlAt::None | RollTomlAt::Unreadable(_) => Ok(None),
            }
        };
        let Some(main) = main else { return crate::Cause::Spec };
        match (table_at(job.cs).await, table_at(main).await) {
            (Ok(t), Ok(m)) => blame(c, t.as_ref(), m.as_ref()),
            _ => crate::Cause::Roll,
        }
    }

    fn ci_context(&self, job: &Job<'_>, specs: BTreeMap<String, String>) -> Ctx {
        let repo = &job.repo.id;
        // The head's git tree id: derived here only one step past its parents (O(the paths it
        // changes), stored like any derivation, as the changeset itself is). A head whose
        // parents aren't derived yet (history landed but never read over git) isn't walked
        // back: it gets no identity, so nothing is reused or kept for it, and its checks run.
        let derivable = || -> anyhow::Result<bool> {
            let Some(m) = self.store.meta(repo, &job.cs)? else { return Ok(false) };
            for p in &m.cs.parents {
                if self.store.git_of(repo, p)?.is_none() {
                    return Ok(false);
                }
            }
            Ok(true)
        };
        let tree = match self.store.git_of(repo, &job.cs) {
            Ok(Some((_, t))) => Some(t.hex()),
            Ok(None) if derivable().unwrap_or(false) => match self.store.derive_git(repo, &job.cs) {
                Ok((_, t)) => Some(t.hex()),
                Err(e) => {
                    warn!(repo = %repo, error = %format!("{e:#}"), "deriving a head's tree for CI decisions: its checks run");
                    None
                }
            },
            _ => None,
        };
        let (touched, since, base) = match job.stage {
            // No merge base within reach: the changed set would be a guess (the newest commits'
            // union), so it's unknown and every check runs.
            Stage::Change => match self.merge_base(job.repo, &job.cs) {
                Ok(Some(mb)) => (self.store.compare(repo, &mb, &job.cs).ok().map(|d| d.into_iter().map(|f| f.path.as_str().to_string()).collect()), format!("its merge base {}", short(&cs_id(&mb))), Some(mb)),
                _ => (None, String::new(), None),
            },
            Stage::Queue => match job.base {
                Some(b) => (
                    self.store.compare(repo, &b, &job.cs).ok().map(|d| d.into_iter().map(|f| f.path.as_str().to_string()).collect()),
                    format!("the batch's base {}", short(&cs_id(&b))),
                    Some(b),
                ),
                None => (None, String::new(), None),
            },
            Stage::Main => (None, String::new(), None),
        };
        let stats = self.db.ci_stats(repo).unwrap_or_default();
        Ctx { tree, specs, touched, since, base, stats, differs: Default::default() }
    }

    /// The identity of what a check reads at `cs`: its table in the tree's `roll.toml`, its
    /// `paths` rule, and the git ids of the fixed directories or files those patterns lie under
    /// (the root tree when one can match anywhere, or there's no rule).
    fn ci_inputs(&self, job: &Job<'_>, ctx: &Ctx, name: &str, rule: &CheckRule) -> anyhow::Result<String> {
        let spec = ctx.specs.get(name).ok_or_else(|| anyhow::anyhow!("no [checks.{name}] table in the tree"))?;
        let mut ids = Vec::new();
        for p in &rule.paths {
            if let Some(at) = literal_prefix(p) {
                let id = self.store.entry(&job.repo.id, &job.cs, &at)?.map(|e| format!("{} {}", String::from_utf8_lossy(&e.mode), e.oid.hex()));
                ids.push((p.clone(), id));
            }
        }
        inputs_key(name, spec, &rule.paths, ctx.tree.as_deref(), &ids).ok_or_else(|| anyhow::anyhow!("the tree's id couldn't be derived"))
    }

    /// Whether `pattern` can match nothing at `cs` whatever it holds below: its fixed part is
    /// missing, or is a file while the pattern goes on below it (`README.md/**`). A lookup that
    /// fails counts as dead too: the check then runs.
    fn ci_dead(&self, repo: &str, cs: &ChangesetId, pattern: &str) -> bool {
        let Some(at) = literal_prefix(pattern) else { return false };
        let below = pattern.trim().trim_start_matches('/').trim_end_matches('/') != at || pattern.trim().ends_with('/');
        match self.store.entry(repo, cs, &at) {
            Ok(Some(e)) => below && !e.is_tree(),
            _ => true,
        }
    }

    fn decide(&self, job: &Job<'_>, ctx: &Ctx, name: &str) -> Decided {
        let stats = ctx.stats.get(name).cloned().unwrap_or_default();
        let brief = stats.brief().map(|b| format!(" ({b})")).unwrap_or_default();
        let run = |reason: String, key: Option<String>| Decided { check: queued(name, decision(DecisionKind::Run, format!("{reason}{brief}"))), key, rank: stats.rank(), run: None };
        // Asked for by a person: it runs, whatever a skip, a pass or history would say (a failure
        // is never reused anyway); its inputs are named as any run's, so its pass may be kept.
        // A check on the change's preview (`preview = true`). Only a change has a preview: a
        // queue batch's run, a landed head's and a probe settle it as skipped, saying so. On a
        // change it runs at every head its `paths` don't skip: no pass stands for it and none of
        // its own is kept (the preview's data is an input no key names), and it's never left to
        // a later stage, which wouldn't run it.
        let on_preview = ctx.specs.get(name).is_some_and(|s| on_preview(s));
        if on_preview && (job.stage != Stage::Change || job.change.is_none() || job.probe) {
            let reason = "skipped: it runs on a change's preview (preview = true), and only a change's own head has one".to_string();
            return Decided { check: finished(name, CheckStatus::Skipped, decision(DecisionKind::Skipped, reason)), key: None, rank: 0.0, run: None };
        }
        let keyed = job.trusted && !on_preview;
        if let Some(r) = job.rerun.filter(|r| r.check == name) {
            let rule = job.settings.ci.checks.get(name).cloned().unwrap_or_default();
            let key = if keyed { self.ci_inputs(job, ctx, name, &rule).ok() } else { None };
            let mut d = run(format!("runs again: {} asked for it", r.by), key);
            d.run = Some(r.number);
            return d;
        }
        let Some(rule) = job.settings.ci.checks.get(name) else {
            let key = if keyed { self.ci_inputs(job, ctx, name, &CheckRule::default()).ok() } else { None };
            return run(format!("runs: {} doesn't declare it yet", job.repo.default_branch), key);
        };
        let key = if keyed {
            match self.ci_inputs(job, ctx, name, rule) {
                Ok(k) => Some(k),
                Err(e) => {
                    warn!(repo = %job.repo.id, check = name, error = %format!("{e:#}"), "naming a check's inputs");
                    None
                }
            }
        } else {
            None
        };
        let patterns: Vec<Pattern> = rule.paths.iter().filter_map(|p| Pattern::new(p)).collect();
        // A pattern whose fixed part isn't in this tree can never match (a typo, the wrong case):
        // the check counts as affected, and says why, rather than being skipped for ever.
        // So can one whose fixed part is a file while the pattern goes on below it.
        let dead: Vec<String> = rule.paths.iter().filter(|p| self.ci_dead(&job.repo.id, &job.cs, p)).cloned().collect();
        if !dead.is_empty() {
            // A directory the change (or batch) removed isn't a typo: say which.
            let removed = ctx.base.is_some_and(|b| dead.iter().all(|p| !self.ci_dead(&job.repo.id, &b, p)));
            let why = if removed { "its directory was removed by this change" } else { "names nothing in this tree (check the spelling)" };
            return run(format!("runs: paths {} {why}, so it counts as affected", listed(&dead)), key);
        }
        // Affected only: what changed since the change left the default branch, or since the
        // batch's base (every member's paths).
        let mut why = match (job.stage, &ctx.touched) {
            (Stage::Main, _) => "no pass of it on these inputs yet".to_string(),
            (_, None) => "the paths that changed couldn't be read".to_string(),
            (_, Some(t)) if t.iter().any(|p| p == FILE) => return run(format!("runs: {FILE} changed, so every check runs"), key),
            (_, Some(t)) if !patterns.is_empty() => match t.iter().find(|p| any_match(&patterns, p)) {
                Some(p) => format!("{p} changed"),
                None => {
                    let reason = format!("skipped: nothing under {} changed since {}", listed(&rule.paths), ctx.since);
                    return Decided { check: finished(name, CheckStatus::Skipped, decision(DecisionKind::Skipped, reason)), key, rank: 0.0, run: None };
                }
            },
            (_, Some(_)) => "it has no paths rule, so it always runs".to_string(),
        };
        if let Some(k) = &key {
            // Passes stand only for runs trusted no more than where they ran: roll's own for
            // every run, an owner's runner's only for a run that would go to that same runner.
            let runner = self.ci_runner_scope(&job.repo.id, ctx.specs.get(name).map(String::as_str), job.trusted);
            // The default branch: nothing it reads changed since its last pass there (roll's own,
            // or the runner's this run would go to).
            let main_pass = || -> Option<(String, Option<String>)> {
                if stats.main_key.as_deref() == Some(k.as_str()) {
                    return Some((stats.main_cs.clone().unwrap_or_default(), None));
                }
                let r = runner.as_deref()?;
                let (inputs, cs) = crate::ci_runners::store::main_pass(self.db.sql(), &job.repo.id, name, r).ok()??;
                (inputs == *k).then(|| (cs, Some(r.to_string())))
            };
            if job.stage == Stage::Main
                && !patterns.is_empty()
                && let Some((from, from_runner)) = main_pass()
            {
                let reason = format!("skipped: nothing under {} changed since {}, where it passed on {}", listed(&rule.paths), short(&from), job.repo.default_branch);
                let d = Decision { kind: DecisionKind::Skipped, reason, from: Some(from), stage: Some("main".into()), retried: false, errored: false, unrunnable: false, run: None, from_run: None, from_runner, used: None, audit: false };
                return Decided { check: finished(name, CheckStatus::Skipped, d), key, rank: 0.0, run: None };
            }
            // The same inputs passed already: the same tree, or the same files under its paths.
            let fresh = now() - i64::from(job.settings.ci.reuse_hours) * 3600;
            // What decides a landing reads only landing passes; a change head reads either.
            let landing_only = job.stage != Stage::Change;
            let roll_pass = || self.db.ci_pass(&job.repo.id, name, k, fresh, landing_only).ok().flatten().map(|p| (p, None));
            let runner_pass = || {
                let r = runner.as_deref()?;
                crate::ci_runners::store::pass(self.db.sql(), &job.repo.id, name, k, fresh, landing_only, r).ok().flatten().map(|p| (p, Some(r.to_string())))
            };
            // The newer of the two, a landing's first.
            let best = match (roll_pass(), runner_pass()) {
                (Some(a), Some(b)) => Some(if (b.0.landing, b.0.at) > (a.0.landing, a.0.at) { b } else { a }),
                (a, b) => a.or(b),
            };
            if rule.reuse
                && let Some((p, from_runner)) = best
            {
                let (kind, reason) = if ctx.tree.as_deref() == Some(p.tree.as_str()) {
                    (DecisionKind::TestedTree, format!("passed on this exact tree at {} ({}), {}", short(&p.changeset), stage_said(&p.stage), ago(p.at)))
                } else {
                    (DecisionKind::Reused, format!("reused: passed on the same inputs ({} and its spec) at {} ({}), {}", listed(&rule.paths), short(&p.changeset), stage_said(&p.stage), ago(p.at)))
                };
                let reason = match &from_runner {
                    Some(r) => format!("{reason}, on this repo's runner {r}"),
                    None => reason,
                };
                let d = Decision { kind, reason, from: Some(p.changeset), stage: Some(p.stage), retried: false, errored: false, unrunnable: false, run: None, from_run: p.run.map(|r| r as u64), from_runner, used: None, audit: false };
                return Decided { check: finished(name, CheckStatus::Success, d), key, rank: 0.0, run: None };
            }
            // Or nothing its run used changed, wherever that is.
            if rule.reuse {
                match self.ci_stands(job, ctx, name, runner.as_deref()) {
                    Stands::Yes(p) => {
                        let files = p.proof.files() as u64;
                        let what = format!("none of the {files} files it uses changed since it passed at {} ({}), {}", short(&p.changeset), stage_said(&p.stage), ago(p.at));
                        // By the tree, so asking again about the same head answers the same.
                        let audit = ctx.tree.as_deref().is_some_and(|t| audited(&job.repo.id, name, t, self.config.ci_runs.audit_one_in));
                        let (kind, reason) = if audit {
                            let cost = if runner.is_some() { "" } else { " at its own cost" };
                            (DecisionKind::Run, format!("runs: {what}, and roll checks one such answer in {}{cost}", self.config.ci_runs.audit_one_in))
                        } else {
                            let on = p.runner.as_ref().map(|r| format!(", on this repo's runner {r}")).unwrap_or_default();
                            (DecisionKind::Reused, format!("still valid: {what}{on}"))
                        };
                        let d = Decision { from: Some(p.changeset), stage: Some(p.stage), from_run: Some(p.run as u64), from_runner: p.runner.clone(), used: Some(files), audit, ..decision(kind, reason) };
                        let check = if audit { queued(name, d) } else { finished(name, CheckStatus::Success, d) };
                        return Decided { check, key, rank: 0.0, run: None };
                    }
                    Stands::No(Some(not)) => why = not,
                    Stands::No(None) => {}
                }
            }
        }
        // History: leave it to a later stage that still runs before (or right after) it lands.
        // Only a change's own head defers (the merge queue's run of what a change deferred, for
        // that change, never defers it again).
        if job.stage == Stage::Change && job.change.is_some() && !job.look && job.settings.ci.select == Select::Auto && job.trusted && !on_preview {
            let required = job.settings.change_checks(&job.repo.required_checks).iter().any(|c| c == name);
            let later = match job.repo.land_policy {
                LandPolicy::Queue if job.settings.batch_checks().iter().any(|c| c == name) => Some(("queue", "the merge queue, which tests it before it lands")),
                LandPolicy::PostMerge if job.settings.main.auto_revert => Some(("main", "the post-merge run, which reverts a change that breaks it")),
                _ => None,
            };
            match (required, later) {
                _ if strict::protected(job.settings, ctx.touched.as_deref()).is_some() => why.push_str("; the change touches a protected path, so never deferred"),
                (true, _) => why.push_str("; required of every change, so never deferred"),
                (false, None) => why.push_str("; no later stage would run it before it matters, so never deferred"),
                (false, Some((stage, said))) => {
                    let touched = history::prefixes_of(ctx.touched.as_deref().unwrap_or_default());
                    match stats.defer(&touched) {
                        Ok(because) => {
                            let d = Decision { kind: DecisionKind::Deferred, reason: format!("deferred to {said}: {because}"), from: None, stage: Some(stage.into()), retried: false, errored: false, unrunnable: false, run: None, from_run: None, from_runner: None, used: None, audit: false };
                            return Decided { check: finished(name, CheckStatus::Skipped, d), key, rank: 0.0, run: None };
                        }
                        Err(not) => why.push_str(&format!("; not deferred: {not}")),
                    }
                }
            }
        }
        run(format!("runs: {why}"), key)
    }

    /// `paths` patterns that match no file on the default branch's head (beyond the ones whose
    /// fixed part is missing, which [`Code::ci_view`] names): a typo after a wildcard
    /// (`crates/*/srcc/**`) can't be told from a pattern for files to come, so it isn't guessed
    /// at when deciding, only shown. Reads the head's file list, bounded like `GET …/paths`. (Without a place to
    /// read it in, none is named this time.)
    pub(crate) async fn ci_unmatched(&self, asker: &Asker, r: &RepoRow, settings: &Settings) -> crate::Result<Vec<String>> {
        let Some(head) = self.head(r)? else { return Ok(Vec::new()) };
        // Once per default-branch head (the settings come from it too).
        let key = (r.id.clone(), head);
        if let Some(v) = UNMATCHED.lock().get(&key) {
            return Ok((**v).clone());
        }
        let mut patterns: Vec<(String, String)> = Vec::new();
        for (name, rule) in &settings.ci.checks {
            for p in &rule.paths {
                if !self.ci_dead(&r.id, &head, p) {
                    patterns.push((name.clone(), p.clone()));
                }
            }
        }
        if patterns.is_empty() {
            return Ok(Vec::new());
        }
        let listing = match self.paths(asker, SHORTLY, r, &cs_id(&head)).await {
            Err(crate::Error::Busy(_)) => return Ok(Vec::new()),
            listing => listing?,
        };
        let files: Vec<String> = listing["paths"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
        let truncated = listing["truncated"].as_bool().unwrap_or(false);
        let branch = r.default_branch.clone();
        // Off the async threads, and bounded: patterns × files matches at most.
        let out = tokio::task::spawn_blocking(move || {
            let mut out = Vec::new();
            let mut budget = UNMATCHED_BUDGET;
            for (name, p) in patterns {
                let Some(pat) = Pattern::new(&p) else { continue };
                let mut matched = false;
                for f in &files {
                    if budget == 0 {
                        break;
                    }
                    budget -= 1;
                    if pat.matches(f) {
                        matched = true;
                        break;
                    }
                }
                if budget == 0 && !matched {
                    out.push(format!("patterns weren't all checked against {branch}'s files (too many to match): the rest may match nothing too"));
                    break;
                }
                if !matched {
                    out.push(if truncated {
                        format!("[checks.{name}] paths {p:?} matches none of the first {} files on {branch} (more weren't looked at)", files.len())
                    } else {
                        format!("[checks.{name}] paths {p:?} matches no file on {branch}: check its spelling")
                    });
                }
            }
            out
        })
        .await
        .map_err(|e| crate::Error::Internal(e.into()))?;
        let mut cache = UNMATCHED.lock();
        if cache.len() > 1000 {
            cache.clear();
        }
        cache.insert(key, std::sync::Arc::new(out.clone()));
        Ok(out)
    }

    /// `GET …/ci`: what the repo's decisions saved, each check's history and the rules in force.
    pub fn ci_view(&self, r: &RepoRow, settings: &Settings) -> crate::Result<Value> {
        let counters = self.db.ci_counters(&r.id)?;
        // The avoided runs at what this repo has paid for a run's time; `None` where it paid nothing.
        let saved = self.db.ci_price(&r.id)?.map(|(nanos, ms)| (counters.saved_ms as i128 * nanos as i128 / ms as i128) as i64);
        let mut counters = json!(counters);
        counters["saved_nanos"] = json!(saved);
        // `paths` patterns whose fixed part isn't on the default branch: a typo makes its check
        // run every time instead of never.
        let head = self.head(r)?;
        let mut problems = Vec::new();
        for (name, rule) in &settings.ci.checks {
            for p in &rule.paths {
                if let Some(h) = &head
                    && self.ci_dead(&r.id, h, p)
                {
                    problems.push(format!("[checks.{name}] paths {p:?}: what it names isn't on {}, so the check counts as affected every time", r.default_branch));
                }
            }
        }
        let checks: Vec<Value> = self
            .db
            .ci_stats(&r.id)?
            .into_iter()
            .map(|(name, s)| {
                let mut prefixes: Vec<(&String, &[u32; 2])> = s.prefixes.iter().collect();
                prefixes.sort_by(|a, b| b.1[1].cmp(&a.1[1]).then(b.1[0].cmp(&a.1[0])));
                json!({
                    "name": name,
                    "runs": s.runs,
                    "failures": s.failures,
                    "flakes": s.change.flakes + s.landing.flakes,
                    "mean_ms": s.mean_ms,
                    "flaky": s.flaky(false).is_some() || s.flaky(true).is_some(),
                    "last_main_pass": s.main_cs,
                    "prefixes": prefixes.iter().take(20).map(|(p, [runs, failures])| json!({ "prefix": p, "runs": runs, "failures": failures })).collect::<Vec<_>>(),
                })
            })
            .collect();
        let rules: serde_json::Map<String, Value> = settings
            .ci
            .checks
            .iter()
            .map(|(n, r)| (n.clone(), json!({ "paths": r.paths, "needs": r.needs, "reuse": r.reuse })))
            .collect();
        Ok(json!({
            "repo": r.full_name(),
            "counters": counters,
            "checks": checks,
            "rules": {
                "select": match settings.ci.select { Select::All => "all", Select::Auto => "auto" },
                "reuse_hours": settings.ci.reuse_hours,
                "strict": settings.ci.strict,
                "second_look": settings.ci.second_look.as_str(),
                "checks": rules,
            },
            "error": settings.error,
            "problems": problems,
            // What roll couldn't run lately (the merge queue's or the default branch's): never
            // blamed on a change.
            "trouble": self.ci_trouble(&r.id).iter().map(Trouble::view).collect::<Vec<_>>(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_prefixes_bound_what_a_pattern_matches() {
        assert_eq!(literal_prefix("crates/**").as_deref(), Some("crates"));
        assert_eq!(literal_prefix("/Cargo.lock").as_deref(), Some("Cargo.lock"));
        assert_eq!(literal_prefix("docs/*.md").as_deref(), Some("docs"));
        assert_eq!(literal_prefix("apps/web/"), Some("apps/web".into()));
        assert_eq!(literal_prefix("Cargo.lock"), None, "no / matches at any depth");
        assert_eq!(literal_prefix("*.md"), None);
        assert_eq!(literal_prefix("**/x"), None);
        assert_eq!(canonical(&json!({ "b": [1, { "d": 1, "c": 2 }], "a": "x" })), r#"{"a":"x","b":[1,{"c":2,"d":1}]}"#);
    }

    #[test]
    fn other_hosts_show_green_only_for_what_passed() {
        use code_forge::CommitState;
        let k = |status, kind: Option<DecisionKind>| Check {
            name: "test".into(),
            status,
            source: "runner".into(),
            url: None,
            summary: None,
            started_at: None,
            finished_at: None,
            decision: kind.map(|kind| Decision { stage: Some("queue".into()), ..decision(kind, String::new()) }),
            diagnosis: None,
        };
        let (deferred, said) = host_state(&k(CheckStatus::Skipped, Some(DecisionKind::Deferred)));
        assert_eq!((deferred, said.as_deref()), (CommitState::Pending, Some("test: deferred to the merge queue, which runs it")));
        assert_eq!(host_state(&k(CheckStatus::Skipped, Some(DecisionKind::Blocked))).0, CommitState::Failure, "blocked by a need");
        assert_eq!(host_state(&k(CheckStatus::Skipped, Some(DecisionKind::Run))).0, CommitState::Failure, "the runner's \"no longer declares\"");
        assert_eq!(host_state(&k(CheckStatus::Skipped, Some(DecisionKind::Skipped))).0, CommitState::Success, "its paths didn't change");
        let mut errored = k(CheckStatus::Failure, Some(DecisionKind::Run));
        errored.decision.as_mut().unwrap().errored = true;
        assert_eq!(host_state(&errored).0, CommitState::Error);
    }

    fn table(s: &str) -> toml::Table {
        s.parse().unwrap()
    }

    #[test]
    fn what_the_default_branch_asks_for_too_is_rolls_to_retry() {
        use crate::About;
        use crate::Cause::Roll;
        let main = table("image = \"gone\"\nrun = \"t\"\nsecrets = \"ci\"");
        let tree = table("image = \"gone\"\nrun = \"other\"\nsecrets = \"ci\"\npaths = [\"src/**\"]");
        let spec = |about| CouldntRun { cause: crate::Cause::Spec, about };
        assert_eq!(blame(spec(Some(About::Image)), Some(&tree), Some(&main)), Roll, "the same image");
        assert_eq!(blame(spec(Some(About::Secrets)), Some(&tree), Some(&main)), Roll, "the same environment");
        assert_eq!(blame(spec(None), Some(&table("image = \"gone\"\nrun = \"t\"\nsecrets = \"ci\"\npaths = [\"x\"]")), Some(&main)), Roll, "a decision key changes nothing it runs");
        assert_eq!(blame(CouldntRun { cause: Roll, about: None }, Some(&tree), None), Roll);
    }

    #[test]
    fn what_the_tree_changed_or_added_is_its_own_failure() {
        use crate::About;
        use crate::Cause::Spec;
        let main = table("image = \"busybox\"\nrun = \"t\"");
        let tree = table("image = \"no-such-image\"\nrun = \"t\"\nmemory = 99999");
        let spec = |about| CouldntRun { cause: Spec, about };
        assert_eq!(blame(spec(Some(About::Image)), Some(&tree), Some(&main)), Spec, "a changed image");
        assert_eq!(blame(spec(Some(About::Size)), Some(&tree), Some(&main)), Spec, "a size it added");
        assert_eq!(blame(spec(None), Some(&tree), Some(&main)), Spec, "a changed table");
        assert_eq!(blame(spec(Some(About::Image)), Some(&main), None), Spec, "a check the default branch doesn't have");
    }
}

/// The identity of a check's inputs: its name, its own `roll.toml` table, its `paths`, and the
/// ids (`mode oid`, `None` when absent) of the fixed directories or files its patterns sit under;
/// the root tree's id too when it has no `paths` or one can match anywhere. `None` when that tree
/// id is needed and couldn't be derived: no identity, so nothing is reused or kept for it.
pub fn inputs_key(name: &str, spec: &str, paths: &[String], tree: Option<&str>, ids: &[(String, Option<String>)]) -> Option<String> {
    let mut h = Sha256::new();
    h.update(b"roll-ci-inputs-1\0");
    h.update(name.as_bytes());
    h.update(b"\0");
    h.update(spec.as_bytes());
    h.update(b"\0");
    let mut paths = paths.to_vec();
    paths.sort();
    if paths.is_empty() || paths.iter().any(|p| literal_prefix(p).is_none()) {
        h.update(b"tree ");
        h.update(tree.filter(|t| !t.is_empty())?.as_bytes());
    }
    for p in &paths {
        h.update(p.as_bytes());
        h.update(b"\0");
        if literal_prefix(p).is_some() {
            match ids.iter().find(|(q, _)| q == p).map(|(_, id)| id) {
                Some(Some(id)) => h.update(id.as_bytes()),
                Some(None) => h.update(b"-"),
                // Not looked up: no identity.
                None => return None,
            }
            h.update(b"\0");
        }
    }
    Some(hex::encode(h.finalize()))
}

#[cfg(test)]
mod key_tests {
    #[test]
    fn a_tree_id_that_couldnt_be_derived_gives_no_key() {
        assert_eq!(super::inputs_key("test", "{}", &[], None, &[]), None);
        assert_eq!(super::inputs_key("test", "{}", &[], Some(""), &[]), None);
        assert!(super::inputs_key("test", "{}", &[], Some("abc"), &[]).is_some());
        let paths = ["src/**".to_string()];
        assert_eq!(super::inputs_key("test", "{}", &paths, None, &[]), None, "an id not looked up is no identity");
        let a = super::inputs_key("test", "{}", &paths, None, &[("src/**".into(), Some("040000 aa".into()))]);
        let b = super::inputs_key("test", "{}", &paths, Some("other"), &[("src/**".into(), Some("040000 aa".into()))]);
        assert!(a.is_some() && a == b, "fixed paths don't need the root tree");
    }
}
