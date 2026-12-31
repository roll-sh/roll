//! roll → a host, durably: a landed merge request commented on and closed (closed, not merged:
//! roll already put the commit on the default branch), a finished issue commented on and closed,
//! and roll's checks as commit statuses. Through the one delivery queue webhooks, review apps and
//! GitHub use (`review_deliveries`), with the target `hs_<repo id>`, queued with the event
//! ([`queue`], from `webhooks::queue_deliveries`) and sent on the repo's owner one at a time,
//! reading the state as it is when sent, so retries and reordering converge. Marks
//! (`github_marks`, shared with GitHub) make the closes happen once.
//!
//! A host that's down is retried for as long as it takes; only its refusals (a 4xx) count
//! towards giving up (GitHub's [`Failure`] and backoff).

use crate::github::push_scan::{Later, Scanned, later};
use super::{remote_of, sync::HostSide};
use crate::github::outbox::Failure;
use crate::model::{Change, ChangeState, RepoRow, WorkState};
use crate::review::store::DeliveryRow;
use crate::{Code, Error, new_id};
use code_forge::body::Body;
use code_forge::{CommitState, CommitStatus, DraftState, ForgeError, Thread};
use code_sql::{Conn, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Delivery targets for hosts: `hs_<repo id>` (three characters, like GitHub's `gh_`).
pub(crate) const PREFIX: &str = "hs_";
const KINDS: [&str; 5] = ["change", "work", "preview", "review", "thread"];

pub(crate) fn target(repo_id: &str) -> String {
    format!("{PREFIX}{repo_id}")
}

/// What a delivery brings up to date on the host.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Job {
    /// A change from a merge request landed: comment and close it.
    ChangeLanded { change: String },
    /// A work item from an issue is done or closed: comment and close the issue.
    IssueClosed { work: String },
    /// A check on a merge request's change: its commit status on the change's head.
    Status { change: String, name: String },
    /// A review made in roll on a merge request's change ([`super::reviews::post_review`]).
    Review { review: String },
    /// roll's own verdict on a merge request's change, after a review of it changed in roll
    /// ([`super::reviews::sync_verdict`]: an approval dismissed is taken back on the host).
    Verdict { change: String },
    /// Comments and the resolution of a thread on a merge request's change.
    Thread { thread: String },
    /// A merge request's preview: its comment, kept edited, and its commit statuses.
    Preview { change: String },
    /// roll's answer to an `@roll` command in merge request `number`'s conversation.
    Answer { number: u64, body: String },
    /// A push checked for roll secrets' values (`github::push_scan::scan`): its `roll secrets`
    /// commit status, where the host has statuses.
    PushScan {
        r#ref: String,
        before: Option<String>,
        after: String,
        pusher: Option<String>,
    },
}

impl Job {
    fn name(&self) -> &'static str {
        match self {
            Job::ChangeLanded { .. } => "change_landed",
            Job::IssueClosed { .. } => "issue_closed",
            Job::Status { .. } => "status",
            Job::Answer { .. } => "answer",
            Job::Preview { .. } => "preview",
            Job::Review { .. } => "review",
            Job::Verdict { .. } => "verdict",
            Job::Thread { .. } => "thread",
            Job::PushScan { .. } => "push_scan",
        }
    }
}

/// Inside a transaction: whether a `kind` event of the repo goes to its host (it's connected).
pub(crate) fn listens(c: &Conn<'_>, repo_id: &str, kind: &str) -> code_sql::Result<bool> {
    if !KINDS.contains(&kind) {
        return Ok(false);
    }
    Ok(connected(c, repo_id)?.is_some())
}

/// The repo's host, while it's connected.
fn connected(c: &Conn<'_>, repo_id: &str) -> code_sql::Result<Option<super::Remote>> {
    let raw: Option<Option<String>> = c.query_row("SELECT remote FROM repos WHERE id = ?", [repo_id], |r| r.get(0)).optional()?;
    Ok(raw.flatten().and_then(|s| serde_json::from_str::<super::Remote>(&s).ok()).filter(|rm| rm.connected))
}

/// Inside the write that records checks of `change` (each its source and name): a commit status
/// each, where the host has them.
pub(crate) fn queue_checks<'a>(c: &Conn<'_>, repo_id: &str, change: &str, checks: impl IntoIterator<Item = (&'a str, &'a str)>) -> code_sql::Result<()> {
    let Some(remote) = connected(c, repo_id)?.filter(|rm| code_forge::features(rm.kind).statuses) else { return Ok(()) };
    if !from_host(c, change)? {
        return Ok(());
    }
    for (_, name) in checks.into_iter().filter(|(source, _)| *source != remote.kind.as_str()) {
        queue_job(c, repo_id, &Job::Status { change: change.into(), name: name.into() })?;
    }
    Ok(())
}

fn done(c: &Conn<'_>, key: &str) -> code_sql::Result<bool> {
    let v: Option<String> = c.query_row("SELECT value FROM github_marks WHERE key = ?", [key], |r| r.get(0)).optional()?;
    Ok(v.is_some_and(|v| v != "pending"))
}

/// roll's account has an approval up on the change's merge request.
fn approved_by_roll(c: &Conn<'_>, change: &str) -> code_sql::Result<bool> {
    let v: Option<String> = c.query_row("SELECT value FROM github_marks WHERE key = ?", [format!("host-verdict:{change}")], |r| r.get(0)).optional()?;
    Ok(v.is_some_and(|v| v.starts_with("approve")))
}

fn from_host(c: &Conn<'_>, change: &str) -> code_sql::Result<bool> {
    let n: Option<Option<i64>> = c.query_row("SELECT github_pr FROM changes WHERE id = ?", [change], |r| r.get(0)).optional()?;
    Ok(n.flatten().is_some())
}

/// Inside the write that queues an event's deliveries: the host's, when the repo is connected
/// and the event changes something there. How many were queued.
pub(crate) fn queue(c: &Conn<'_>, r: &RepoRow, kind: &str, data: &Value) -> code_sql::Result<usize> {
    let Some(remote) = remote_of(r).filter(|rm| rm.connected) else { return Ok(0) };
    let s = |v: &Value| v.as_str().map(str::to_string);
    let job = match kind {
        "change" => match s(&data["id"]) {
            Some(id) if data["state"] == "landed" && !data["github_pr"].is_null() && !done(c, &format!("pr-landed:{id}"))? => Some(Job::ChangeLanded { change: id }),
            // roll's account approved a head of it: a new head (a push) takes that approval back.
            Some(id) if !data["github_pr"].is_null() && approved_by_roll(c, &id)? => Some(Job::Verdict { change: id }),
            _ => None,
        },
        "work" => match s(&data["id"]) {
            Some(id)
                if data["source"].as_str().is_some_and(|x| x.starts_with(&format!("{}#", remote.kind.as_str())))
                    && matches!(data["state"].as_str(), Some("done" | "closed"))
                    && !done(c, &format!("issue-closed:{id}"))? =>
            {
                Some(Job::IssueClosed { work: id })
            }
            _ => None,
        },
        "review" => match (s(&data["id"]), s(&data["change"])) {
            (Some(id), Some(change)) if data["source"] == "roll" && data["dismissed"] != true && from_host(c, &change)? && !done(c, &format!("host-review:{id}"))? => {
                Some(Job::Review { review: id })
            }
            // A roll review that changed after it was posted (dismissed): roll's verdict follows.
            (Some(_), Some(change)) if data["source"] == "roll" && from_host(c, &change)? => Some(Job::Verdict { change }),
            _ => None,
        },
        "thread" => match (s(&data["id"]), s(&data["change"])) {
            (Some(id), Some(change)) if from_host(c, &change)? => Some(Job::Thread { thread: id }),
            _ => None,
        },
        "preview" => match s(&data["change"]) {
            Some(change) if from_host(c, &change)? => Some(Job::Preview { change }),
            _ => None,
        },
        _ => None,
    };
    let Some(job) = job else { return Ok(0) };
    queue_job(c, &r.id, &job)
}

/// After a push's commits are in roll: its scan, for roll secrets' values when the repo is on a
/// project and for roll's own tokens on any (`github::push_scan`; a deletion or a tag queues
/// nothing).
pub(crate) async fn queue_push_scan(code: &Code, r: &RepoRow, p: &code_forge::PushDraft) -> crate::Result<()> {
    let (Some(_), Some(after)) = (p.branch(), &p.after) else { return Ok(()) };
    if code.secret_env.get().is_none() && code.leak_handler.get().is_none() {
        return Ok(());
    }
    let job = Job::PushScan { r#ref: p.ref_name.clone(), before: p.before.clone(), after: after.clone(), pusher: p.sender.clone() };
    code.db.write(|c| queue_job(c, &r.id, &job))?;
    code.kick_deliveries();
    Ok(())
}

/// roll's answer to a command, sent to the host's merge request from the queue (so a host that's
/// down delays it, and the command never runs twice for it).
pub(crate) fn queue_answer(code: &Code, repo_id: &str, number: u64, body: &str) -> crate::Result<()> {
    // An answer can quote a model's words or a preview's: it pings nobody.
    let job = Job::Answer { number, body: body.to_string() };
    code.db.write(|c| queue_job(c, repo_id, &job))?;
    code.kick_deliveries();
    Ok(())
}

/// Comment on the host as roll. The host's client escapes what would act there and marks it as
/// roll's (`code_forge::body`), so it's never read back as a person's.
pub(crate) async fn say(side: &HostSide, on: Thread, body: &Body) -> Result<String, Failure> {
    Ok(side.forge.comment(&side.remote.repo_path(), on, body).await?)
}

/// Inside a write: `job` for repo `repo_id`'s host, unless the same one is waiting untaken.
fn queue_job(c: &Conn<'_>, repo_id: &str, job: &Job) -> code_sql::Result<usize> {
    let payload = serde_json::to_string(job).unwrap_or_default();
    let target = target(repo_id);
    let now = crate::db::now_ms();
    let waiting = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM review_deliveries WHERE app_id = ? AND payload = ? AND state = 'pending' AND attempts = 0 AND next_at <= ?)",
        params![target, payload, now],
        |r| r.get::<_, bool>(0),
    )?;
    if waiting {
        return Ok(0);
    }
    c.wake("roll_deliveries");
    c.execute(crate::review::store::INSERT_DELIVERY, params![new_id("dl"), target, format!("host.{}", job.name()), payload, now, crate::db::now()])?;
    Ok(1)
}

impl From<ForgeError> for Failure {
    fn from(e: ForgeError) -> Failure {
        let error = e.to_string();
        match e {
            ForgeError::RateLimited { retry_after } => {
                Failure { error, status: Some(429), retry_at: retry_after.map(|d| crate::db::now_ms() + d.as_millis() as i64), refused: false }
            }
            // A partial read is retried with the usual backoff: what it would say is unknown.
            ForgeError::Transient(_) | ForgeError::Incomplete(_) => Failure::transient(error),
            ForgeError::Refused { status, .. } => Failure { error, status: Some(status), retry_at: None, refused: true },
            ForgeError::NotFound => Failure { error, status: Some(404), retry_at: None, refused: true },
            ForgeError::Unauthorized => Failure { error, status: Some(401), retry_at: None, refused: true },
            ForgeError::Unsupported { .. } | ForgeError::Invalid(_) | ForgeError::TooMany(_) => Failure::refused(error),
        }
    }
}

/// Send an `hs_…` delivery, on the repo's owner.
pub(crate) async fn send(code: &Code, d: &DeliveryRow) -> Result<(), Failure> {
    let job: Job = serde_json::from_str(&d.payload).map_err(|e| Failure::refused(format!("unreadable delivery: {e}")))?;
    let repo_id = d.app_id.strip_prefix(PREFIX).unwrap_or_default();
    let Some(r) = code.db.repo_by_id(repo_id).map_err(|e| Failure::transient(e.to_string()))? else { return Ok(()) };
    if !remote_of(&r).is_some_and(|rm| rm.connected) {
        return Err(Failure::refused("the repository isn't connected to its host any more"));
    }
    let lock = code.hosts.outbox_locks.lock().entry(repo_id.to_string()).or_default().clone();
    let _one = lock.lock().await;
    let side = HostSide::of(code, &r).map_err(|e| Failure::refused(e.to_string()))?;
    let wrap = |e: Error| Failure::transient(e.to_string());
    match job {
        Job::ChangeLanded { change } => {
            let Some(_) = code.db.change(&change).map_err(|e| wrap(e.into()))? else { return Ok(()) };
            let c = code.change_or_404(&change).map_err(wrap)?;
            change_landed(code, &side, &r, &c).await
        }
        Job::IssueClosed { work } => {
            let Some(_) = code.db.work(&work).map_err(|e| wrap(e.into()))? else { return Ok(()) };
            let w = code.work_or_404(&work).map_err(wrap)?;
            let key = format!("issue-closed:{}", w.id);
            let Some(number) = w.origin.as_ref().filter(|o| o.host == side.remote.kind).map(|o| o.number) else { return Ok(()) };
            if !matches!(w.state, WorkState::Done | WorkState::Closed) || crate::github::mark(code, &key).map_err(wrap)?.is_some_and(|v| v != "pending") {
                return Ok(());
            }
            let finished = w.state == WorkState::Done;
            let body = if finished { "Done in roll." } else { "Closed in roll." };
            let path = side.remote.repo_path();
            say(&side, Thread::Issue(number), &Body::new().roll(body)).await?;
            side.forge.set_issue_state(&path, number, if finished { DraftState::Completed } else { DraftState::NotPlanned }).await?;
            crate::github::set_mark(code, &key, "done").map_err(wrap)
        }
        Job::Status { change, name } => {
            let Some(_) = code.db.change(&change).map_err(|e| wrap(e.into()))? else { return Ok(()) };
            let c = code.change_or_404(&change).map_err(wrap)?;
            let Some(check) = c.check(&name) else { return Ok(()) };
            let Some(sha) = head_sha(code, &r, &c) else { return Ok(()) };
            let (state, said) = crate::ci::host_state(check);
            let status = CommitStatus {
                context: format!("roll/{}", check.name),
                state,
                description: said.or_else(|| check.summary.clone()).unwrap_or_else(|| format!("{} {}", check.name, check.status.as_str())).chars().take(140).collect(),
                target_url: check.url.clone().or_else(|| Some(format!("{}/changes/{}", code.web_url(&r), c.number))),
            };
            Ok(side.forge.set_status(&side.remote.repo_path(), &sha, &status).await?)
        }
        Job::Preview { change } => {
            let Some(_) = code.db.change(&change).map_err(|e| wrap(e.into()))? else { return Ok(()) };
            let c = code.change_or_404(&change).map_err(wrap)?;
            preview(code, &side, &r, &c).await
        }
        Job::Review { review } => super::reviews::post_review(code, &side, &r, &review).await,
        Job::Thread { thread } => super::reviews::post_thread(code, &side, &r, &thread).await,
        Job::Verdict { change } => match code.db.change(&change).map_err(|e| wrap(e.into()))? {
            Some(_) => super::reviews::sync_verdict(code, &side, &r, &change).await.map(|_| ()),
            None => Ok(()),
        },
        Job::Answer { number, body } => {
            // An answer can quote a model's words, a person's or a preview's: prose.
            say(&side, Thread::Change(number), &Body::new().prose(body)).await?;
            Ok(())
        }
        Job::PushScan { r#ref, before, after, pusher } => {
            let principal = format!("{}:{}", side.remote.kind, side.remote.connection.as_deref().unwrap_or(&side.remote.base_url));
            let scanned = crate::github::push_scan::scan(code, &r, &r#ref, before.as_deref(), &after, principal, pusher.as_deref()).await;
            let o = match scanned.map_err(wrap)? {
                Scanned::Nothing => return Ok(()),
                Scanned::Done(o) => o,
                Scanned::Later => return Err(Failure { retry_at: Some(later()), ..Failure::transient(Later(later()).to_string()) }),
            };
            if !side.forge.features().statuses {
                return Ok(());
            }
            let status = CommitStatus {
                context: crate::github::push_scan::CHECK.into(),
                state: if o.failed { CommitState::Failure } else { CommitState::Success },
                description: o.title.chars().take(140).collect(),
                target_url: Some(code.web_url(&r)),
            };
            Ok(side.forge.set_status(&side.remote.repo_path(), &after, &status).await?)
        }
    }
}

fn head_sha(code: &Code, r: &RepoRow, c: &Change) -> Option<String> {
    let cs = code.store.resolve(&r.id, &c.head).ok().flatten()?;
    code.store.git_of(&r.id, &cs).ok().flatten().map(|(g, _)| g.hex())
}

async fn change_landed(code: &Code, side: &HostSide, r: &RepoRow, c: &Change) -> Result<(), Failure> {
    let wrap = |e: Error| Failure::transient(e.to_string());
    let (Some(number), ChangeState::Landed) = (c.github_pr, c.state) else { return Ok(()) };
    let key = format!("pr-landed:{}", c.id);
    if crate::github::mark(code, &key).map_err(wrap)?.is_some_and(|v| v != "pending") {
        return Ok(());
    }
    let path = side.remote.repo_path();
    // Closed on the host already (by hand, or a send whose answer was lost): nothing to say.
    let open = match side.forge.change(&path, number).await {
        Ok(d) => d.state == code_forge::ChangeState::Open,
        Err(ForgeError::Unsupported { .. }) => true,
        Err(e) => return Err(e.into()),
    };
    if open {
        let commit = c
            .landed_as
            .as_deref()
            .and_then(|l| code.store.resolve(&r.id, l).ok().flatten())
            .and_then(|cs| code.store.git_of(&r.id, &cs).ok().flatten())
            .map(|(g, _)| g.hex());
        let body = Body::new()
            .roll("Landed on `")
            .inline(&r.default_branch)
            .roll(format!("` by roll{} · [change #{n}]({web}/changes/{n})\n\nroll lands changes itself and mirrors `", commit.map(|s| format!(" as `{}`", &s[..12])).unwrap_or_default(), n = c.number, web = code.web_url(r)))
            .inline(&r.default_branch)
            .roll("` here, so this is closed rather than merged.");
        say(side, Thread::Change(number), &body).await?;
        side.forge.close_change(&path, number).await?;
    }
    crate::github::set_mark(code, &key, "done").map_err(wrap)
}

/// A merge request's preview brought up to date, as GitHub's is (`github::notify::preview`): one
/// comment kept edited (only when its text changed), and its commit statuses on the head, sent
/// when they change. No deployments: no other host has GitHub's.
async fn preview(code: &Code, side: &HostSide, r: &RepoRow, c: &Change) -> Result<(), Failure> {
    use crate::github::{mark, notify, set_mark};
    let wrap = |e: Error| Failure::transient(e.to_string());
    let Some(number) = c.github_pr else { return Ok(()) };
    let rules = c.preview.as_ref().and_then(|p| p.environment.as_ref()).map(|e| e.github).unwrap_or_default();
    // It carries the change's pages' text and errors (its code's): the whole comment is prose, so
    // roll's folded parts are unfolded (a line can't start with `<` there) and it has no hidden
    // marker of its own (the comment's id is kept).
    let text = notify::preview_comment_on_host(code, c, "").map_err(wrap)?.replace("<details><summary>", "**").replace("</summary>", "**").replace("</details>", "");
    let body = Body::new().prose(text);
    let path = side.remote.repo_path();
    let on = Thread::Change(number);
    let comment_key = format!("pv-comment:{}", c.id);
    let digest = format!("{:016x}", notify::fnv(body.render(side.remote.kind).as_bytes()));
    let stored = mark(code, &comment_key).map_err(wrap)?;
    let (comment, sent) = match stored.as_deref().and_then(|v| v.split_once(':')) {
        Some((id, d)) => (Some(id.to_string()), Some(d.to_string())),
        None => (None, None),
    };
    match (comment, &c.preview) {
        (Some(_), _) if sent.as_deref() == Some(digest.as_str()) => {}
        (Some(id), _) => match side.forge.edit_comment(&path, on, &id, &body).await {
            Ok(()) => set_mark(code, &comment_key, &format!("{id}:{digest}")).map_err(wrap)?,
            // Someone deleted it on the host: a new one while there's still a preview.
            Err(ForgeError::NotFound) if c.preview.is_some() && rules.comment => {
                let made = say(side, on, &body).await?;
                set_mark(code, &comment_key, &format!("{made}:{digest}")).map_err(wrap)?;
            }
            Err(ForgeError::NotFound) => {}
            Err(e) => return Err(e.into()),
        },
        (None, Some(_)) if rules.comment => {
            let made = say(side, on, &body).await?;
            set_mark(code, &comment_key, &format!("{made}:{digest}")).map_err(wrap)?;
        }
        _ => {}
    }
    if !rules.status || !side.forge.features().statuses {
        return Ok(());
    }
    let state_key = format!("pv-state:{}", c.id);
    let Some(sha) = notify::preview_sha(code, r, c) else { return Ok(()) };
    let statuses = notify::preview_statuses(&crate::preview_readers::on_host(r, c));
    let now = format!("{sha}:{statuses:?}");
    let before = mark(code, &state_key).map_err(wrap)?;
    if before.as_deref() == Some(now.as_str()) {
        return Ok(());
    }
    let target = c.preview.as_ref().and_then(|p| p.url.clone()).or_else(|| c.preview.as_ref().and_then(|p| p.environment.as_ref()).and_then(|e| e.dashboard_url.clone()));
    let state = |s: &str| match s {
        "success" => CommitState::Success,
        "failure" => CommitState::Failure,
        "error" => CommitState::Error,
        _ => CommitState::Pending,
    };
    for (context, s, why) in &statuses {
        let status = CommitStatus { context: context.to_string(), state: state(s), description: why.chars().take(140).collect(), target_url: target.clone() };
        side.forge.set_status(&path, &sha, &status).await?;
    }
    // Removed while its status was pending: settle it, or that commit waits on it for good (a
    // branch rule that requires it). A failure stays a failure.
    if c.preview.is_none()
        && let Some(prev) = before
        && let Some((prev_sha, rest)) = prev.split_once(':')
        && rest.contains("(\"roll/preview\", \"pending\"")
    {
        let status = CommitStatus { context: "roll/preview".into(), state: CommitState::Success, description: "Preview removed before it was ready".into(), target_url: None };
        side.forge.set_status(&path, prev_sha, &status).await?;
    }
    set_mark(code, &state_key, &now).map_err(wrap)
}

/// Repos with host deliveries due by `now_ms` (for nodes to wake their owners).
pub(crate) fn due_repos(code: &Code, now_ms: i64) -> crate::Result<Vec<String>> {
    let targets: Vec<String> = code.db.sql().query(
        "SELECT DISTINCT app_id FROM review_deliveries WHERE state = 'pending' AND next_at <= ? AND substr(app_id, 1, 3) = 'hs_' LIMIT 1000",
        [now_ms],
        |r| r.get(0),
    )?;
    Ok(targets.into_iter().filter_map(|t| t.strip_prefix(PREFIX).map(str::to_string)).collect())
}
