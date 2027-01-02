//! GitHub → roll for what no delivery brought (docs/code/architecture.md, "Catching up"): a
//! connected repo's owner compares GitHub's branch heads (`git ls-remote` with the installation's
//! credentials) and the pull requests updated since its last look with roll's state, and ingests
//! what's missing through the code paths webhooks use ([`sync::handle_push`],
//! [`ingest::upsert_change`]). It runs when the owner takes the repo (after a restart, a handoff or an
//! outage) and every [`super::Options::reconcile_every`].
//!
//! - The default branch always goes through the push path: a fast-forward lands, both sides
//!   moved merges, roll ahead is nothing; and the mirror re-observes GitHub's head. A mirror that
//!   stopped because GitHub had commits roll never saw resumes once they're ingested.
//! - Another branch is brought level when roll's isn't GitHub's head or past it
//!   ([`ingest::stale_refs`]), as a push from where roll's branch is. Branches only roll has stay
//!   (roll doesn't mirror them).
//! - Pull requests updated since the last look (and a margin), into any branch, are upserted
//!   unless their change already matches. A look with a failure doesn't move the mark,
//!   so the next one tries again.
//!
//! Deliveries don't wait for it: it asks GitHub and fetches commits without the repo's delivery lock, and takes that for one branch
//! or pull request at a time. What GitHub answered may be older by then than a delivery handled meanwhile, so it compares what was
//! heard last of the item ([`inbox::heard`]) before the question and under the lock, and asks again if that isn't the same.
//!
//! A look ends after [`super::Options::reconcile_limit`], or when the repo starts moving to another node. The next one goes on from
//! there ([`Progress`]); a branch or a pull request in the middle of which it ended comes last from then on, so it keeps
//! nothing else waiting.

use super::{Hub, Link, clear_mark, inbox, link_of, mark, set_mark, sync};
use crate::hosts::ingest::{self, Until};
use crate::model::RepoRow;
use crate::{Code, Error, Result};
use code_forge::{ChangeDraft, ChangeState, PushDraft};
use code_github::mapping;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

/// How far back a repo never reconciled looks for pull requests (GitHub's own redelivery window).
const FIRST_LOOK: i64 = 3 * 24 * 3600;
/// Pull requests updated this long before the last look count again (clocks, in-flight updates).
const MARGIN: i64 = 5 * 60;
/// How soon a look that ended at its limit goes on.
const CUT_AGAIN: Duration = Duration::from_secs(30);
/// How often an item is asked for again when a delivery about it came in between. After that it's left to the deliveries.
const ASK_AGAIN: usize = 3;

fn key(repo_id: &str) -> String {
    format!("reconciled:{repo_id}")
}

fn progress_key(repo_id: &str) -> String {
    format!("reconciling:{repo_id}")
}

/// What one look ingested.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Reconciled {
    pub branches: usize,
    pub pulls: usize,
    /// It ended before it was through: the next one goes on.
    pub cut: bool,
}

/// How far the looks since the last mark came. Kept with the marks: the repo's next owner goes on from it.
#[derive(Debug, Serialize, Deserialize)]
struct Progress {
    /// When the first of them began: the mark, once everything went in.
    started: i64,
    /// The page of pull requests to read next; `None` once the list was read. One that is updated meanwhile moves to the front and the
    /// others back, so none is passed over, and the next look has the updated one.
    page: Option<u32>,
    /// Something didn't go in.
    failed: bool,
    /// What the time ended in the middle of ([`inbox::branch_item`], [`inbox::pull_item`]), the longest ago first.
    late: Vec<String>,
}

impl Progress {
    fn new(late: Vec<String>) -> Progress {
        Progress { started: crate::db::now(), page: Some(1), failed: false, late }
    }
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
            let mut wait = every;
            match code.while_owner_briefly(&id, reconcile(&code, &hub, &id)).await {
                None => break,
                Some(Ok(done)) if done.cut => wait = wait.min(CUT_AGAIN),
                Some(Ok(_)) => {}
                Some(Err(e)) => tracing::warn!(repo = %id, error = %e, "reconciling with GitHub; trying again later"),
            }
            drop(code);
            tokio::time::sleep(wait.max(Duration::from_millis(100))).await;
        }
        hub.reconcilers.lock().remove(&id);
    });
    code.track(repo_id, task.abort_handle());
}

/// One look: branches, then pull requests (a PR adopts its branch's change), then what a look ended in the middle of.
pub(super) async fn reconcile(code: &Arc<Code>, hub: &Hub, repo_id: &str) -> Result<Reconciled> {
    let r = code.repo_by_id(repo_id)?;
    let Some(link) = link_of(&r).filter(|l| l.connected) else { return Ok(Reconciled::default()) };
    if r.import.as_ref().and_then(|i| i["state"].as_str()) != Some("done") {
        return Ok(Reconciled::default());
    }
    let until = match code.cluster() {
        None => Until::new(hub.opts.reconcile_limit, std::future::pending()),
        Some(c) => match c.guard(repo_id) {
            Some(g) => Until::new(hub.opts.reconcile_limit, g.ending()),
            // It's moving to another node.
            None => return Ok(Reconciled { cut: true, ..Default::default() }),
        },
    };
    inbox::forget_heard(code, repo_id)?;
    let progress = mark(code, &progress_key(repo_id))?.and_then(|v| serde_json::from_str(&v).ok()).unwrap_or_else(|| Progress::new(Vec::new()));
    let lock = hub.inbox_locks.lock().entry(repo_id.to_string()).or_default().clone();
    let mut look = Look { code, hub, r, link, until, lock, progress, branches: false, done: Reconciled::default() };
    hub.looking.lock().insert(repo_id.to_string());
    let went = look.go().await;
    hub.looking.lock().remove(repo_id);
    let (at, mut done) = (look.progress, look.done);
    let through = look.branches && at.page.is_none();
    if through && !at.failed && at.late.is_empty() {
        set_mark(code, &key(repo_id), &at.started.to_string())?;
    }
    if !through {
        set_mark(code, &progress_key(repo_id), &serde_json::to_string(&at).map_err(anyhow::Error::from)?)?;
    } else if at.late.is_empty() {
        clear_mark(code, &progress_key(repo_id))?;
    } else {
        set_mark(code, &progress_key(repo_id), &serde_json::to_string(&Progress::new(at.late)).map_err(anyhow::Error::from)?)?;
    }
    if done.branches + done.pulls > 0 {
        tracing::info!(repo = %look.r.full_name(), branches = done.branches, pulls = done.pulls, "caught up with GitHub");
    }
    match went {
        Err(e) if !look.until.is_over() => Err(e),
        _ => {
            done.cut = !through;
            Ok(done)
        }
    }
}

struct Look<'a> {
    code: &'a Arc<Code>,
    hub: &'a Hub,
    r: RepoRow,
    link: Link,
    until: Until,
    /// The repo's delivery lock.
    lock: Arc<tokio::sync::Mutex<()>>,
    progress: Progress,
    /// The branches were gone through: by every look, as they cost one question when they're level.
    branches: bool,
    done: Reconciled,
}

impl Look<'_> {
    async fn go(&mut self) -> Result<()> {
        self.level(None).await?;
        self.branches = true;
        self.pulls().await?;
        // One by one in their order, whatever they are: one that takes the rest of the time again goes behind the others.
        for item in self.progress.late.clone() {
            let went = match item.strip_prefix("pull/").and_then(|n| n.parse().ok()) {
                None => self.level(Some(&item)).await,
                Some(number) => self.late_pull(number).await,
            };
            self.went(&item, went)?;
        }
        Ok(())
    }

    async fn late_pull(&mut self, number: u64) -> Result<()> {
        let heard = inbox::heard(self.code, &self.r.id)?;
        let d = self.pull_now(number).await?;
        self.done.pulls += self.pull(&heard, d).await? as usize;
        Ok(())
    }

    fn side<'b>(&'b self, link: &'b Link) -> sync::GitHubSide<'b> {
        sync::GitHubSide { hub: self.hub, link, until: Some(&self.until) }
    }

    /// How an item went. The look goes on after one that failed, and ends (`Err`) with one that took the rest of its time.
    fn went(&mut self, item: &str, went: Result<()>) -> Result<()> {
        self.progress.late.retain(|i| i != item);
        let Err(e) = went else { return Ok(()) };
        if self.until.is_over() {
            self.progress.late.push(item.into());
            return Err(e);
        }
        self.progress.failed = true;
        tracing::warn!(repo = %self.r.full_name(), item, error = %e, "reconciling with GitHub");
        Ok(())
    }

    /// The repo and its link as they are now: a delivery may have changed them.
    fn now(&self) -> Result<(RepoRow, Link)> {
        let r = self.code.repo_by_id(&self.r.id)?;
        let link = link_of(&r).filter(|l| l.connected).ok_or_else(|| Error::Unavailable("the repository isn't connected to GitHub any more".into()))?;
        Ok((r, link))
    }

    /// Bring the branches level, without those a look ended in the middle of, or only `late`, which is one of those.
    async fn level(&mut self, late: Option<&str>) -> Result<()> {
        // A branch that a delivery was about meanwhile is looked at again, by itself.
        let mut only: Option<HashSet<String>> = None;
        for _ in 0..ASK_AGAIN {
            let heard = inbox::heard(self.code, &self.r.id)?;
            let mut refs = ingest::host_refs(&self.side(&self.link)).await?;
            let mut again = HashSet::new();
            let stale = {
                let _one = self.until.wait(self.lock.lock()).await?;
                let newest = inbox::heard(self.code, &self.r.id)?;
                refs.refs.retain(|rf| {
                    let same = newest.get(&rf.name) == heard.get(&rf.name);
                    if !same {
                        again.insert(rf.name.clone());
                    }
                    same
                });
                let (r, link) = self.now()?;
                ingest::stale_in(self.code, &self.side(&link), &r, &refs)?
            };
            let was_late: HashSet<String> = self.progress.late.iter().cloned().collect();
            let asked = |p: &&PushDraft| late.map_or_else(|| !was_late.contains(&p.ref_name), |l| l == p.ref_name);
            for p in stale.iter().filter(asked).filter(|p| only.as_ref().is_none_or(|o| o.contains(&p.ref_name))) {
                let went = self.branch(heard.get(&p.ref_name), p).await;
                if let Ok(false) = went {
                    again.insert(p.ref_name.clone());
                }
                self.done.branches += matches!(went, Ok(true)) as usize;
                self.went(&p.ref_name, went.map(drop))?;
            }
            again.retain(|i| only.as_ref().is_none_or(|o| o.contains(i)) && late.map_or_else(|| !was_late.contains(i), |l| l == i));
            if again.is_empty() {
                break;
            }
            only = Some(again);
        }
        Ok(())
    }

    /// Bring one branch level; `false` if a delivery about it came since GitHub was asked.
    async fn branch(&self, heard: Option<&String>, p: &PushDraft) -> Result<bool> {
        ingest::ensure_commits(self.code, &self.side(&self.link), &self.r, p.after.as_slice()).await?;
        let _one = self.until.wait(self.lock.lock()).await?;
        if inbox::heard_of(self.code, &self.r.id, std::slice::from_ref(&p.ref_name))?[0].as_ref() != heard {
            return Ok(false);
        }
        let (r, link) = self.now()?;
        sync::handle_push(self.code, self.hub, &r, &link, p).await?;
        Ok(true)
    }

    /// The pull requests updated since the last look, a page at a time.
    async fn pulls(&mut self) -> Result<()> {
        let since = mark(self.code, &key(&self.r.id))?.and_then(|v| v.parse::<i64>().ok()).unwrap_or(self.progress.started - FIRST_LOOK);
        let since = (since - MARGIN).max(0) as u64;
        while let Some(page) = self.progress.page {
            let heard = inbox::heard(self.code, &self.r.id)?;
            let asked = self.hub.client.pull_requests_page(self.link.installation_id, &self.link.owner, &self.link.repo, page);
            let (prs, more) = self.until.wait(asked).await?.map_err(|e| Error::Internal(e.into()))?;
            let recent = |p: &code_github::model::PullRequest| p.updated_at.as_deref().and_then(code_github::auth::parse_timestamp).is_none_or(|t| t >= since);
            for pr in prs.iter().filter(|p| recent(p)) {
                let item = inbox::pull_item(pr.number);
                if self.progress.late.contains(&item) {
                    continue;
                }
                let went = self.pull(&heard, mapping::pull_request_draft(pr)).await;
                self.done.pulls += matches!(went, Ok(true)) as usize;
            self.went(&item, went.map(drop))?;
            }
            self.progress.page = (more && prs.iter().all(recent)).then_some(page + 1);
            set_mark(self.code, &progress_key(&self.r.id), &serde_json::to_string(&self.progress).map_err(anyhow::Error::from)?)?;
        }
        Ok(())
    }

    async fn pull_now(&self, number: u64) -> Result<ChangeDraft> {
        let asked = self.hub.client.pull_request(self.link.installation_id, &self.link.owner, &self.link.repo, number);
        Ok(mapping::pull_request_draft(&self.until.wait(asked).await?.map_err(|e| Error::Internal(e.into()))?))
    }

    /// Bring one pull request's change level, `d` being GitHub's answer after `heard`; whether there was anything to do.
    async fn pull(&self, heard: &inbox::Heard, mut d: ChangeDraft) -> Result<bool> {
        let items = inbox::pull_items(&d);
        let mut before: Vec<Option<String>> = items.iter().map(|i| heard.get(i).cloned()).collect();
        for _ in 0..ASK_AGAIN {
            if ingest::change_in_sync(self.code, &self.side(&self.link), &self.r, &d)? {
                return Ok(false);
            }
            if d.state == ChangeState::Open {
                ingest::change_changeset(self.code, &self.side(&self.link), &self.r, &d).await?;
            }
            let one = self.until.wait(self.lock.lock()).await?;
            let newest = inbox::heard_of(self.code, &self.r.id, &items)?;
            if newest == before {
                let (r, link) = self.now()?;
                ingest::upsert_change(self.code, &self.side(&link), &r, &d).await?;
                return Ok(true);
            }
            drop(one);
            before = newest;
            d = self.pull_now(d.number).await?;
        }
        Ok(false)
    }
}

impl Code {
    /// Tests: whether this node's look at GitHub for a repo goes on.
    #[doc(hidden)]
    pub fn github_catching_up(&self, repo_id: &str) -> bool {
        self.github_hub().is_some_and(|h| h.looking.lock().contains(repo_id))
    }

    /// Tests: reconcile a connected repo with GitHub now (on its owner).
    #[doc(hidden)]
    pub async fn github_reconcile_now(self: &Arc<Self>, repo_id: &str) -> Result<Reconciled> {
        let hub = self.github_hub().cloned().ok_or_else(|| crate::Error::NotFound("GitHub App".into()))?;
        reconcile(self, &hub, repo_id).await
    }
}
