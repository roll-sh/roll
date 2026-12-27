//! What roll CI keeps per repo: passes that may stand for later runs (`ci_results`), each
//! check's history (`ci_history`) and how many runs its decisions saved (`ci_counters`).

use super::history::Stats;
use super::writes::{Learned, Write};
use crate::Result;
use crate::db::{Db, now};
use code_sql::{OptionalExtension, params};
use serde::Serialize;
use std::collections::BTreeMap;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS ci_results (
    repo_id TEXT NOT NULL,
    check_name TEXT NOT NULL,
    landing INTEGER NOT NULL,
    inputs TEXT NOT NULL,
    tree TEXT NOT NULL,
    changeset TEXT NOT NULL,
    stage TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (repo_id, check_name, landing, inputs)
);
CREATE INDEX IF NOT EXISTS ci_results_newest ON ci_results (repo_id, check_name, landing, at);
CREATE TABLE IF NOT EXISTS ci_history (
    repo_id TEXT NOT NULL,
    check_name TEXT NOT NULL,
    stats TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (repo_id, check_name)
);
CREATE TABLE IF NOT EXISTS ci_counters (
    repo_id TEXT PRIMARY KEY,
    ran INTEGER NOT NULL DEFAULT 0,
    skipped INTEGER NOT NULL DEFAULT 0,
    reused INTEGER NOT NULL DEFAULT 0,
    tested_tree INTEGER NOT NULL DEFAULT 0,
    deferred INTEGER NOT NULL DEFAULT 0,
    retried INTEGER NOT NULL DEFAULT 0,
    saved_ms INTEGER NOT NULL DEFAULT 0,
    audited INTEGER NOT NULL DEFAULT 0,
    audit_wrong INTEGER NOT NULL DEFAULT 0,
    since INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
"#;

/// A pass kept for reuse.
#[derive(Clone, Debug)]
pub struct Pass {
    /// From a run that decides a landing (the merge queue, the default branch), not a change
    /// head's: only these may stand for one.
    pub landing: bool,
    /// The root tree it ran on (git tree id).
    pub tree: String,
    pub changeset: String,
    pub stage: String,
    pub at: i64,
    /// The run record of the pass, when it has one.
    pub run: Option<i64>,
}

/// What a repo's decisions did (`GET …/ci`).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Counters {
    /// Runs that happened (a retry is a second run).
    pub ran: u64,
    /// Not run: nothing the check reads changed, or a check it needs failed.
    pub skipped: u64,
    /// Not run: a pass on the same inputs stood for it.
    pub reused: u64,
    /// Not run: this exact tree had passed it.
    pub tested_tree: u64,
    /// Left to a later stage.
    pub deferred: u64,
    pub retried: u64,
    /// The runs avoided, at each check's average run time.
    pub saved_ms: u64,
    /// Runs a pass would have stood for that roll ran anyway to check it, and how many of them
    /// failed: how often roll's answer was wrong.
    pub audited: u64,
    pub audit_wrong: u64,
    /// When counting started.
    pub since: Option<i64>,
}

impl Counters {
    pub(super) fn add(&mut self, n: &Counters) {
        self.ran += n.ran;
        self.skipped += n.skipped;
        self.reused += n.reused;
        self.tested_tree += n.tested_tree;
        self.deferred += n.deferred;
        self.retried += n.retried;
        self.saved_ms += n.saved_ms;
        self.audited += n.audited;
        self.audit_wrong += n.audit_wrong;
    }
}

impl Db {
    /// The newest pass on these inputs since `newer_than`; with `landing_only`, only a landing's.
    pub(crate) fn ci_pass(&self, repo: &str, check: &str, inputs: &str, newer_than: i64, landing_only: bool) -> Result<Option<Pass>> {
        Ok(self
            .sql()
            .query_row(
                "SELECT tree, changeset, stage, at, landing, run FROM ci_results WHERE repo_id = ? AND check_name = ? AND inputs = ? AND at >= ? AND landing >= ? \
                 ORDER BY landing DESC, at DESC LIMIT 1",
                params![repo, check, inputs, newer_than, landing_only as i64],
                |r| Ok(Pass { tree: r.get(0)?, changeset: r.get(1)?, stage: r.get(2)?, at: r.get(3)?, landing: r.get::<_, i64>(4)? != 0, run: r.get(5)? }),
            )
            .optional()?)
    }

    /// Keep a pass.
    pub(crate) fn put_ci_pass(&self, repo: &str, check: &str, inputs: &str, p: &Pass) -> Result<()> {
        self.ci.write(self.sql(), Write::Pass { repo: repo.into(), check: check.into(), inputs: inputs.into(), pass: p.clone() })?;
        Ok(())
    }

    /// Drop a check's passes of one class older than `older_than`, and all but its newest `keep`.
    pub(crate) fn prune_ci_passes(&self, repo: &str, check: &str, landing: bool, keep: usize, older_than: i64) -> Result<()> {
        let landing = landing as i64;
        self.sql().execute(
            "DELETE FROM ci_results WHERE repo_id = ?1 AND check_name = ?2 AND landing = ?3 AND (at < ?4 OR inputs NOT IN \
             (SELECT inputs FROM ci_results WHERE repo_id = ?1 AND check_name = ?2 AND landing = ?3 ORDER BY at DESC LIMIT ?5))",
            params![repo, check, landing, older_than, keep as i64],
        )?;
        Ok(())
    }

    /// Drop a repo's passes of checks not in `declared` (the default branch's).
    pub(crate) fn prune_undeclared_passes(&self, repo: &str, declared: &[String]) -> Result<()> {
        let names: Vec<String> = self.sql().query("SELECT DISTINCT check_name FROM ci_results WHERE repo_id = ?", [repo], |r| r.get(0))?;
        for n in names.iter().filter(|n| !declared.contains(n)) {
            self.sql().execute("DELETE FROM ci_results WHERE repo_id = ? AND check_name = ?", params![repo, n])?;
        }
        Ok(())
    }

    pub(crate) fn ci_stats(&self, repo: &str) -> Result<BTreeMap<String, Stats>> {
        let rows: Vec<(String, String)> = self.sql().query("SELECT check_name, stats FROM ci_history WHERE repo_id = ?", [repo], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.into_iter().map(|(n, s)| (n, serde_json::from_str(&s).unwrap_or_default())).collect())
    }

    /// Add what a run said to its check's statistics.
    pub(crate) fn learn_ci(&self, repo: &str, check: &str, what: Learned) -> Result<()> {
        self.ci.write(self.sql(), Write::Learn { repo: repo.into(), check: check.into(), what })?;
        Ok(())
    }

    /// Change one check's statistics (read and written in one transaction).
    pub fn update_ci_stats(&self, repo: &str, check: &str, f: impl Fn(&mut Stats)) -> Result<()> {
        Ok(self.write(|c| {
            let old: Option<String> = c.query_row("SELECT stats FROM ci_history WHERE repo_id = ? AND check_name = ?", params![repo, check], |r| r.get(0)).optional()?;
            let mut s: Stats = old.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
            f(&mut s);
            let text = serde_json::to_string(&s).unwrap_or_default();
            c.execute(
                "INSERT INTO ci_history (repo_id, check_name, stats, updated_at) VALUES (?, ?, ?, ?) \
                 ON CONFLICT (repo_id, check_name) DO UPDATE SET stats = excluded.stats, updated_at = excluded.updated_at",
                params![repo, check, text, now()],
            )?;
            Ok(())
        })?)
    }

    pub(crate) fn add_ci_counters(&self, repo: &str, n: &Counters) -> Result<()> {
        if *n == Counters::default() {
            return Ok(());
        }
        self.ci.write(self.sql(), Write::Count { repo: repo.into(), n: n.clone() })?;
        Ok(())
    }

    pub fn ci_counters(&self, repo: &str) -> Result<Counters> {
        Ok(self
            .sql()
            .query_row(
                "SELECT ran, skipped, reused, tested_tree, deferred, retried, saved_ms, audited, audit_wrong, since FROM ci_counters WHERE repo_id = ?",
                [repo],
                |r| {
                    let n = |i: usize| -> code_sql::Result<u64> { Ok(r.get::<_, i64>(i)?.max(0) as u64) };
                    Ok(Counters { ran: n(0)?, skipped: n(1)?, reused: n(2)?, tested_tree: n(3)?, deferred: n(4)?, retried: n(5)?, saved_ms: n(6)?, audited: n(7)?, audit_wrong: n(8)?, since: Some(r.get(9)?) })
                },
            )
            .optional()?
            .unwrap_or_default())
    }
}
