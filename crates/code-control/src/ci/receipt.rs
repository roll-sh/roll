//! A change's receipt (docs/code/proofs.md, "The receipt"): in one answer, which checks ran on
//! its head, which passes still hold and what each one used, and which files it changes that no
//! check used. It says what roll knows and what it doesn't: a check whose files roll didn't
//! follow makes "nothing checked this" unknown, never a claim.

use super::proof::{Differs, Kept};
use super::risk::{self, Facts, Risk, TestEdits, no_code};
use super::runs::RunRow;
use crate::model::{Change, Check, CheckStatus, DecisionKind, RepoRow};
use crate::review::MergeBase;
use crate::{Code, Result, cs_id};
use crate::db::now;
use code_sql::params;
use code_store::{ChangesetId, FileDiff};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The most changed files listed; past it the receipt counts the rest.
const MAX_FILES: usize = 1000;
/// How far back a revert still says something about its files.
const REVERTED_LATELY_S: i64 = 30 * 24 * 3600;

impl Code {
    /// The files a change's head changes, as [`super::Stage::Change`] decides by: since its merge
    /// base; a landed one, what it landed. `None`: they can't be known in full.
    fn receipt_diffs(&self, r: &RepoRow, head: &ChangesetId) -> Result<Option<Vec<FileDiff>>> {
        Ok(match self.merge_base_of(r, head)? {
            MergeBase::At(at) if at == *head => Some(self.store.diff(&r.id, head)?),
            mb => self.changed_paths(r, mb, head)?,
        })
    }

    /// A path of `paths` that a revert landed lately put back.
    fn lately_reverted(&self, r: &RepoRow, paths: &[String]) -> Result<Option<String>> {
        let since = now() - REVERTED_LATELY_S;
        let landed: Vec<Option<String>> = self.db.sql().query(
            "SELECT landed_as FROM changes WHERE repo_id = ? AND state = 'landed' AND title LIKE 'Revert%' AND updated_at >= ? ORDER BY number DESC LIMIT 20",
            params![r.id, since],
            |x| x.get(0),
        )?;
        for cs in landed.into_iter().flatten() {
            let Some(cs) = self.store.resolve(&r.id, &cs)? else { continue };
            for d in self.store.diff(&r.id, &cs)? {
                if paths.iter().any(|p| p == d.path.as_str()) {
                    return Ok(Some(d.path.as_str().to_string()));
                }
            }
        }
        Ok(None)
    }

    /// `GET /v1/code/changes/{id}/receipt`.
    pub fn change_receipt(&self, r: &RepoRow, c: &Change) -> Result<Value> {
        Ok(self.receipt(r, c)?.0)
    }

    /// Whether the change is worth trying beyond its checks: anything its receipt doesn't call low
    /// risk. One that can't be read isn't.
    pub fn risky(&self, change: &str) -> bool {
        let read = || -> Result<bool> {
            let Some(c) = self.db.change(change)? else { return Ok(false) };
            let Some(r) = self.db.repo_by_id(&c.repo_id)? else { return Ok(false) };
            Ok(self.change_risk(&r, &c)?.level != risk::Level::Low)
        };
        read().unwrap_or(false)
    }

    pub(super) fn change_risk(&self, r: &RepoRow, c: &Change) -> Result<Risk> {
        Ok(self.receipt(r, c)?.1)
    }

    fn receipt(&self, r: &RepoRow, c: &Change) -> Result<(Value, Risk)> {
        let head = self.store.resolve_or_404(&r.id, &c.head)?;
        let diffs = self.receipt_diffs(r, &head)?;
        let files: Option<Vec<(String, Differs)>> = diffs.as_ref().map(|d| d.iter().map(|f| (f.path.as_str().to_string(), Differs::of(f))).collect());
        let tests: TestEdits = diffs.as_deref().map(super::look::test_edits).unwrap_or_default();
        let mut used: BTreeMap<&str, Kept> = BTreeMap::new();
        let mut checks = Vec::new();
        // Checks that passed with nobody knowing on which files, and why.
        let mut unknown: Vec<Value> = Vec::new();
        let (mut ran, mut held, mut waiting, mut failed) = (0, 0, 0, 0);
        for k in &c.checks {
            let d = k.decision.as_ref();
            let how = how(k);
            match how {
                "running" | "later" => waiting += 1,
                "failed" => failed += 1,
                "ran" => ran += 1,
                "still_valid" => held += 1,
                _ => {}
            }
            // The run whose pass this is: its own, or the one that stands for it.
            let run = d.and_then(|d| if d.kind == DecisionKind::Run { d.run } else { d.from_run }).map(|n| n as i64);
            let row: Option<RunRow> = run.and_then(|n| self.db.ci_run(&r.id, n).ok().flatten());
            let kept = if k.status == CheckStatus::Success { run.map(|n| self.db.ci_proof(&r.id, n)).transpose()?.flatten() } else { None };
            let unfollowed = match (&kept, k.status) {
                (_, s) if s != CheckStatus::Success => None,
                (Some(p), _) => p.proof.lost.first().cloned(),
                (None, _) if k.source != "runner" => Some("it ran outside roll".to_string()),
                (None, _) if row.as_ref().is_some_and(|w| w.runner.is_some()) => Some("it ran on a runner that didn't say".into()),
                (None, _) => Some("roll didn't follow its run".into()),
            };
            if let Some(why) = &unfollowed {
                unknown.push(json!({ "check": k.name, "why": why }));
            }
            checks.push(json!({
                "name": k.name,
                "source": k.source,
                "status": k.status,
                "how": how,
                "why": d.map(|d| d.reason.as_str()),
                "run": d.and_then(|d| d.run),
                // Where its pass comes from, when it isn't this head's own.
                "passed": row.as_ref().filter(|_| how == "still_valid").map(|w| json!({ "run": w.number, "changeset": w.changeset, "stage": w.stage, "at": w.finished_at, "ms": w.running_ms })),
                "ms": row.as_ref().and_then(|w| w.running_ms),
                "files": kept.as_ref().map(|p| p.proof.files()),
                // Why its pass will never stand for a later head.
                "always_runs": kept.as_ref().and_then(|p| p.proof.unfit()),
                "audit": d.is_some_and(|d| d.audit),
            }));
            if let Some(p) = kept {
                used.insert(&k.name, p);
            }
        }
        let settled = waiting == 0 && failed == 0;
        let mut unchecked: Vec<&str> = Vec::new();
        let listed: Option<Vec<Value>> = files.as_ref().map(|files| {
            files
                .iter()
                .map(|(path, how)| {
                    let by: Vec<&str> = used.iter().filter(|(_, k)| k.proof.read.contains(path)).map(|(n, _)| *n).collect();
                    // A removed file has nothing left to check.
                    let state = match () {
                        () if !by.is_empty() => "checked",
                        () if *how == Differs::Removed => "removed",
                        () if no_code(path) => "no_code",
                        // Nothing says so yet, or a check roll didn't follow may have.
                        () if !settled || !unknown.is_empty() => "unknown",
                        () => {
                            unchecked.push(path);
                            "unchecked"
                        }
                    };
                    json!({ "path": path, "state": state, "checked_by": by })
                })
                .collect()
        });
        let total = listed.as_ref().map(Vec::len);
        let shown = listed.map(|mut l| {
            // What nothing checked first: it's what a person has to look at.
            l.sort_by_key(|f| f["state"] != "unchecked");
            l.truncate(MAX_FILES);
            l
        });
        let counters = self.db.ci_counters(&r.id)?;
        let paths: Vec<String> = files.iter().flatten().map(|(p, _)| p.clone()).collect();
        let known = settled && unknown.is_empty();
        let settings = self.settings_cached(&r.id);
        let facts = Facts {
            protected: super::strict::protected(&settings, Some(&paths)),
            reverted: self.lately_reverted(r, &paths)?,
            tests: tests.clone(),
            unchecked: known.then_some(unchecked.len()),
            has_checks: !c.checks.is_empty(),
            paths,
        };
        let risk = risk::risk(&facts, &self.db.ci_stats(&r.id)?);
        let v = json!({
            "repo": r.full_name(),
            "change": c.number,
            "id": c.id,
            "head": cs_id(&head),
            "said": said(ran, held, failed, waiting, known, unchecked.len(), c.checks.is_empty()),
            "settled": settled,
            "checks": checks,
            "unknown": unknown,
            "unchecked": unchecked.len(),
            "files": shown,
            "files_total": total,
            // How often roll's own answer was wrong, of the ones it checked.
            "audits": { "checked": counters.audited, "wrong": counters.audit_wrong, "one_in": self.config.ci_runs.audit_one_in, "since": counters.since },
            "risk": risk,
            "tests": tests,
            "second_look": self.looks_view(r, c, &cs_id(&head))?,
            "preview": tried(r, c, &cs_id(&head)),
        });
        Ok((v, risk))
    }

    /// `GET …/ci/runs/{n}/files`: what a run used of its tree. `None`: nothing is known of it.
    pub fn run_files(&self, r: &RepoRow, run: &RunRow) -> Result<Value> {
        // A pass that stands for this run used them.
        let of = run.from_run.filter(|_| run.decision != DecisionKind::Run.as_str()).unwrap_or(run.number);
        let kept = self.db.ci_proof(&r.id, of)?;
        let p = kept.as_ref().map(|k| &k.proof);
        Ok(json!({
            "repo": r.full_name(),
            "run": run.number,
            "of": of,
            "known": p.is_some(),
            "read": p.map(|p| &p.read),
            "looked": p.map(|p| &p.looked),
            "listed": p.map(|p| &p.listed),
            "absent": p.map(|p| &p.absent),
            "network": p.map(|p| &p.network),
            "always_runs": p.and_then(|p| p.unfit()),
        }))
    }
}

/// The change running in its preview at this head, against the default branch's preview: errors
/// that one doesn't have, and routes slower than there. `None`: it wasn't compared at this head.
fn tried(r: &RepoRow, c: &Change, head: &str) -> Option<Value> {
    let p = c.preview.as_ref()?;
    let e = p.environment.as_ref().filter(|e| e.regressions_compared && e.head.as_deref() == Some(head))?;
    let (errors, slower) = (e.new_errors.as_ref(), e.slower_routes.as_ref());
    let against = errors.map(|n| &n.branch).or(slower.map(|s| &s.branch)).or(e.base_branch.as_ref()).unwrap_or(&r.default_branch);
    Some(json!({
        "url": p.url,
        "against": against,
        "new_errors": errors.map_or(0, |n| n.total),
        "errors": errors.map(|n| n.errors.as_slice()).unwrap_or_default(),
        "slower_routes": slower.map(|s| s.routes.as_slice()).unwrap_or_default(),
        // The same requests asked of both: `null` when none were (nothing served lately).
        "replay": e.replay,
    }))
}

/// Where a check stands on the head, as the receipt groups it.
fn how(k: &Check) -> &'static str {
    let kind = k.decision.as_ref().map(|d| d.kind);
    match (k.status, kind) {
        (CheckStatus::Queued | CheckStatus::Running, _) => "running",
        (CheckStatus::Failure, _) => "failed",
        (CheckStatus::Success, Some(DecisionKind::Reused | DecisionKind::TestedTree)) => "still_valid",
        (CheckStatus::Success, _) => "ran",
        (_, Some(DecisionKind::Deferred)) => "later",
        (_, Some(DecisionKind::Skipped)) => "not_affected",
        _ => "not_run",
    }
}

fn said(ran: usize, held: usize, failed: usize, waiting: usize, known: bool, unchecked: usize, none: bool) -> String {
    if none {
        return "Nothing checked this change.".into();
    }
    let n = |n: usize, one: &str, many: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {many}") };
    let mut parts = Vec::new();
    if failed > 0 {
        parts.push(n(failed, "check failed", "checks failed"));
    }
    if waiting > 0 {
        parts.push(n(waiting, "check hasn't finished", "checks haven't finished"));
    }
    if ran > 0 {
        parts.push(n(ran, "check ran", "checks ran"));
    }
    if held > 0 {
        parts.push(n(held, "earlier pass still holds", "earlier passes still hold"));
    }
    if parts.is_empty() {
        parts.push("no check had anything to do here".into());
    }
    let mut s = parts.join(", ");
    if known && unchecked > 0 {
        s = format!("{s}. {}", n(unchecked, "changed file wasn't used by any check", "changed files weren't used by any check"));
    }
    s[..1].to_uppercase() + &s[1..] + "."
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_says_what_happened_in_one_line() {
        assert_eq!(said(2, 3, 0, 0, true, 1, false), "2 checks ran, 3 earlier passes still hold. 1 changed file wasn't used by any check.");
        assert_eq!(said(1, 0, 1, 0, false, 4, false), "1 check failed, 1 check ran.", "nothing is claimed of files while a check fails");
        assert_eq!(said(0, 0, 0, 0, true, 0, true), "Nothing checked this change.");
        assert!(no_code("docs/a.MD") && no_code("LICENSE") && !no_code("src/a.ts") && !no_code("Dockerfile"));
    }
}
