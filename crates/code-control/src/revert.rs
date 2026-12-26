//! Broken default branch: find the changeset that broke it and revert it.
//!
//! Post-merge checks run on the newest head (landings coalesce), so when they fail, the culprit
//! is somewhere between the last green head and the failing one. [`Code::find_culprit`]
//! bisects that first-parent range, running only the checks that failed. [`Code::revert`]
//! writes the inverse of the culprit's changes on top of the culprit itself, so landing it
//! rebases it onto the current head with the usual 3-way merges: changes that landed later on
//! the same files are kept, or the revert conflicts.

use crate::model::{Change, CheckStatus, LandPolicy, Lane, RepoRow};
use crate::queue::TestResult;
use crate::{Caller, Code, Error, Result, cs_id};
use crate::settings::Settings;
use code_store::{ChangesetId, Edit, NewChangeset, Signature};
use futures::future::join_all;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use tracing::info;

/// Changesets between the last green head and a failing one that bisecting will consider.
const MAX_RANGE: usize = 10_000;
/// Heads tested at once while bisecting.
const PROBES: usize = 3;

impl Code {
    /// The first changeset after the repo's last green head (on `bad`'s first-parent chain)
    /// where any of `failing` fails. `None` without a known green ancestor of `bad`.
    pub async fn find_culprit(&self, r: &RepoRow, bad: &ChangesetId, failing: &BTreeSet<String>) -> anyhow::Result<Option<ChangesetId>> {
        let Some(green) = self.db.repo_queue(&r.id)?.last_green else { return Ok(None) };
        let Some(green) = self.store.resolve(&r.id, &green)? else { return Ok(None) };
        self.find_culprit_after(r, green, bad, failing).await
    }

    /// As [`Code::find_culprit`], from a head known not to fail them.
    pub async fn find_culprit_after(&self, r: &RepoRow, green: ChangesetId, bad: &ChangesetId, failing: &BTreeSet<String>) -> anyhow::Result<Option<ChangesetId>> {
        if green == *bad || !self.store.is_fp_ancestor(&r.id, &green, bad)? {
            return Ok(None);
        }
        // bad's first parents back to green, oldest first.
        let mut chain = Vec::new();
        let mut cur = *bad;
        while cur != green {
            if chain.len() >= MAX_RANGE {
                return Ok(None);
            }
            chain.push(cur);
            let Some(m) = self.store.meta(&r.id, &cur)? else { return Ok(None) };
            match m.cs.parents.first() {
                Some(p) => cur = *p,
                None => return Ok(None),
            }
        }
        chain.reverse();
        let settings = self.settings(r).await;
        // `chain[..lo]` passes and `chain[hi - 1]` fails. Each round asks several heads at once,
        // which costs a few runs more than halving one at a time and takes half the rounds.
        let (mut lo, mut hi) = (0usize, chain.len());
        while hi - lo > 1 {
            let steps = (hi - lo - 1).min(PROBES);
            let at: Vec<usize> = (1..=steps).map(|i| lo + (hi - lo) * i / (steps + 1)).collect();
            let answers = join_all(at.iter().map(|&mid| self.breaks_at(r, &settings, &chain[mid - 1], failing))).await;
            let (mut low, mut high) = (lo, hi);
            // The first that fails bounds it; nothing after that head matters. A step that
            // couldn't tell before it names no culprit: blaming from it could revert an innocent
            // change.
            for (&mid, broke) in at.iter().zip(answers) {
                match broke? {
                    Some(true) => {
                        high = mid;
                        break;
                    }
                    Some(false) => low = mid,
                    None => return Ok(None),
                }
            }
            (lo, hi) = (low, high);
        }
        Ok(Some(chain[hi - 1]))
    }

    /// Whether any of `failing` fails at `cs`; `None` when a step didn't finish, or that roll
    /// couldn't run.
    async fn breaks_at(&self, r: &RepoRow, settings: &Settings, cs: &ChangesetId, failing: &BTreeSet<String>) -> anyhow::Result<Option<bool>> {
        let result: TestResult = self.test_at(r, settings, cs, Some(failing), None, crate::queue::Under::base_now()).await?;
        if result.incomplete {
            info!(repo = %r.full_name(), changeset = %cs_id(cs), "a bisecting step didn't complete");
            return Ok(None);
        }
        // A step fails only for a check that ran and failed there; any other non-pass (a
        // check its roll.toml doesn't declare, a plan that failed) can't decide it.
        if result.checks.iter().any(|k| failing.contains(&k.name) && k.status == CheckStatus::Failure && k.ran()) {
            return Ok(Some(true));
        }
        if !result.failed().is_disjoint(failing) {
            info!(repo = %r.full_name(), changeset = %cs_id(cs), "a bisecting step couldn't tell");
            return Ok(None);
        }
        Ok(Some(false))
    }

    /// A change that undoes `culprit`, linked to `work_item`. `why` goes into its description.
    /// With `suggestion`, the work item stays as it is (open for an agent) instead of moving to
    /// `review`.
    pub async fn revert(&self, r: &RepoRow, culprit: &ChangesetId, work_item: Option<&str>, why: &str, suggestion: bool) -> Result<Change> {
        let m = self.store.meta(&r.id, culprit)?.ok_or_else(|| Error::NotFound(format!("changeset {}", cs_id(culprit))))?;
        let parent = *m.cs.parents.first().ok_or_else(|| Error::Unprocessable("the first changeset can't be reverted".into()))?;
        let mut edits = Vec::with_capacity(m.cs.files.len());
        for path in m.cs.files.keys() {
            let edit = match self.store.entry(&r.id, &parent, path.as_str())? {
                Some(e) => match e.file_mode() {
                    Some(mode) => Edit::Blob { oid: e.oid, mode },
                    // It replaced a directory: the directory's files come back through their
                    // own entries (the culprit deleted each of them).
                    None => Edit::Delete,
                },
                None => Edit::Delete,
            };
            edits.push((path.clone(), edit));
        }
        let subject = m.cs.summary();
        let git = self.store.derive_git(&r.id, culprit)?.0.hex();
        let message = format!("Revert \"{subject}\"\n\nThis reverts {} (git {git}).\n\n{why}\n", cs_id(culprit));
        let cs = self
            .store
            .create_changeset(
                &r.id,
                NewChangeset {
                    base: Some(*culprit),
                    other_parents: Vec::new(),
                    author: Signature::now("roll", "code@roll.sh"),
                    committer: None,
                    message,
                    edits,
                },
            )
            .await?;
        let input = json!({
            "title": format!("Revert: {subject}"),
            "body": format!("Reverts `{}` ({git}).\n\n{why}", cs_id(culprit)),
            "changeset": cs_id(&cs),
            "work_item": work_item,
            "author": "roll",
        });
        let c = self.create_change_with(r, &Caller::Admin, &input, None, crate::service::Made { start_work: !suggestion, ..Default::default() }).await?;
        info!(repo = %r.full_name(), change = c.number, culprit = %cs_id(culprit), "opened a revert");
        Ok(c)
    }

    /// A landed pull request undone (GitHub's Revert button): a new pull request, `caller`'s, that
    /// sets every file its landing touched back to what the default branch had before it
    /// (`Store::revert_branch` on the changeset it landed as, so landing it merges 3-way onto what
    /// landed since). What landed is read from the branch, never from the pull request's own
    /// head: a rebased or squashed landing's commits aren't the head's. Not landed: it's reviewed
    /// and landed like any other. 409 unless it landed, `nothing_to_revert` when it changed
    /// nothing, `revert_too_long` past what a revert reads, `revert_unknown` for a landing roll
    /// can't place (one before roll kept where it landed, not a fast-forward or a squash).
    pub async fn revert_change(&self, r: &RepoRow, caller: &Caller, c: &Change) -> Result<Change> {
        if c.state != crate::model::ChangeState::Landed {
            return Err(Error::Conflict(format!("change {} hasn't landed: close it instead", c.number)));
        }
        let (landed, onto) = self.landed_range(r, c)?;
        let title = c.title.trim();
        let message = format!("Revert \"{title}\" (#{n})\n\nThis reverts pull request #{n}.\n", n = c.number);
        let cs = match self.store.revert_branch(&r.id, &landed, &onto, self.signature(caller, None), message).await.map_err(Error::Internal)? {
            Ok(cs) if cs == landed => return Err(Error::Coded(409, "nothing_to_revert", format!("change {} changed nothing to revert", c.number))),
            Ok(cs) => cs,
            Err(_) => {
                return Err(Error::Coded(409, "revert_too_long", format!("change {} has more than {} commits over its base to revert", c.number, code_store::REBASE_MAX)));
            }
        };
        let input = json!({
            "title": format!("Revert \"{title}\""),
            "body": format!("Reverts #{}.", c.number),
            "changeset": cs_id(&cs),
        });
        let made = self.create_change(r, caller, &input, None).await?;
        info!(repo = %r.full_name(), change = made.number, reverts = c.number, "opened a revert of a pull request");
        Ok(made)
    }

    /// What a landed change put on the default branch: the changeset it landed as and the head it
    /// landed onto. A change landed before roll kept the head: a fast-forward's own (its head is
    /// what landed) or a squash's (one changeset, onto its first parent); any other is
    /// `revert_unknown`. Merged on its host with no landing roll saw: its own head over its base.
    fn landed_range(&self, r: &RepoRow, c: &Change) -> Result<(ChangesetId, ChangesetId)> {
        let head = self.store.resolve_or_404(&r.id, &c.head)?;
        let Some(landed) = &c.landed_as else {
            // Merged on its host: its head is what landed only when the host fast-forwarded or
            // merged it as is (the head is in the default branch's history); a squash or a rebase
            // there made commits roll can't place.
            let tip = self.store.get_ref(&r.id, &format!("refs/heads/{}", r.default_branch))?;
            if !tip.is_some_and(|t| self.store.is_ancestor(&r.id, &head, &t).unwrap_or(false)) {
                return Err(Error::Coded(409, "revert_unknown", format!("change {} was merged on its host in a way roll can't place: revert it there", c.number)));
            }
            return Ok((head, self.store.resolve_or_404(&r.id, &c.base)?));
        };
        let landed = self.store.resolve_or_404(&r.id, landed)?;
        let onto: Option<String> = self.db.sql().query_row("SELECT landed_onto FROM changes WHERE id = ?", code_sql::params![c.id], |x| x.get(0))?;
        if let Some(onto) = onto {
            return Ok((landed, self.store.resolve_or_404(&r.id, &onto)?));
        }
        if landed == head {
            return Ok((head, self.store.resolve_or_404(&r.id, &c.base)?));
        }
        if c.land_method.as_deref() == Some("squash")
            && let Some(parent) = self.store.meta(&r.id, &landed)?.and_then(|m| m.cs.parents.first().copied())
        {
            return Ok((landed, parent));
        }
        Err(Error::Coded(409, "revert_unknown", format!("change {} landed before roll kept where: revert its commits by hand", c.number)))
    }

    /// Land a revert the repo's way: directly (`post_merge`) or first in the queue (`queue`).
    pub async fn land_revert(&self, r: &RepoRow, c: &Change) -> Result<Value> {
        match r.land_policy {
            LandPolicy::Queue => self.enqueue_by(r, c, Lane::Urgent, Some("roll"), None).await,
            LandPolicy::PostMerge => self.land_change(r, &Caller::Admin, c, false, Lane::Urgent).await,
        }
    }
}
