//! Auto-pull for roll code projects (docs/code/agents.md, "Project settings"). A roll code
//! checkout's remote has no credentials in it, so its daemon can't fetch on its own: the relay
//! asks it to (`project.pull`, with a fetch-only grant for that repo) when the repo's default
//! branch is somewhere the checkout isn't. The daemon then pulls by T3's auto-pull rules (only
//! a clean fast-forward of the checked-out default branch) and records what it did.
//!
//! Level-triggered, like following changes: every [`PULL_EVERY`] and whenever the store says
//! something landed on a default branch (a hint; a dropped one loses nothing), every mirrored
//! project with `auto_pull` and a `repo`, on a machine connected here, whose `git.head` isn't the
//! repo's default-branch head is asked to pull. Once per head, and again after [`RETRY`] while it
//! still isn't there (the checkout may have had local changes). A pull that failed is asked again
//! later each time ([`failed_wait`]), whatever lands meanwhile: a fetch that can't be kept downloads
//! everything since the last good one, every time.

use super::code::{Granted, VIA_OPERATOR, mint, repo_of};
use super::store;
use crate::Code;
use agent_proto::{Command, Entity, ErrorCode, Project, PullOutcome, Reply};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// How often projects are looked at when nothing lands.
pub(crate) const PULL_EVERY: Duration = Duration::from_secs(30);
/// How long before a project that didn't get to a head is asked again.
const RETRY: Duration = Duration::from_secs(5 * 60);
/// The longest a project whose pulls keep failing waits.
const FAILED_MAX: Duration = Duration::from_secs(6 * 3600);

/// The last ask of a project to pull.
pub(crate) struct Asked {
    head: String,
    at: Instant,
    /// Pulls that failed in a row.
    failures: u32,
}

/// How long after `failures` failed pulls in a row a project is asked again.
fn failed_wait(failures: u32) -> Duration {
    RETRY.saturating_mul(1 << failures.saturating_sub(1).min(16)).min(FAILED_MAX)
}

impl Asked {
    /// Whether to leave the project alone for now, its repo at `head`.
    fn waits(&self, head: &str) -> bool {
        let since = self.at.elapsed();
        match self.failures {
            0 => self.head == head && since < RETRY,
            n => since < failed_wait(n),
        }
    }
}

/// Who the daemon sees the command from.
const BY: &str = "roll";

/// Start asking (idempotent; needs a Tokio runtime).
pub(crate) fn start(code: &Arc<Code>) {
    if tokio::runtime::Handle::try_current().is_err() || code.agents.pulling.swap(true, Ordering::SeqCst) {
        return;
    }
    let weak = Arc::downgrade(code);
    let mut landed = code.store.subscribe_all();
    tokio::spawn(async move {
        loop {
            let every = match weak.upgrade() {
                Some(code) => code.agents.pull_every(),
                None => return,
            };
            let hinted = async {
                loop {
                    match landed.recv().await {
                        Ok(ev) if ev.ref_name.starts_with("refs/heads/") => return true,
                        Ok(_) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => return true,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return false,
                    }
                }
            };
            if let Ok(false) = tokio::time::timeout(every, hinted).await {
                return;
            }
            let Some(code) = weak.upgrade() else { return };
            for owner in code.agents.connected_owners() {
                ask(&code, &owner);
            }
        }
    });
}

/// The owner's auto-pull roll code projects on connected machines, and their machines.
fn projects(code: &Code, owner_id: &str) -> code_sql::Result<Vec<(String, Project)>> {
    let rows: Vec<(String, String)> = code.db.sql().query(
        "SELECT machine_id, json FROM agent_entities WHERE owner_id = ? AND kind = 'project'",
        [owner_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(rows
        .into_iter()
        .filter_map(|(m, j)| match serde_json::from_str(&j) {
            Ok(Entity::Project(p)) if p.settings.auto_pull && p.repo.is_some() && code.agents.online(&m) => Some((m, p)),
            _ => None,
        })
        .collect())
}

/// Ask every project of the owner that is behind its repo's default branch to pull.
fn ask(code: &Arc<Code>, owner_id: &str) {
    let projects = match projects(code, owner_id) {
        Ok(p) => p,
        Err(e) => return tracing::warn!(error = %e, "agents: reading projects to pull"),
    };
    for (machine_id, p) in projects {
        let Some(asked) = &p.repo else { continue };
        let Ok(r) = repo_of(code, asked) else { continue };
        // Another owner's repo is pulled only where a command someone sent granted it, and only
        // while that person reads it now and its org lets members' machines work on it.
        let Ok(granted) = pullable(code, &machine_id, owner_id, r) else { continue };
        let r = &granted.repo;
        let head = match code.head(r) {
            Ok(Some(cs)) => match code.store.derive_git(&r.id, &cs) {
                Ok((commit, _)) => commit.hex(),
                Err(e) => {
                    tracing::warn!(repo = %r.id, error = %e, "agents: the default branch's commit");
                    continue;
                }
            },
            _ => continue,
        };
        let key = (machine_id.clone(), p.id.0.clone());
        if p.git.as_ref().and_then(|g| g.head.as_deref()) == Some(head.as_str()) {
            code.agents.pulls.lock().remove(&key);
            continue;
        }
        {
            let mut sent = code.agents.pulls.lock();
            let last = sent.get(&key);
            if last.is_some_and(|a| a.waits(&head)) {
                continue;
            }
            let failures = last.map_or(0, |a| a.failures);
            sent.insert(key.clone(), Asked { head: head.clone(), at: Instant::now(), failures });
        }
        let Ok(Some(m)) = store::machine(code.db.sql(), &machine_id) else { continue };
        let grant = match mint(code, &m, &granted, asked, None, None) {
            Ok(g) => g,
            Err(e) => {
                tracing::warn!(repo = %r.id, error = %e, "agents: a grant to pull with");
                continue;
            }
        };
        let id = format!("pull-{}-{}-{:x}", p.id.0, &head[..12.min(head.len())], code_sql::now_ms());
        let code = code.clone();
        let command = Command::ProjectPull { project: p.id.clone() };
        tokio::spawn(async move {
            let reply = code.agents.command(&m.id, id, BY.into(), command, Some(grant), code.agents.command_timeout()).await;
            // One that runs past the command's timeout may still finish: its head then says so.
            let failed = match &reply {
                Reply::Pulled(r) => matches!(r.outcome, PullOutcome::Failed { .. }),
                Reply::Error(e) => e.code == ErrorCode::Timeout,
                _ => false,
            };
            if let Some(a) = code.agents.pulls.lock().get_mut(&key) {
                a.failures = if failed { a.failures.saturating_add(1) } else { 0 };
            }
            match reply {
                Reply::Pulled(r) if failed => tracing::warn!(machine = %m.id, project = %key.1, outcome = ?r.outcome, "agents: a project's pull failed"),
                Reply::Error(e) => tracing::debug!(machine = %m.id, error = ?e, "agents: asking a project to pull"),
                _ => {}
            }
        });
    }
}

/// `r` as a pull's grant on `owner_id`'s machine `machine_id` has it: their own repo; or another
/// owner's that a command someone really sent granted on this machine (`agent_repo_grants`), never
/// one the daemon only says a project of its holds (a stolen machine token reaches no more). It
/// stands on the machine's person, who reads it now, or on the operator when theirs was the
/// command; and its org lets members' machines work on it.
fn pullable(code: &Code, machine_id: &str, owner_id: &str, r: crate::model::RepoRow) -> crate::Result<Granted> {
    if r.owner_id == owner_id {
        return Ok(Granted { repo: r, via: None });
    }
    let via = store::repo_grant(code.db.sql(), machine_id, &r.id)?.ok_or(crate::Error::Unauthorized)?;
    if via != VIA_OPERATOR {
        let person = code.person_caller(owner_id)?.ok_or(crate::Error::Unauthorized)?;
        if !Code::can_read(&person, &r) {
            return Err(crate::Error::Unauthorized);
        }
    }
    if !code.member_machines(&r.owner_id)? {
        return Err(crate::Error::Unauthorized);
    }
    let via = if via == VIA_OPERATOR { via } else { owner_id.to_string() };
    Ok(Granted { repo: r, via: Some(via) })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A failing pull waits longer each time even as its repo moves; any other is asked at once
    /// for a new head.
    #[test]
    fn a_failing_pull_backs_off_whatever_lands() {
        let asked = |failures, ago| Asked { head: "a".into(), at: Instant::now().checked_sub(ago).unwrap(), failures };
        let minutes = |m: u64| Duration::from_secs(m * 60);
        assert!(asked(0, minutes(4)).waits("a") && !asked(0, minutes(4)).waits("b") && !asked(0, minutes(6)).waits("a"));
        assert!(asked(1, minutes(4)).waits("b") && !asked(1, minutes(6)).waits("b"));
        assert!(asked(3, minutes(19)).waits("b") && !asked(3, minutes(21)).waits("b"));
        assert_eq!((failed_wait(40), failed_wait(u32::MAX)), (FAILED_MAX, FAILED_MAX));
    }
}
