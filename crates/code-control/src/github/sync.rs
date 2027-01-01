//! GitHub → roll: the import when a repo is connected, and webhooks afterwards. What isn't
//! GitHub's own goes through the hosts' ingest ([`crate::hosts::ingest`]) as a [`GitHubSide`].

use super::{Hub, Link, link_of, linked_repos, mirror, set_import, update_link};
use crate::hosts::ingest::{self, Endpoint, Side};
use crate::model::RepoRow;
use crate::{Code, Error, Result};
use axum::extract::Request;
use axum::http::StatusCode;
use code_forge::{ChangeDraft, DraftState, HostKind, PushDraft, WorkItemDraft};
use code_git::Credentials;
use code_github::webhook::{InstallationAction, IssueAction, RepositoriesAction};
use code_github::{Event, mapping};
use std::sync::Arc;

fn gh(e: code_github::Error) -> Error {
    Error::Internal(e.into())
}

pub(super) async fn credentials(hub: &Hub, link: &Link) -> Result<(String, Credentials)> {
    let c = hub.client.git_credentials(link.installation_id, &link.owner, &link.repo).await.map_err(gh)?;
    Ok((c.url, Credentials { username: c.username, password: c.password, vouched: false }))
}

/// A GitHub-connected repo's side, for the hosts' ingest: git with the App's installation token.
pub(crate) struct GitHubSide<'a> {
    pub hub: &'a Hub,
    pub link: &'a Link,
    /// [`Side::until`].
    pub until: Option<&'a ingest::Until>,
}

#[async_trait::async_trait]
impl Side for GitHubSide<'_> {
    fn kind(&self) -> HostKind {
        HostKind::GitHub
    }

    fn git(&self) -> &code_git::Client {
        &self.hub.git
    }

    fn until(&self) -> Option<&ingest::Until> {
        self.until
    }

    async fn endpoint(&self) -> Result<Endpoint> {
        let (url, creds) = credentials(self.hub, self.link).await?;
        Ok(Endpoint { url, creds: Some(creds) })
    }

    fn remote_head(&self) -> Option<String> {
        self.link.remote_head.clone()
    }

    fn observed(&self, code: &Code, repo_id: &str, sha: Option<String>) {
        mirror::observed(code, repo_id, sha);
    }

    /// Who GitHub says opened it, never roll's own App (a pull request roll opened for a change
    /// someone made in roll): the one author roll previews' `skip_authors` trusts.
    fn opener(&self, d: &ChangeDraft) -> Option<Option<String>> {
        Some(d.author.clone().filter(|a| *a != self.hub.config.bot_login()))
    }

    fn pause(&self, code: &Code, repo_id: &str, why: String) -> Result<()> {
        tracing::warn!(repo = %repo_id, "{why}");
        update_link(code, repo_id, |l| {
            l.mirror.state = "paused".into();
            l.mirror.error = Some(why.clone());
        })?;
        Ok(())
    }
}

// ── import ──

pub(crate) fn start_import(code: &Arc<Code>, repo_id: &str) {
    let Some(hub) = code.github_hub().cloned() else { return };
    // In a cluster the repo's owner imports it (taking the repo over starts it there).
    if !code.owns_repo(repo_id) {
        return;
    }
    if !hub.imports.lock().insert(repo_id.to_string()) {
        return;
    }
    let task = tokio::spawn({
        let (code, repo_id) = (code.clone(), repo_id.to_string());
        async move {
            set_import(&code, &repo_id, "importing", 0, None, None);
            let result = code.while_owner_yielding(&repo_id, import(&code, &hub, &repo_id)).await;
            hub.imports.lock().remove(&repo_id);
            match result {
                // The repo moved to another node, which imports it again.
                None => {}
                Some(Ok(())) => {
                    mirror::start(&code, &repo_id);
                    // The import read everything; the next look is a while away.
                    super::reconcile::start(&code, &repo_id, false);
                }
                Some(Err(e)) => {
                    // The whole chain: "reading fetched pack" alone says nothing of why.
                    let e = format!("{e:#}");
                    tracing::warn!(repo = %repo_id, error = %e, "GitHub import failed");
                    let commits = code.db.repo_by_id(&repo_id).ok().flatten().and_then(|r| r.import).and_then(|i| i["commits"].as_u64()).unwrap_or(0);
                    set_import(&code, &repo_id, "error", commits as usize, None, Some(&e));
                }
            }
        }
    });
    code.track(repo_id, task.abort_handle());
}

async fn import(code: &Arc<Code>, hub: &Hub, repo_id: &str) -> Result<()> {
    let r = code.repo_by_id(repo_id)?;
    let link = link_of(&r).ok_or_else(|| Error::Invalid("not a GitHub repository".into()))?;
    let side = GitHubSide { hub, link: &link, until: None };
    let (refs, total) = ingest::import_history(code, &side, &r, |done, total| set_import(code, repo_id, "importing", done, total, None)).await?;
    // Branches and tags are GitHub's now; its default branch is where the mirror starts from.
    let remote_head = refs.get(&code_store::full_ref(&r.default_branch)).map(|rf| rf.oid.to_hex());
    update_link(code, repo_id, |l| l.remote_head = remote_head.clone())?;
    set_import(code, repo_id, "done", total, Some(total), None);

    // Open issues become work items, open PRs changes.
    let r = code.repo_by_id(repo_id)?;
    for issue in hub.client.list_issues(link.installation_id, &link.owner, &link.repo, None).await.map_err(gh)? {
        let d = issue_draft(hub, &issue);
        if d.state == DraftState::Open {
            ingest::upsert_issue(code, HostKind::GitHub, &r, &d, false)?;
        }
    }
    let prs = hub.client.list_pull_requests(link.installation_id, &link.owner, &link.repo, "open").await.map_err(gh)?;
    let drafts: Vec<ChangeDraft> = prs.iter().map(mapping::pull_request_draft).collect();
    // Forks' by themselves, after the repository's own: what they alone bring is code from outside.
    for outside in [false, true] {
        let missing: Vec<String> = drafts.iter().filter(|d| ingest::is_outside(d) == outside).map(|d| d.head_sha.clone()).collect();
        match ingest::ensure_commits_of(code, &side, &r, &missing, outside).await {
            // One pull request roll can't take in leaves out only itself: each is fetched alone below.
            Err(Error::Invalid(e)) => tracing::warn!(repo = %r.full_name(), error = %e, "importing the open pull requests' commits together"),
            Err(e) => return Err(e),
            Ok(()) => {}
        }
    }
    for d in &drafts {
        if let Err(e) = ingest::upsert_change(code, &side, &r, d).await {
            tracing::warn!(repo = %r.full_name(), pr = d.number, error = %e, "importing pull request");
        }
    }
    Ok(())
}

/// An issue as a work item: its author's words are someone's outside the team unless GitHub says
/// they can push, or roll's own App opened it (a preview note of the team's: its bot's
/// association is `NONE`).
pub(crate) fn issue_draft(hub: &super::Hub, issue: &code_github::model::Issue) -> WorkItemDraft {
    let mut d = mapping::issue_draft(issue);
    if issue.user.as_ref().is_some_and(|u| u.login == hub.config.bot_login()) {
        d.outside = false;
    }
    d
}

// ── pushes ──

pub(super) async fn handle_push(code: &Arc<Code>, hub: &Hub, r: &RepoRow, link: &Link, p: &PushDraft) -> Result<()> {
    let is_default = p.branch() == Some(r.default_branch.as_str());
    if p.sender.as_deref() == Some(hub.config.bot_login().as_str()) {
        // Our own mirror push coming back.
        if is_default {
            mirror::observed(code, &r.id, p.after.clone());
        }
        return Ok(());
    }
    ingest::apply_push(code, &GitHubSide { hub, link, until: None }, r, p, is_default).await?;
    // Its commits are in roll now: roll secrets' check of what it adds, on the repo's owner.
    super::push_scan::queue(code, r, p).await
}

// ── webhooks ──

/// `POST /v1/code/github/webhook`: verified and de-duplicated by whichever node receives it.
/// Events about the App are handled here; each connected repo's part is recorded
/// ([`super::inbox`]) and handled on that repo's owner. GitHub gets 2xx only once every part
/// is handled or recorded.
pub async fn webhook(code: Arc<Code>, req: Request) -> Result<StatusCode> {
    let Some(hub) = code.github_hub().cloned() else { return Err(Error::NotFound("GitHub App".into())) };
    let headers = req.headers().clone();
    let header = |k: &str| headers.get(k).and_then(|v| v.to_str().ok());
    let signature = header("x-hub-signature-256");
    if code_github::webhook::signature(signature).is_none() {
        return Err(Error::Unauthorized);
    }
    let body = code.intake.read(req).await?;
    if !code_github::verify_signature(hub.config.webhook_secret.as_bytes(), &body.bytes, signature) {
        return Err(Error::Unauthorized);
    }
    let body = code.intake.verified(body).await?;
    let event_name = header("x-github-event").unwrap_or("").to_string();
    let event = Event::parse(&event_name, &body).map_err(|e| Error::Invalid(e.to_string()))?;
    let delivery = header("x-github-delivery").map(str::to_string);
    let repos: Vec<String> = match repo_of(&event) {
        Some(full_name) => repos_for(&code, full_name)?.into_iter().map(|(r, _)| r.id).collect(),
        None => Vec::new(),
    };
    let Some((receipt, parts, claimed_until)) = super::inbox::persist(&code, &hub, delivery.as_deref(), &event_name, &body, &repos, &super::inbox::items_of(&event))? else {
        return Ok(StatusCode::OK);
    };
    // Another product's ear (roll apps' Git URL services): pushes and pull requests, once per
    // delivery, whether roll code has the repository or not.
    if matches!(event_name.as_str(), "push" | "pull_request")
        && let Some(listener) = code.github_listener.get()
    {
        listener(&event_name, &body);
    }
    drop(body);
    let task = tokio::spawn({
        let code = code.clone();
        async move {
            if repo_of(&event).is_none() {
                return match handle_app(&code, event) {
                    Ok(()) => super::inbox::Outcome::Done,
                    Err(e) => super::inbox::Outcome::Failed(e),
                };
            }
            let mut unreached = Vec::new();
            for (id, repo) in &parts {
                match run_part(&code, repo, id, claimed_until).await {
                    super::inbox::Outcome::Done => {}
                    super::inbox::Outcome::Unavailable => unreached.push((id.clone(), repo.clone())),
                    failed => return failed,
                }
            }
            if unreached.is_empty() {
                return super::inbox::Outcome::Done;
            }
            // Recorded: the owners handle them once they can (or whoever takes their repos next). Here, and not where GitHub is
            // answered: that may be over by now.
            let ids: Vec<String> = unreached.iter().map(|(id, _)| id.clone()).collect();
            super::inbox::release(&code, &ids, claimed_until, 0);
            for (_, repo) in &unreached {
                code.kick_owner(repo);
            }
            super::inbox::Outcome::Unavailable
        }
    });
    match tokio::time::timeout(hub.opts.webhook_budget, task).await {
        Ok(Ok(super::inbox::Outcome::Done)) => Ok(StatusCode::OK),
        Ok(Ok(super::inbox::Outcome::Failed(e))) => {
            tracing::warn!(event = %event_name, error = %e, "GitHub webhook failed");
            // GitHub is told, and its redelivery runs the whole delivery again.
            super::inbox::forget(&code, &receipt, delivery.as_deref());
            Err(e)
        }
        Ok(Ok(super::inbox::Outcome::Unavailable)) => Ok(StatusCode::ACCEPTED),
        Ok(Err(e)) => Err(Error::Internal(e.into())),
        // Still running: it finishes in the background, and retries on its own if it fails.
        Err(_) => Ok(StatusCode::ACCEPTED),
    }
}

/// One repo's part of a delivery, on the repo's owner: here, or sent there.
async fn run_part(code: &Arc<Code>, repo_id: &str, id: &str, claimed_until: i64) -> super::inbox::Outcome {
    use super::inbox::Outcome;
    if code.cluster().is_none() || code.owns_repo(repo_id) {
        return match super::inbox::process(code, repo_id, id, claimed_until).await {
            Ok(()) => Outcome::Done,
            // The repo is moving to another node, which handles it.
            Err(Error::Unavailable(_)) if code.cluster().is_some() => Outcome::Unavailable,
            Err(e) => Outcome::Failed(e),
        };
    }
    code.github_on_owner(repo_id, id, claimed_until).await
}

/// Connected repos linked to a GitHub `owner/name`.
fn repos_for(code: &Code, full_name: &str) -> Result<Vec<(RepoRow, Link)>> {
    Ok(linked_repos(code)?
        .into_iter()
        .filter_map(|r| link_of(&r).filter(|l| l.connected && l.matches(full_name)).map(|l| (r, l)))
        .filter(|(r, _)| r.import.as_ref().and_then(|i| i["state"].as_str()) == Some("done"))
        .collect())
}

pub(crate) fn set_connected(code: &Arc<Code>, filter: impl Fn(&Link) -> bool, connected: bool, why: &str) -> Result<()> {
    for r in linked_repos(code)? {
        let Some(l) = link_of(&r) else { continue };
        if !filter(&l) || l.connected == connected {
            continue;
        }
        update_link(code, &r.id, |l| {
            l.connected = connected;
            l.mirror.state = if connected { "pending".into() } else { "paused".into() };
            l.mirror.error = (!connected).then(|| why.to_string());
        })?;
        code.lookups_changed(&r.owner_id, "github");
        if code.cluster().is_some() && !code.owns_repo(&r.id) {
            // The repo's owner starts or stops its mirror.
            code.kick_owner(&r.id);
        } else if connected {
            mirror::start(code, &r.id);
        } else {
            super::forget(code, &r.id);
        }
    }
    Ok(())
}

/// The GitHub repository a per-repo event is about (`None`: an event about the App).
fn repo_of(event: &Event) -> Option<&str> {
    Some(match event {
        Event::Ping { .. } | Event::Ignored { .. } | Event::Installation { .. } | Event::InstallationRepositories { .. } => return None,
        Event::IssueComment(e) => &e.repository.full_name,
        Event::Push(p) => &p.repository.full_name,
        Event::PullRequest(e) => &e.repository.full_name,
        Event::PullRequestReview(e) => &e.repository.full_name,
        Event::PullRequestReviewComment(e) => &e.repository.full_name,
        Event::PullRequestReviewThread(e) => &e.repository.full_name,
        Event::Issues(e) => &e.repository.full_name,
        Event::CheckRun(e) => &e.repository.full_name,
        Event::Status(e) => &e.repository.full_name,
        Event::Visibility(e) => &e.repository.full_name,
    })
}

/// One repo's part of a delivery, on the repo's owner ([`super::inbox::process`] runs it).
pub(crate) async fn handle_for_repo(code: &Arc<Code>, repo_id: &str, event_name: &str, body: &[u8], receipt: &str) -> Result<()> {
    let Some(hub) = code.github_hub().cloned() else { return Err(Error::NotFound("GitHub App".into())) };
    let event = Event::parse(event_name, body).map_err(|e| Error::Invalid(e.to_string()))?;
    let Some(full_name) = repo_of(&event) else { return Ok(()) };
    let Some((r, mut link)) = repos_for(code, full_name)?.into_iter().find(|(r, _)| r.id == repo_id) else { return Ok(()) };
    // GitHub's word on its privacy, kept as the mirror last saw it (roll secrets' Health reads it):
    // a visibility event's, else only where the payload says (`private` defaults to false when a
    // slim one leaves it out).
    let payload = serde_json::from_slice::<serde_json::Value>(body).unwrap_or_default();
    let private = match &event {
        Event::Visibility(v) => Some(v.private),
        _ => payload["repository"]["private"].as_bool(),
    };
    if let Some(p) = private.filter(|p| link.private != Some(*p)) {
        link = update_link(code, &r.id, |l| l.private = Some(p))?.unwrap_or(link);
    }
    // GitHub's ids for a link from before they were kept, from a delivery of the link's own
    // installation only (one that matched by name alone could be a renamed repo's successor).
    // Never replaced once known.
    let known = |v: &serde_json::Value| v.as_u64().filter(|id| *id != 0);
    if link.github_ids().is_none()
        && payload["installation"]["id"].as_u64() == Some(link.installation_id)
        && let (Some(id), Some(owner)) = (known(&payload["repository"]["id"]), known(&payload["repository"]["owner"]["id"]))
    {
        link = update_link(code, &r.id, |l| {
            if l.github_ids().is_none() {
                (l.repository_id, l.repository_owner_id) = (Some(id), Some(owner));
            }
        })?
        .unwrap_or(link);
    }
    // The owner's automations hear of it first (recorded once per delivery and repo).
    crate::chatops::github::record(code, &hub, &r, &link, receipt, &event)?;
    handle_repo(code, &hub, &r, &link, &event).await
}

/// Events about the App itself: installations and the repositories it can reach.
fn handle_app(code: &Arc<Code>, event: Event) -> Result<()> {
    match event {
        Event::Installation { action, installation, .. } => {
            let id = installation.id;
            match action {
                InstallationAction::Deleted => {
                    super::bindings::uninstalled(code, id)?;
                    set_connected(code, |l| l.installation_id == id, false, "the GitHub App was uninstalled")
                }
                InstallationAction::Suspend => set_connected(code, |l| l.installation_id == id, false, "the GitHub App was suspended"),
                InstallationAction::Unsuspend | InstallationAction::Created => set_connected(code, |l| l.installation_id == id, true, ""),
                InstallationAction::NewPermissionsAccepted => Ok(()),
            }
        }
        Event::InstallationRepositories { action, installation, added, removed } => {
            let id = installation.id;
            let (list, connected) = match action {
                RepositoriesAction::Removed => (removed, false),
                RepositoriesAction::Added => (added, true),
            };
            for gr in list {
                set_connected(code, |l| l.installation_id == id && l.matches(&gr.full_name), connected, "the GitHub App lost access to the repository")?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

async fn handle_repo(code: &Arc<Code>, hub: &Hub, r: &RepoRow, link: &Link, event: &Event) -> Result<()> {
    match event {
        Event::IssueComment(e) => super::commands::pr_comment(code, hub, r, link, e).await,
        Event::Push(p) => handle_push(code, hub, r, link, &mapping::push_draft(p)).await,
        Event::PullRequest(e) => ingest::upsert_change(code, &GitHubSide { hub, link, until: None }, r, &mapping::pull_request_draft(&e.pull_request)).await,
        Event::PullRequestReview(e) => super::reviews::review_event(code, hub, r, e).await,
        Event::PullRequestReviewComment(e) => super::reviews::comment_event(code, hub, r, e).await,
        Event::PullRequestReviewThread(e) => super::reviews::thread_event(code, hub, r, e).await,
        Event::Issues(e) => {
            if e.issue.is_pull_request() {
                return Ok(());
            }
            // A preview note's issue (roll's App opened it) closed by someone GitHub says can
            // push: never anyone else's close, nor a word in the issue.
            let by_writer = e.action == IssueAction::Closed
                && e.issue.user.as_ref().is_some_and(|u| u.login == hub.config.bot_login())
                && match e.sender.as_ref() {
                    Some(s) => super::commands::can_write(hub, link, &s.login).await,
                    None => false,
                };
            ingest::upsert_issue(code, HostKind::GitHub, r, &issue_draft(hub, &e.issue), by_writer)
        }
        Event::CheckRun(e) if e.requested_action.as_ref().is_some_and(|a| a.identifier == super::notify::APPROVE_RUN) && e.check_run.name == super::notify::APPROVE => {
            super::notify::approve_action(code, hub, r, link, e).await
        }
        Event::CheckRun(e) if e.requested_action.is_some() => super::notify::visual_action(code, hub, r, link, e).await,
        Event::CheckRun(_) | Event::Status(_) | Event::Visibility(_) => Ok(()),
        Event::Ping { .. } | Event::Ignored { .. } | Event::Installation { .. } | Event::InstallationRepositories { .. } => Ok(()),
    }
}
