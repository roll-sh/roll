//! Auto-land (GitHub's auto-merge), on a repo that lands directly: a writer turns it on, and the
//! change lands as soon as nothing holds it and its checks have passed (every one finished,
//! none failed, the required ones satisfied), as that writer's landing. On a merge-queue repo
//! Land already waits for the queue's checks, so it has no auto-land of its own.
//!
//! An attempt runs whenever the change is told (`Code::emit_change`: a check reported or
//! finished, a review, a push, an edit), on the repo's owner, and when the repo is resumed there
//! (`Code::resume_repo`): a turned-on change is never driven from the broadcast channel alone. A
//! conflict turns it off, saying so on the timeline.

use crate::model::{Change, ChangeState, ConflictInfo, LandPolicy, RepoRow};
use crate::service::LandOutcome;
use crate::{Caller, Code, Error, Result, cs_id};
use axum::extract::{Path, State};
use axum::routing::put;
use axum::{Json, Router};
use serde_json::json;
use std::sync::Arc;

pub(crate) fn routes() -> Router<Arc<Code>> {
    Router::new().route("/v1/code/changes/{id}/auto-land", put(turn_on).delete(turn_off))
}

type S = State<Arc<Code>>;

async fn turn_on(State(code): S, caller: Caller, Path(id): Path<String>, crate::api::Body(b): crate::api::Body) -> Result<Json<Change>> {
    let (r, c) = code.writable_change(&caller, &id)?;
    Code::refuse_agent_auto_land(&caller)?;
    let by = crate::inbox::person(&code, &caller)?.ok_or_else(|| Error::Forbidden("auto-land is a person's: sign in".into()))?;
    if matches!(c.state, ChangeState::Landed | ChangeState::Closed) {
        return Err(Error::Conflict(format!("change {} is {}", c.number, c.state.as_str())));
    }
    if r.land_policy == LandPolicy::Queue {
        return Err(Error::Conflict("this repo lands through its merge queue: Land queues it, and it lands when the queue's checks pass".into()));
    }
    if c.github_pr.is_some() || c.origin.is_some() {
        return Err(Error::Conflict("it's the host's pull request: turn on auto-merge there".into()));
    }
    // How it lands once ready (`squash`, or `rebase`), when the request says.
    if let Some(m) = b.get("method") {
        code.set_land_method(&r, &c, m.as_str().ok_or_else(|| Error::Invalid("method is rebase or squash".into()))?)?;
    }
    if c.auto_land_by.is_none() {
        code.db.set_auto_land(&c.id, Some(&by))?;
        code.db.add_change_events(&c.id, &[("auto_land", json!({ "on": true }))], Some(&by))?;
    }
    let c = code.change_or_404(&c.id)?;
    code.emit_change(&c);
    Ok(Json(c))
}

async fn turn_off(State(code): S, caller: Caller, Path(id): Path<String>) -> Result<Json<Change>> {
    let (_, c) = code.writable_change(&caller, &id)?;
    if c.auto_land_by.is_some() {
        let by = crate::inbox::person(&code, &caller)?;
        code.db.set_auto_land(&c.id, None)?;
        code.db.add_change_events(&c.id, &[("auto_land", json!({ "on": false }))], by.as_deref())?;
    }
    let c = code.change_or_404(&c.id)?;
    code.emit_change(&c);
    Ok(Json(c))
}

impl Code {
    /// An attempt to land `c` by auto-land, off the caller's path (on the repo's owner).
    pub(crate) fn kick_auto_land(&self, c: &Change) {
        if c.auto_land_by.is_none() || c.state != ChangeState::Open || !self.owns_repo(&c.repo_id) {
            return;
        }
        let Some(code) = self.me.upgrade() else { return };
        let (repo, id) = (c.repo_id.clone(), c.id.clone());
        tokio::spawn(async move {
            if let Err(e) = code.try_auto_land(&repo, &id).await {
                tracing::warn!(change = %id, error = %e, "auto-land");
            }
        });
    }

    /// Every change of `repo_id` with auto-land on, tried (the repo just came to this node). One
    /// an attempt left queued (the node went away mid-land) is open again first, and tried.
    pub(crate) fn resume_auto_land(&self, repo_id: &str) {
        match self.db.auto_land_changes(repo_id) {
            Ok(ids) => {
                for id in ids {
                    let Ok(c) = self.change_or_404(&id) else { continue };
                    if c.state == ChangeState::Queued && self.db.unclaim_auto_land(&c.id).unwrap_or(false) {
                        if let Ok(c) = self.change_or_404(&id) {
                            self.emit_change(&c);
                        }
                        continue;
                    }
                    self.kick_auto_land(&c);
                }
            }
            Err(e) => tracing::warn!(repo = %repo_id, error = %e, "resuming auto-land"),
        }
    }

    /// Land `change_id` if it's ready: one attempt at a time per change, and a tell during one is
    /// tried again after it (a check finishing while another was read). Nothing that holds it is
    /// bypassed.
    async fn try_auto_land(&self, repo_id: &str, change_id: &str) -> Result<()> {
        {
            let mut running = self.auto_landing.lock();
            if let Some(again) = running.get_mut(change_id) {
                *again = true;
                return Ok(());
            }
            running.insert(change_id.to_string(), false);
        }
        let mut wait = std::time::Duration::from_secs(5);
        loop {
            let out = self.auto_land_once(repo_id, change_id).await;
            // What couldn't be read is read again: nothing else may tell it to try. (Whoever does meanwhile finds this one.)
            if matches!(out, Err(Error::Unavailable(_))) && self.owns_repo(repo_id) {
                tracing::warn!(change = change_id, wait = wait.as_secs(), "auto-land: whether it may land can't be read just now");
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(std::time::Duration::from_secs(300));
                continue;
            }
            let mut running = self.auto_landing.lock();
            if out.is_err() || !running.get(change_id).copied().unwrap_or(false) {
                running.remove(change_id);
                return out;
            }
            running.insert(change_id.to_string(), false);
        }
    }

    async fn auto_land_once(&self, repo_id: &str, change_id: &str) -> Result<()> {
        let c = self.change_or_404(change_id)?;
        let Some(by) = c.auto_land_by.clone() else { return Ok(()) };
        if c.state != ChangeState::Open {
            return Ok(());
        }
        let Some(r) = self.db.repo_by_id(repo_id)? else { return Ok(()) };
        if r.land_policy == LandPolicy::Queue {
            return Ok(());
        }
        // Its checks have passed at its head: every one reported finished and none failed, and
        // every one it must have (the repo's required, and each `roll.toml` declares, from the
        // default branch's head) reported and satisfied (passed, or roll's own skip). One not
        // reported yet is waited for: a revision starts with none (the runner plans after it).
        let settings = self.settings(&r).await;
        if c.checks.iter().any(|k| !k.status.finished() || matches!(k.status, crate::model::CheckStatus::Failure | crate::model::CheckStatus::Cancelled)) {
            return Ok(());
        }
        let mut must = settings.change_checks(&r.required_checks);
        must.extend(settings.declared_checks.iter().cloned());
        if must.iter().any(|name| !c.check(name).is_some_and(|k| k.satisfied())) {
            return Ok(());
        }
        self.prepare_review_fully(&r, &c).await;
        let looked = self.prepare_leaks(&r, &c).await;
        // Every blocker holds it, an outsider's change's too.
        let blockers = self.blockers_after(looked, &r, &c, &settings);
        if blockers.iter().any(crate::review::is_unread) {
            return Err(Error::Unavailable("whether a change may land can't be read just now".into()));
        }
        if !blockers.is_empty() {
            return Ok(());
        }
        // It lands as theirs: only while they may write the repo now (their access read as it is,
        // never as it was when they turned it on). Gone, it goes off, said on the timeline.
        if !self.person_caller(&by)?.is_some_and(|p| Code::writes(&p, &r)) {
            self.db.set_auto_land(&c.id, None)?;
            self.db.add_change_events(&c.id, &[("auto_land", json!({ "on": false, "reason": "access" }))], None)?;
            self.db.write(|db| crate::inbox::auto_land(db, &by, &c.id, &r.id))?;
            self.emit_change(&self.change_or_404(&c.id)?);
            return Ok(());
        }
        self.auto_land_now(&r, &c, &by).await
    }

    async fn auto_land_now(&self, r: &RepoRow, c: &Change, by: &str) -> Result<()> {
        // Its commits, or (squashing) its one commit, as Land would; one it can't make turns it off.
        let committer = self.signature(&self.person_caller(by)?.unwrap_or(Caller::Admin), None);
        let head = match self.land_tip(r, c, &committer).await {
            Ok(tip) => tip,
            Err(Error::Coded(409, why, _)) => {
                self.db.set_auto_land(&c.id, None)?;
                self.db.add_change_events(&c.id, &[("auto_land", json!({ "on": false, "reason": why }))], None)?;
                self.db.write(|db| crate::inbox::auto_land(db, by, &c.id, &r.id))?;
                self.emit_change(&self.change_or_404(&c.id)?);
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        // Only the head it checked, while it's open and auto-land is on (a push, a close or Turn
        // off meanwhile wins): one write claims it.
        if !self.db.claim_auto_land(&c.id, &c.head)? {
            return Ok(());
        }
        self.emit_change(&self.change_or_404(&c.id)?);
        match self.land(r, None, head, Some(&c.id)).await {
            Ok(LandOutcome::Landed(l)) => {
                self.landed_by(self.credit_of(by, false).as_ref(), r, &l);
                self.mark_landed(c, &l, Some(by))?;
                self.db.set_auto_land(&c.id, None)?;
                self.db.write(|db| crate::inbox::auto_land(db, by, &c.id, &r.id))?;
                Ok(())
            }
            Ok(LandOutcome::Conflict(k)) => {
                let info = ConflictInfo { paths: k.paths.iter().map(|p| p.path.as_str().to_string()).collect(), head: k.head.as_ref().map(cs_id).unwrap_or_default() };
                self.db.set_change_state(&c.id, ChangeState::Conflict, None, Some(&info))?;
                // A conflict needs a person: auto-land goes off, said on the timeline.
                self.db.set_auto_land(&c.id, None)?;
                self.db.add_change_events(&c.id, &[("auto_land", json!({ "on": false, "reason": "conflict" }))], None)?;
                self.db.write(|db| crate::inbox::auto_land(db, by, &c.id, &r.id))?;
                self.emit_change(&self.change_or_404(&c.id)?);
                Ok(())
            }
            Err(e) => {
                self.db.set_change_state(&c.id, ChangeState::Open, None, None)?;
                self.emit_change(&self.change_or_404(&c.id)?);
                Err(e)
            }
        }
    }
}
