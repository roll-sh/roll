//! GitHub → roll for what no delivery brought (docs/code/architecture.md, "Catching up"): a
//! connected repo's owner compares GitHub's branch heads (`git ls-remote` with the installation's
//! credentials) and the pull requests updated since its last look with roll's state, and ingests
//! what's missing through the code paths webhooks use ([`sync::handle_push`],
//! [`ingest::upsert_change`]). It runs when the owner takes the repo (after a restart, a handoff or an
//! outage) and every [`super::Options::reconcile_every`], holding the repo's delivery lock so it
//! never races a webhook for the same push.
//!
//! - The default branch always goes through the push path: a fast-forward lands, both sides
//!   moved merges, roll ahead is nothing; and the mirror re-observes GitHub's head. A mirror that
//!   stopped because GitHub had commits roll never saw resumes once they're ingested.
//! - Another branch is brought level when roll's isn't GitHub's head or past it
//!   ([`ingest::stale_refs`]), as a push from where roll's branch is. Branches only roll has stay
//!   (roll doesn't mirror them).
//! - Pull requests into the default branch updated since the last look (and a margin) are
//!   upserted unless their change already matches. A look with a failure doesn't move the mark,
//!   so the next one tries again.

use super::{Hub, link_of, mark, set_mark, sync};
use crate::hosts::ingest;
use crate::{Code, Result};
use code_github::mapping;
use std::sync::Arc;
use std::time::Duration;

/// How far back a repo never reconciled looks for pull requests (GitHub's own redelivery window).
const FIRST_LOOK: i64 = 3 * 24 * 3600;
/// Pull requests updated this long before the last look count again (clocks, in-flight updates).
const MARGIN: i64 = 5 * 60;

fn key(repo_id: &str) -> String {
    format!("reconciled:{repo_id}")
}

/// What one look ingested.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Reconciled {
    pub branches: usize,
    pub pulls: usize,
}

/// Start a connected repo's reconcile loop on its owner (idempotent): at once when `now`
/// (taking the repo), else first after a period (right after its import, which read everything).
pub(crate) fn start(code: &Arc<Code>, repo_id: &str, now: bool) {
    let Some(hub) = code.github_hub().cloned() else { return };
    if !code.owns_repo(repo_id) || tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    if !now && matches!(mark(code, &key(repo_id)), Ok(None)) {
        let _ = set_mark(code, &key(repo_id), &(crate::db::now() - MARGIN).to_string());
    }
    if !hub.reconcilers.lock().insert(repo_id.to_string()) {
        return;
    }
    let every = hub.opts.reconcile_every;
    let (me, id) = (Arc::downgrade(code), repo_id.to_string());
    let task = tokio::spawn(async move {
        if !now {
            tokio::time::sleep(every).await;
        }
        loop {
            let Some(code) = me.upgrade() else { return };
            if !hub.reconcilers.lock().contains(&id) || !code.owns_repo(&id) {
                break;
            }
            match code.while_owner(&id, reconcile(&code, &hub, &id)).await {
                None => break,
                Some(Ok(_)) => {}
                Some(Err(e)) => tracing::warn!(repo = %id, error = %e, "reconciling with GitHub; trying again later"),
            }
            drop(code);
            tokio::time::sleep(every.max(Duration::from_millis(100))).await;
        }
        hub.reconcilers.lock().remove(&id);
    });
    code.track(repo_id, task.abort_handle());
}

/// One look: branches, then pull requests (a PR adopts its branch's change).
pub(super) async fn reconcile(code: &Arc<Code>, hub: &Hub, repo_id: &str) -> Result<Reconciled> {
    let mut done = Reconciled::default();
    let r = code.repo_by_id(repo_id)?;
    let Some(link) = link_of(&r).filter(|l| l.connected) else { return Ok(done) };
    if r.import.as_ref().and_then(|i| i["state"].as_str()) != Some("done") {
        return Ok(done);
    }
    let lock = hub.inbox_locks.lock().entry(repo_id.to_string()).or_default().clone();
    let _one = lock.lock().await;
    let started = crate::db::now();
    let since = mark(code, &key(repo_id))?.and_then(|v| v.parse::<i64>().ok()).unwrap_or(started - FIRST_LOOK);

    // A failure isn't passed over: the look's mark only moves when everything went in.
    let mut failed = 0;
    let side = sync::GitHubSide { hub, link: &link };
    for p in ingest::stale_refs(code, &side, &r).await? {
        match sync::handle_push(code, hub, &r, &link, &p).await {
            Ok(()) => done.branches += 1,
            Err(e) => {
                failed += 1;
                tracing::warn!(repo = %r.full_name(), r#ref = %p.ref_name, error = %e, "reconciling a branch with GitHub");
            }
        }
    }

    let gh = |e: code_github::Error| crate::Error::Internal(e.into());
    let prs = hub.client.pull_requests_updated_since(link.installation_id, &link.owner, &link.repo, (since - MARGIN).max(0) as u64).await.map_err(gh)?;
    let r = code.repo_by_id(repo_id)?;
    for pr in &prs {
        let d = mapping::pull_request_draft(pr);
        if d.base_ref != r.default_branch || ingest::change_in_sync(code, &side, &r, &d)? {
            continue;
        }
        match ingest::upsert_change(code, &sync::GitHubSide { hub, link: &link }, &r, &d).await {
            Ok(()) => done.pulls += 1,
            Err(e) => {
                failed += 1;
                tracing::warn!(repo = %r.full_name(), pr = d.number, error = %e, "reconciling a pull request with GitHub");
            }
        }
    }
    if failed == 0 {
        set_mark(code, &key(repo_id), &started.to_string())?;
    }
    if done != Reconciled::default() {
        tracing::info!(repo = %r.full_name(), branches = done.branches, pulls = done.pulls, "caught up with GitHub");
    }
    Ok(done)
}

impl Code {
    /// Tests: reconcile a connected repo with GitHub now (on its owner).
    #[doc(hidden)]
    pub async fn github_reconcile_now(self: &Arc<Self>, repo_id: &str) -> Result<Reconciled> {
        let hub = self.github_hub().cloned().ok_or_else(|| crate::Error::NotFound("GitHub App".into()))?;
        reconcile(self, &hub, repo_id).await
    }
}
