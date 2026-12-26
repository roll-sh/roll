//! What roll CI writes as its runs go, many runs at a time. A busy repo starts and ends hundreds of
//! runs a second, and each adds to the same few rows: its check's history, the repo's counters, the
//! month's usage, the bill. One transaction a run would have them wait for each other; here the
//! runs that write at the same moment share one ([`code_sql::group`]), what goes to one row is added
//! up first, and the rest goes in one round trip a table.
//!
//! Each caller waits until its own is durable, exactly as if it had written alone.

use super::history::Stats;
use super::runs::{Finished, Free, NewRun, PROCESS, UsageAdd, month_of};
use super::store::{Counters, Pass};
use super::{bill, proof};
use crate::change_reads::in_lists;
use crate::db::now;
use crate::model::CheckStatus;
use code_sql::group::Group;
use code_sql::{Conn, OptionalExtension, Params, ToValue, Value, params};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

/// The most writes one transaction holds.
const MOST: usize = 256;

pub(crate) type Writer = Group<Write, Wrote>;

pub(crate) fn writer() -> Writer {
    Group::new(MOST, apply)
}

/// Whose usage and bill a run adds to.
#[derive(Clone, Debug)]
pub(crate) struct Payer {
    owner_id: String,
    repo_name: String,
    billed: bool,
}

impl From<&UsageAdd<'_>> for Payer {
    fn from(u: &UsageAdd<'_>) -> Payer {
        Payer { owner_id: u.owner_id.into(), repo_name: u.repo_name.into(), billed: u.billed }
    }
}

/// What a run said about its check, for the check's history.
#[derive(Clone, Debug)]
pub(crate) enum Learned {
    Ran { passed: bool, ms: u64, prefixes: Vec<String>, key: Option<String>, landing: bool },
    /// A retry passed where the first run failed.
    Hid { landing: bool, at: i64 },
    /// The default branch passed it, on these inputs at this changeset.
    MainPassed { key: String, changeset: String },
}

impl Learned {
    fn add_to(&self, s: &mut Stats) {
        match self {
            Learned::Ran { passed, ms, prefixes, key, landing } => s.record(*passed, *ms, prefixes, key.as_deref(), *landing),
            Learned::Hid { landing, at } => s.record_hidden(*landing, *at),
            Learned::MainPassed { key, changeset } => {
                s.main_key = Some(key.clone());
                s.main_cs = Some(changeset.clone());
            }
        }
    }
}

/// A run's end.
#[derive(Clone, Debug)]
pub(crate) struct End {
    pub repo: String,
    pub number: i64,
    pub check: String,
    /// What was decided after all, and why, for one that never ran.
    pub decision: Option<(String, String)>,
    pub how: Finished,
    pub payer: Payer,
}

#[derive(Clone, Debug)]
pub(crate) enum Write {
    /// Records for one head's decided checks, numbered in order. Settled ones are finished at once.
    Create { repo: String, payer: Payer, runs: Vec<NewRun> },
    /// Whether it may start: nobody cancelled it while it waited.
    Start { repo: String, number: i64, node: String },
    End(Box<End>),
    Learn { repo: String, check: String, what: Learned },
    Count { repo: String, n: Counters },
    Pass { repo: String, check: String, inputs: String, pass: Pass },
    Proof { repo: String, kept: Box<proof::Packed> },
}

#[derive(Clone, Debug)]
pub(crate) enum Wrote {
    Done,
    Numbers(Vec<i64>),
    Started(bool),
}

/// A row's parameters, kept until every row of its table goes.
type Row = Vec<Value>;

fn value(v: &dyn ToValue) -> code_sql::Result<Value> {
    Ok(v.to_value()?.to_owned())
}

macro_rules! row {
    ($($v:expr),+ $(,)?) => { vec![$(value(&$v)?),+] };
}

const NUMBERS: &str = "INSERT INTO ci_run_numbers (repo_id, next) VALUES (?, ?) ON CONFLICT (repo_id) DO UPDATE SET next = ci_run_numbers.next + ? RETURNING next";

const CREATE: &str = "INSERT INTO ci_runs (repo_id, number, check_name, stage, change_id, changes, changeset, tree, trusted, decision, reason, from_changeset, from_stage, from_run, \
     retry_of, rerun_by, status, outcome, summary, charged_to, free_why, free_kind, process, created_at, finished_at) \
     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)";

const START: &str = "UPDATE ci_runs SET status = 'running', started_at = ?, node = ?, process = ? WHERE repo_id = ? AND number = ? AND status = 'queued'";

const END: &str = "UPDATE ci_runs SET decision = COALESCE(?, decision), reason = COALESCE(?, reason), status = ?, outcome = ?, exit_code = ?, whose = ?, about = ?, summary = COALESCE(?, summary), \
     warm = ?, warm_why = ?, cpus = ?, memory_mb = ?, queued_ms = ?, preparing_ms = ?, running_ms = ?, first_output_ms = ?, log_bytes = ?, log_cut = ?, log_incomplete = ?, log_short_why = ?, \
     billed_ms = ?, cost_nanos = ?, price_nanos = ?, charged_to = ?, free_why = ?, free_kind = ?, stopped_by = ?, runner = ?, runner_name = ?, finished_at = ? WHERE repo_id = ? AND number = ?";

/// What a repo's check used in a month, as [`USED`] adds it.
#[derive(Default)]
struct Used<'a> {
    repo_name: &'a str,
    n: [i64; 16],
}

const USED: &str = "INSERT INTO ci_usage (owner_id, repo_id, check_name, month, repo_name, runs, not_run, free_runs, free_no_rates, free_roll, free_probe, free_audit, free_unrunnable, free_stopped, \
     free_own_runner, preparing_ms, running_ms, billed_ms, cost_nanos, price_nanos, roll_cost_nanos) \
     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
     ON CONFLICT (owner_id, repo_id, check_name, month) DO UPDATE SET repo_name = excluded.repo_name, runs = ci_usage.runs + excluded.runs, \
     not_run = ci_usage.not_run + excluded.not_run, free_runs = ci_usage.free_runs + excluded.free_runs, \
     free_no_rates = ci_usage.free_no_rates + excluded.free_no_rates, free_roll = ci_usage.free_roll + excluded.free_roll, \
     free_probe = ci_usage.free_probe + excluded.free_probe, free_audit = ci_usage.free_audit + excluded.free_audit, free_unrunnable = ci_usage.free_unrunnable + excluded.free_unrunnable, \
     free_stopped = ci_usage.free_stopped + excluded.free_stopped, free_own_runner = ci_usage.free_own_runner + excluded.free_own_runner, preparing_ms = ci_usage.preparing_ms + excluded.preparing_ms, \
     running_ms = ci_usage.running_ms + excluded.running_ms, billed_ms = ci_usage.billed_ms + excluded.billed_ms, \
     cost_nanos = ci_usage.cost_nanos + excluded.cost_nanos, price_nanos = ci_usage.price_nanos + excluded.price_nanos, \
     roll_cost_nanos = ci_usage.roll_cost_nanos + excluded.roll_cost_nanos";

const COUNT: &str = "INSERT INTO ci_counters (repo_id, ran, skipped, reused, tested_tree, deferred, retried, saved_ms, audited, audit_wrong, since, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
     ON CONFLICT (repo_id) DO UPDATE SET ran = ci_counters.ran + excluded.ran, skipped = ci_counters.skipped + excluded.skipped, \
     reused = ci_counters.reused + excluded.reused, tested_tree = ci_counters.tested_tree + excluded.tested_tree, \
     deferred = ci_counters.deferred + excluded.deferred, retried = ci_counters.retried + excluded.retried, \
     saved_ms = ci_counters.saved_ms + excluded.saved_ms, audited = ci_counters.audited + excluded.audited, \
     audit_wrong = ci_counters.audit_wrong + excluded.audit_wrong, updated_at = excluded.updated_at";

const PASS: &str = "INSERT INTO ci_results (repo_id, check_name, landing, inputs, tree, changeset, stage, at, run) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) \
     ON CONFLICT (repo_id, check_name, landing, inputs) DO UPDATE SET tree = excluded.tree, changeset = excluded.changeset, stage = excluded.stage, at = excluded.at, run = excluded.run";

const LEARNED: &str = "INSERT INTO ci_history (repo_id, check_name, stats, updated_at) VALUES (?, ?, ?, ?) \
     ON CONFLICT (repo_id, check_name) DO UPDATE SET stats = excluded.stats, updated_at = excluded.updated_at";

/// Every row of one statement, in one round trip.
fn send(c: &Conn<'_>, sql: &str, rows: &[Row]) -> code_sql::Result<()> {
    if !rows.is_empty() {
        c.execute_many(sql, rows.iter())?;
    }
    Ok(())
}

fn apply(c: &Conn<'_>, items: &[Write]) -> code_sql::Result<Vec<Wrote>> {
    let t = now();
    let month = month_of(t);
    let mut out = vec![Wrote::Done; items.len()];
    // By owner, repo and check.
    let mut used: BTreeMap<(&str, &str, &str), Used<'_>> = BTreeMap::new();

    // Records, a repo's numbers taken at once.
    let mut wanted: BTreeMap<&str, i64> = BTreeMap::new();
    for w in items {
        if let Write::Create { repo, runs, .. } = w {
            *wanted.entry(repo).or_default() += runs.len() as i64;
        }
    }
    let mut next: BTreeMap<&str, i64> = BTreeMap::new();
    for (repo, n) in wanted.into_iter().filter(|(_, n)| *n > 0) {
        let after: i64 = c.query_row(NUMBERS, params![repo, n + 1, n], |r| r.get(0))?;
        next.insert(repo, after - n);
    }
    let mut created = Vec::new();
    for (w, out) in items.iter().zip(&mut out) {
        let Write::Create { repo, payer, runs } = w else { continue };
        let mut numbers = Vec::with_capacity(runs.len());
        for n in runs {
            let Some(at) = next.get_mut(repo.as_str()) else { break };
            let number = *at;
            *at += 1;
            numbers.push(number);
            let settled = n.status != CheckStatus::Queued;
            created.push(row![
                repo,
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
            ]);
            if settled {
                let u = used.entry((&payer.owner_id, repo, &n.check)).or_default();
                u.repo_name = &payer.repo_name;
                u.n[1] += 1;
            }
        }
        *out = Wrote::Numbers(numbers);
    }
    send(c, CREATE, &created)?;

    // Starts, each asked whether it was still queued.
    let mut starts = Vec::new();
    for (i, w) in items.iter().enumerate() {
        if let Write::Start { repo, number, node } = w {
            starts.push((i, row![t, node, PROCESS.as_str(), repo, number]));
        }
    }
    if !starts.is_empty() {
        let steps = starts.iter().map(|(_, r)| Ok((START, vec![r.values()?]))).collect::<code_sql::Result<Vec<_>>>()?;
        for ((i, _), n) in starts.iter().zip(c.execute_pipeline(&steps)?) {
            out[*i] = Wrote::Started(n > 0);
        }
    }

    // Ends, with what each adds to its owner's month and bill.
    let mut ends = Vec::new();
    let mut blocks: BTreeMap<(&str, &str), (&str, i64)> = BTreeMap::new();
    for w in items {
        let Write::End(e) = w else { continue };
        let f = &e.how;
        ends.push(row![
            e.decision.as_ref().map(|d| d.0.as_str()),
            e.decision.as_ref().map(|d| d.1.as_str()),
            f.status.map(|s| s.as_str()).unwrap_or("failure"),
            f.outcome,
            f.exit_code.map(i64::from),
            f.whose,
            f.about,
            f.summary,
            f.warm.as_ref().map(|w| w.0 as i64),
            f.warm.as_ref().map(|w| w.1.as_str()),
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
            f.charge.free.as_ref().map(|(_, why)| why.as_str()),
            f.charge.free.as_ref().map(|(kind, _)| kind.as_str()),
            f.stopped_by,
            f.runner.as_ref().map(|r| r.id.as_str()),
            f.runner.as_ref().map(|r| r.name.as_str()),
            t,
            e.repo,
            e.number,
        ]);
        // Charged to the owner, decided without running (a need blocked it), or ran or was tried
        // at no charge to the owner (roll's failure, a probe, cancelled).
        let owner = f.charge.to == "owner";
        let not_run = f.outcome == "not_run";
        let free = !owner && !not_run;
        // A free run is counted once more under its reason.
        let kind = f.charge.free.as_ref().map(|(k, _)| *k).filter(|_| free);
        let is = |k: Free| (kind == Some(k)) as i64;
        let theirs = |n: i64| if owner { n } else { 0 };
        let adds = [
            owner as i64,
            not_run as i64,
            free as i64,
            is(Free::NoRates),
            is(Free::Roll),
            is(Free::Probe),
            is(Free::Audit),
            is(Free::Unrunnable),
            is(Free::Stopped),
            is(Free::OwnRunner),
            theirs(f.preparing_ms.unwrap_or(0)),
            theirs(f.running_ms.unwrap_or(0)),
            theirs(f.charge.billed_ms),
            theirs(f.charge.cost),
            theirs(f.charge.price),
            if f.charge.to == "roll" { f.charge.cost } else { 0 },
        ];
        let u = used.entry((&e.payer.owner_id, &e.repo, &e.check)).or_default();
        u.repo_name = &e.payer.repo_name;
        for (n, add) in u.n.iter_mut().zip(adds) {
            *n += add;
        }
        if owner && e.payer.billed {
            let b = blocks.entry((&e.payer.owner_id, &e.repo)).or_default();
            b.0 = &e.payer.repo_name;
            b.1 += f.charge.millicpus.saturating_mul(f.charge.billed_ms);
        }
    }
    send(c, END, &ends)?;
    let mut rows = Vec::with_capacity(used.len());
    for ((owner, repo, check), u) in &used {
        let mut r = row![owner, repo, check, month, u.repo_name];
        r.extend(u.n.map(Value::Int));
        rows.push(r);
    }
    send(c, USED, &rows)?;
    bill::add(c, blocks.iter().map(|((owner, repo), (name, n))| (*owner, *repo, *name, *n)))?;

    // Each check's history, read once and written once.
    let mut learned: BTreeMap<&str, BTreeMap<&str, Vec<&Learned>>> = BTreeMap::new();
    for w in items {
        if let Write::Learn { repo, check, what } = w {
            learned.entry(repo).or_default().entry(check).or_default().push(what);
        }
    }
    let mut rows = Vec::new();
    for (repo, checks) in &learned {
        let names: Vec<&str> = checks.keys().copied().collect();
        let mut had: BTreeMap<String, Stats> = BTreeMap::new();
        for (list, args) in in_lists(&names) {
            let args: Vec<&str> = std::iter::once(*repo).chain(args).collect();
            let found = c.query(&format!("SELECT check_name, stats FROM ci_history WHERE repo_id = ? AND check_name IN ({list})"), args, |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            had.extend(found.into_iter().map(|(n, s)| (n, serde_json::from_str(&s).unwrap_or_default())));
        }
        for (check, what) in checks {
            let mut s = had.remove(*check).unwrap_or_default();
            what.iter().for_each(|w| w.add_to(&mut s));
            rows.push(row![repo, check, serde_json::to_string(&s).unwrap_or_default(), t]);
        }
    }
    send(c, LEARNED, &rows)?;

    let mut counted: BTreeMap<&str, Counters> = BTreeMap::new();
    for w in items {
        if let Write::Count { repo, n } = w {
            counted.entry(repo).or_default().add(n);
        }
    }
    let mut rows = Vec::new();
    for (repo, n) in &counted {
        let n = [n.ran, n.skipped, n.reused, n.tested_tree, n.deferred, n.retried, n.saved_ms, n.audited, n.audit_wrong];
        let mut r = row![repo];
        r.extend(n.map(|n| Value::Int(n as i64)));
        r.extend([Value::Int(t), Value::Int(t)]);
        rows.push(r);
    }
    send(c, COUNT, &rows)?;

    // The newest pass on the same inputs stands.
    let mut passes: BTreeMap<(&str, &str, bool, &str), &Pass> = BTreeMap::new();
    for w in items {
        if let Write::Pass { repo, check, inputs, pass } = w {
            passes.insert((repo, check, pass.landing, inputs), pass);
        }
    }
    let mut rows = Vec::new();
    for ((repo, check, landing, inputs), p) in &passes {
        rows.push(row![repo, check, *landing as i64, inputs, p.tree, p.changeset, p.stage, p.at, p.run]);
    }
    send(c, PASS, &rows)?;

    // What passes used. A runner disabled while it ran voided its passes: one kept after would
    // undo that.
    let mut enabled: BTreeMap<(&str, &str), bool> = BTreeMap::new();
    let mut classes: BTreeSet<(&str, &str, bool)> = BTreeSet::new();
    let mut rows = Vec::new();
    for w in items {
        let Write::Proof { repo, kept: k } = w else { continue };
        let mut standing = k.standing;
        if !k.runner.is_empty() {
            let key = (repo.as_str(), k.runner.as_str());
            if let Entry::Vacant(e) = enabled.entry(key) {
                let on: Option<String> = c.query_row("SELECT runner_id FROM ci_runner_repos WHERE repo_id = ? AND runner_id = ?", params![key.0, key.1], |r| r.get(0)).optional()?;
                e.insert(on.is_some());
            }
            standing &= enabled[&key];
        }
        classes.insert((repo, &k.check, k.landing));
        rows.push(row![repo, k.run, k.check, k.landing as i64, standing as i64, k.spec, k.changeset, k.stage, k.at, k.proof, k.runner]);
    }
    send(c, proof::KEEP_ONE, &rows)?;
    let mut rows = Vec::new();
    for (repo, check, landing) in &classes {
        rows.push(row![repo, check, *landing as i64, proof::KEEP as i64]);
    }
    send(c, proof::KEEP_NEWEST, &rows)?;
    Ok(out)
}
