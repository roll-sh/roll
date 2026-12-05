//! GitHub → roll: the import when a repo is connected, and webhooks afterwards.

use super::{Hub, Link, link_of, linked_repos, mirror, set_import, update_link};
use crate::db::{NewWork, now};
use crate::model::{ChangeState, RepoRow, WorkState};
use crate::service::LandOutcome;
use crate::{Caller, Code, Error, Result, cs_id};
use axum::http::{HeaderMap, StatusCode};
use bytes::Bytes;
use code_git::{Credentials, FetchArgs, ObjectId};
use code_github::webhook::{InstallationAction, IssueAction, RepositoriesAction};
use code_github::{ChangeDraft, DraftState, Event, PrState, PushDraft, WorkItemDraft, mapping};
use code_store::{ChangesetId, Edit, Expect, Kind, Mode, NewChangeset, Oid, Signature};
use code_sql::{OptionalExtension, params};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

/// Commits per `import_git` call, so progress shows while a big history imports.
const IMPORT_CHUNK: usize = 2000;
/// How long a webhook delivery is processed before GitHub gets a 202 and it finishes in the
/// background (GitHub gives up after 10 s).
const WEBHOOK_BUDGET: Duration = Duration::from_secs(8);

fn gh(e: code_github::Error) -> Error {
    Error::Internal(e.into())
}

fn oid_hex(s: &str) -> Option<Oid> {
    ObjectId::from_hex(s.as_bytes()).map(|o| Oid(o.0))
}

pub(super) async fn credentials(hub: &Hub, link: &Link) -> Result<(String, Credentials)> {
    let c = hub.client.git_credentials(link.installation_id, &link.owner, &link.repo).await.map_err(gh)?;
    Ok((c.url, Credentials { username: c.username, password: c.password, vouched: false }))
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
            let result = code.while_owner(&repo_id, import(&code, &hub, &repo_id)).await;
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
                    tracing::warn!(repo = %repo_id, error = %e, "GitHub import failed");
                    let commits = code.db.repo_by_id(&repo_id).ok().flatten().and_then(|r| r.import).and_then(|i| i["commits"].as_u64()).unwrap_or(0);
                    set_import(&code, &repo_id, "error", commits as usize, None, Some(&e.to_string()));
                }
            }
        }
    });
    code.track(repo_id, task.abort_handle());
}

async fn import(code: &Arc<Code>, hub: &Hub, repo_id: &str) -> Result<()> {
    let r = code.repo_by_id(repo_id)?;
    let link = link_of(&r).ok_or_else(|| Error::Invalid("not a GitHub repository".into()))?;
    let (url, creds) = credentials(hub, &link).await?;
    let fetched = hub.git.fetch(&url, Some(&creds), &FetchArgs::default()).await?;

    // Blobs, trees and tags first; then commits, parents first, in chunks.
    let mut commits: Vec<(ObjectId, Bytes)> = Vec::new();
    let mut rest = Vec::new();
    for o in fetched.objects {
        match o.kind {
            code_git::Kind::Commit => commits.push((o.id, o.data)),
            k => rest.push((kind(k), o.data)),
        }
    }
    let total = commits.len();
    set_import(code, repo_id, "importing", 0, Some(total), None);
    code.store.import_git(repo_id, rest).await?;
    let mut done = 0;
    for chunk in topo_order(commits).chunks(IMPORT_CHUNK) {
        code.store.import_git(repo_id, chunk.iter().map(|d| (Kind::Commit, d.clone())).collect()).await?;
        done += chunk.len();
        set_import(code, repo_id, "importing", done, Some(total), None);
    }

    // Refs: branches and tags as GitHub has them.
    let default_ref = code_store::full_ref(&r.default_branch);
    let mut remote_head = None;
    for rf in &fetched.refs.refs {
        if !rf.name.starts_with("refs/heads/") && !rf.name.starts_with("refs/tags/") {
            continue;
        }
        if rf.name == default_ref {
            remote_head = Some(rf.oid.to_hex());
        }
        let result = match code.store.changeset_of_git(repo_id, &Oid(rf.oid.0))? {
            Some(cs) => code.store.update_ref(repo_id, &rf.name, Expect::Any, Some(cs)).await,
            None if rf.peeled.is_some() => code.store.update_tag(repo_id, &rf.name, Expect::Any, Oid(rf.oid.0)).await,
            None => continue,
        };
        if let Err(e) = result {
            tracing::warn!(repo = %r.full_name(), r#ref = %rf.name, error = %e, "importing ref");
        }
    }
    update_link(code, repo_id, |l| l.remote_head = remote_head.clone())?;
    set_import(code, repo_id, "done", total, Some(total), None);

    // Open issues become work items, open PRs changes.
    let r = code.repo_by_id(repo_id)?;
    for issue in hub.client.list_issues(link.installation_id, &link.owner, &link.repo, None).await.map_err(gh)? {
        let d = issue_draft(hub, &issue);
        if d.state == DraftState::Open {
            upsert_issue(code, &r, &d, false)?;
        }
    }
    let prs = hub.client.list_pull_requests(link.installation_id, &link.owner, &link.repo, "open").await.map_err(gh)?;
    let drafts: Vec<ChangeDraft> = prs.iter().map(mapping::pull_request_draft).collect();
    let missing: Vec<String> = drafts.iter().map(|d| d.head_sha.clone()).collect();
    let _ = ensure_commits(code, hub, &r, &link, &missing).await?;
    for d in &drafts {
        if let Err(e) = upsert_pr(code, hub, &r, &link, d).await {
            tracing::warn!(repo = %r.full_name(), pr = d.github_pr, error = %e, "importing pull request");
        }
    }
    Ok(())
}

fn kind(k: code_git::Kind) -> Kind {
    match k {
        code_git::Kind::Commit => Kind::Commit,
        code_git::Kind::Tree => Kind::Tree,
        code_git::Kind::Blob => Kind::Blob,
        code_git::Kind::Tag => Kind::Tag,
    }
}

/// Commits ordered parents first (parents outside the set don't count).
fn topo_order(commits: Vec<(ObjectId, Bytes)>) -> Vec<Bytes> {
    let ids: HashSet<ObjectId> = commits.iter().map(|(id, _)| *id).collect();
    let mut parents: HashMap<ObjectId, Vec<ObjectId>> = HashMap::new();
    let mut data: HashMap<ObjectId, Bytes> = HashMap::new();
    for (id, d) in commits {
        let ps = code_git::parse_commit(&d).map(|c| c.parents).unwrap_or_default();
        parents.insert(id, ps.into_iter().filter(|p| ids.contains(p)).collect());
        data.insert(id, d);
    }
    // Iterative DFS, emitting a commit after its parents.
    let mut out = Vec::with_capacity(data.len());
    let mut done: HashSet<ObjectId> = HashSet::new();
    let mut roots: Vec<ObjectId> = data.keys().copied().collect();
    roots.sort();
    for root in roots {
        let mut stack = vec![(root, false)];
        while let Some((id, expanded)) = stack.pop() {
            if done.contains(&id) {
                continue;
            }
            if expanded {
                done.insert(id);
                out.push(data[&id].clone());
                continue;
            }
            stack.push((id, true));
            for p in &parents[&id] {
                if !done.contains(p) {
                    stack.push((*p, false));
                }
            }
        }
    }
    out
}

/// Fetch commits roll doesn't have yet (anything GitHub can reach), with what they need.
/// Fetch `shas` (and what they need) from GitHub into the store: the changesets it made (`cs_…`),
/// none when nothing was missing.
async fn ensure_commits(code: &Code, hub: &Hub, r: &RepoRow, link: &Link, shas: &[String]) -> Result<Vec<String>> {
    let mut wants = Vec::new();
    for s in shas {
        let Some(oid) = oid_hex(s) else { continue };
        if code.store.changeset_of_git(&r.id, &oid)?.is_none() && !code.store.has_git_object(&r.id, &oid)? {
            wants.push(ObjectId(oid.0));
        }
    }
    if wants.is_empty() {
        return Ok(Vec::new());
    }
    let haves: Vec<ObjectId> = code.store.refs(&r.id)?.iter().map(|i| ObjectId(i.commit.0)).collect();
    let (url, creds) = credentials(hub, link).await?;
    let fetched = hub.git.fetch(&url, Some(&creds), &FetchArgs { wants, haves, ..Default::default() }).await?;
    let mut commits = Vec::new();
    let mut rest = Vec::new();
    for o in fetched.objects {
        match o.kind {
            code_git::Kind::Commit => commits.push((o.id, o.data)),
            k => rest.push((kind(k), o.data)),
        }
    }
    let mut objects = rest;
    objects.extend(topo_order(commits).into_iter().map(|d| (Kind::Commit, d)));
    let report = code.store.import_git(&r.id, objects).await?;
    Ok(report.commits.iter().map(|(_, cs)| cs_id(cs)).collect())
}

async fn changeset_for(code: &Code, hub: &Hub, r: &RepoRow, link: &Link, sha: &str) -> Result<ChangesetId> {
    changeset_and_new(code, hub, r, link, sha).await.map(|(cs, _)| cs)
}

/// [`changeset_for`], and the changesets fetching it made.
async fn changeset_and_new(code: &Code, hub: &Hub, r: &RepoRow, link: &Link, sha: &str) -> Result<(ChangesetId, Vec<String>)> {
    let new = ensure_commits(code, hub, r, link, &[sha.to_string()]).await?;
    let oid = oid_hex(sha).ok_or_else(|| Error::Invalid(format!("bad commit id {sha}")))?;
    let cs = code.store.changeset_of_git(&r.id, &oid)?.ok_or_else(|| Error::NotFound(format!("commit {sha}")))?;
    Ok((cs, new))
}

/// A fork's pull request's head: what fetching it brought in is the fork's (MCP's lockdown),
/// every commit of it, not just the head.
async fn fork_changeset(code: &Code, hub: &Hub, r: &RepoRow, link: &Link, sha: &str, fork: bool) -> Result<ChangesetId> {
    let (cs, new) = changeset_and_new(code, hub, r, link, sha).await?;
    if fork {
        code.db.mark_outside(&r.id, &new)?;
    }
    Ok(cs)
}

// ── work items and changes from issues and PRs ──

/// `P0`…`P3` (or `priority: p1`) labels set the priority; 2 otherwise.
fn priority(labels: &[String]) -> i64 {
    for l in labels {
        let l = l.to_ascii_lowercase();
        let l = l.strip_prefix("priority:").map(str::trim).unwrap_or(&l);
        if let Some(n) = l.strip_prefix('p').and_then(|n| n.parse::<i64>().ok())
            && (0..=3).contains(&n)
        {
            return n;
        }
    }
    2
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

/// `closed_by_writer`: GitHub's `closed` event of an issue roll's App opened (a preview note's),
/// by someone GitHub says can push ([`super::commands::can_write`]): their close resolves the
/// note (`Code::work_closed_by_team`).
pub(crate) fn upsert_issue(code: &Code, r: &RepoRow, d: &WorkItemDraft, closed_by_writer: bool) -> Result<()> {
    let state = match d.state {
        DraftState::Open => WorkState::Open,
        DraftState::Completed => WorkState::Done,
        DraftState::NotPlanned => WorkState::Closed,
    };
    let title: String = d.title.chars().take(300).collect();
    let id = match code.db.work_by_source(&r.id, &d.external_id)? {
        None => {
            if state != WorkState::Open {
                return Ok(());
            }
            let id = crate::new_id("wi");
            code.db.insert_work(
                &id,
                &r.id,
                &NewWork {
                    title: &title,
                    body: &d.body,
                    labels: &d.labels,
                    priority: priority(&d.labels),
                    source: &d.external_id,
                    github_url: d.url.as_deref(),
                    state,
                    outside: d.outside,
                },
            )?;
            id
        }
        Some(mut w) => {
            w.title = title;
            w.body = d.body.clone();
            w.labels = d.labels.clone();
            w.priority = priority(&d.labels);
            w.github_url = d.url.clone().or(w.github_url);
            w.outside = d.outside;
            let finished = matches!(w.state, WorkState::Done | WorkState::Closed);
            match state {
                // Reopened on GitHub: back in the queue.
                WorkState::Open if finished => {
                    w.state = WorkState::Open;
                    w.claimed_by = None;
                    w.lease_until = None;
                    super::clear_mark(code, &format!("issue-closed:{}", w.id))?;
                }
                WorkState::Open => {}
                s => {
                    w.state = s;
                    w.lease_until = None;
                    // Closed on GitHub: nothing to tell GitHub back. Who closed it is the
                    // `closed` event's word only: a later edit of the closed issue, or roll's own
                    // close of an item finished in roll, keeps the mark it has.
                    let key = format!("issue-closed:{}", w.id);
                    if closed_by_writer {
                        super::set_mark(code, &key, super::CLOSED_BY_WRITER)?;
                    } else if !finished {
                        super::set_mark(code, &key, "github")?;
                    }
                }
            }
            code.db.update_work(&w)?;
            w.id
        }
    };
    if let Some(w) = code.db.work(&id)? {
        let w = code.work_view(w)?;
        code.emit(&r.id, "work", serde_json::to_value(&w).unwrap_or_default());
    }
    Ok(())
}

pub(crate) fn change_by_pr(code: &Code, repo_id: &str, pr: u64) -> Result<Option<String>> {
    Ok(code
        .db
        .sql()
        .query_row(
            "SELECT id FROM changes WHERE repo_id = ? AND github_pr = ? ORDER BY number DESC LIMIT 1",
            params![repo_id, pr as i64],
            |r| r.get(0),
        )
        .optional()?)
}

pub(crate) async fn upsert_pr(code: &Code, hub: &Hub, r: &RepoRow, link: &Link, d: &ChangeDraft) -> Result<()> {
    if d.base_ref != r.default_branch {
        // PRs into other branches aren't changes: roll lands on the default branch.
        return Ok(());
    }
    let same_repo = d.fork.is_none();
    let existing = match change_by_pr(code, &r.id, d.github_pr)? {
        Some(id) => code.db.change(&id)?,
        None if same_repo => code.db.change_by_branch(&r.id, &d.head_ref)?,
        None => None,
    };
    let title: String = d.title.chars().take(300).collect();
    let id = match (d.state, existing) {
        (PrState::Open, None) => {
            let cs = fork_changeset(code, hub, r, link, &d.head_sha, !same_repo).await?;
            let input = json!({
                "title": title,
                "body": d.body,
                "changeset": cs_id(&cs),
                "author": d.author.clone().unwrap_or_else(|| "github".into()),
                "draft": d.draft,
            });
            let branch = same_repo.then_some(d.head_ref.as_str());
            // A fork's PR is code from outside the repo: no automatic checks or previews.
            code.create_change_as(r, &Caller::Admin, &input, branch, same_repo).await?.id
        }
        (PrState::Open, Some(c)) => {
            let cs = fork_changeset(code, hub, r, link, &d.head_sha, !same_repo).await?;
            if c.state == ChangeState::Closed {
                code.db.set_change_state(&c.id, ChangeState::Open, None, None)?;
            }
            if c.head != cs_id(&cs) && c.state != ChangeState::Landed {
                code.revise_change(r, &Caller::Admin, &code.change_or_404(&c.id)?, &json!({ "changeset": cs_id(&cs) })).await?;
            }
            // Draft on GitHub, draft in roll (marking a queued change draft dequeues it).
            let now_c = code.change_or_404(&c.id)?;
            if now_c.draft != d.draft && now_c.state != ChangeState::Landed {
                code.update_change(r, &now_c, &json!({ "draft": d.draft }))?;
            }
            c.id
        }
        (PrState::Closed, Some(c)) => {
            if !matches!(c.state, ChangeState::Landed | ChangeState::Closed) {
                // Through close_change, so a queued change leaves the queue (and its batch).
                code.close_change(&c)?;
            }
            c.id
        }
        // Merged on GitHub: the push to the default branch brings the commits.
        (PrState::Merged, Some(c)) => {
            if c.state != ChangeState::Landed {
                // It mustn't land a second time from the merge queue.
                code.queued_change_moved(r, &c, false)?;
                code.db.set_change_state(&c.id, ChangeState::Landed, None, None)?;
                super::set_mark(code, &format!("pr-landed:{}", c.id), "github")?;
            }
            c.id
        }
        (_, None) => return Ok(()),
    };
    // Its labels are the pull request's (at most 20, 50 characters each, as roll's own; the ones
    // roll acts on first, so a long list doesn't lose them).
    let mut labels: Vec<String> = d.labels.iter().map(|l| l.trim().chars().take(50).collect::<String>()).filter(|l| !l.is_empty()).collect();
    labels.sort_by_key(|l| !matches!(l.to_ascii_lowercase().as_str(), "no-preview" | "preview"));
    labels.truncate(20);
    // Who GitHub says opened it, never roll's own App (a pull request roll opened for a change
    // someone made in roll): the one author roll previews' `skip_authors` trusts.
    let opener = d.author.as_deref().filter(|a| *a != hub.config.bot_login());
    code.db.sql().execute(
        "UPDATE changes SET github_pr = ?, github_url = ?, github_author = ?, title = ?, body = ?, labels = ?, updated_at = ? WHERE id = ?",
        params![d.github_pr as i64, d.url, opener, title, d.body, serde_json::to_string(&labels).unwrap_or_else(|_| "[]".into()), now(), id],
    )?;
    let c = code.change_or_404(&id)?;
    code.emit(&r.id, "change", serde_json::to_value(&c).unwrap_or_default());
    Ok(())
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
    apply_push(code, hub, r, link, p, is_default).await?;
    // Its commits are in roll now: roll secrets' check of what it adds, on the repo's owner.
    super::push_scan::queue(code, r, p).await
}

/// A push from someone else than roll, brought into roll.
async fn apply_push(code: &Arc<Code>, hub: &Hub, r: &RepoRow, link: &Link, p: &PushDraft, is_default: bool) -> Result<()> {
    if is_default {
        mirror::observed(code, &r.id, p.after.clone());
        let Some(after) = &p.after else { return Ok(()) };
        return ingest_default(code, hub, r, link, p.before.as_deref(), after).await;
    }
    if let Some(tag) = p.ref_name.strip_prefix("refs/tags/") {
        let name = format!("refs/tags/{tag}");
        return match &p.after {
            None => Ok(code.store.update_ref(&r.id, &name, Expect::Any, None).await?),
            Some(after) => {
                let _ = ensure_commits(code, hub, r, link, std::slice::from_ref(after)).await?;
                let oid = oid_hex(after).ok_or_else(|| Error::Invalid(format!("bad object id {after}")))?;
                match code.store.changeset_of_git(&r.id, &oid)? {
                    Some(cs) => Ok(code.store.update_ref(&r.id, &name, Expect::Any, Some(cs)).await?),
                    None => Ok(code.store.update_tag(&r.id, &name, Expect::Any, oid).await?),
                }
            }
        };
    }
    let Some(branch) = p.branch() else { return Ok(()) };
    let name = code_store::full_ref(branch);
    let Some(after) = &p.after else {
        code.store.update_ref(&r.id, &name, Expect::Any, None).await?;
        if let Some(c) = code.db.change_by_branch(&r.id, branch)?
            && c.github_pr.is_none()
        {
            code.close_change(&c)?;
        }
        return Ok(());
    };
    let cs = changeset_for(code, hub, r, link, after).await?;
    code.store.update_ref(&r.id, &name, Expect::Any, Some(cs)).await?;
    match code.db.change_by_branch(&r.id, branch)? {
        Some(c) if c.head == cs_id(&cs) => {}
        Some(c) => {
            code.revise_change(r, &Caller::Admin, &c, &json!({ "changeset": cs_id(&cs) })).await?;
        }
        None => {
            let info = code.store.info(&r.id, &cs)?.ok_or_else(|| Error::NotFound("pushed commit".into()))?;
            let input = json!({
                "title": info.summary,
                "body": info.message.split_once('\n').map(|(_, b)| b.trim()).unwrap_or(""),
                "changeset": cs_id(&cs),
                "author": p.sender.clone().unwrap_or_else(|| "github".into()),
            });
            code.create_change(r, &Caller::Admin, &input, Some(branch)).await?;
        }
    }
    Ok(())
}

/// Someone pushed to the default branch on GitHub. It's landed history: a fast-forward when roll
/// has nothing newer; when both moved, roll merges GitHub's commits in (first parent stays
/// roll's mainline, so GitHub fast-forwards to the merge). Overlapping files block the mirror.
async fn ingest_default(code: &Arc<Code>, hub: &Hub, r: &RepoRow, link: &Link, before: Option<&str>, after: &str) -> Result<()> {
    let remote = changeset_for(code, hub, r, link, after).await?;
    for _ in 0..3 {
        let head = code.head(r)?;
        let Some(head) = head else {
            return land(code, r, remote).await;
        };
        if code.store.is_ancestor(&r.id, &head, &remote)? {
            return land(code, r, remote).await;
        }
        if code.store.is_ancestor(&r.id, &remote, &head)? {
            return Ok(());
        }
        let base = [before.map(str::to_string), link.remote_head.clone()]
            .into_iter()
            .flatten()
            .filter_map(|s| oid_hex(&s))
            .filter_map(|o| code.store.changeset_of_git(&r.id, &o).ok().flatten())
            .find(|b| {
                code.store.is_ancestor(&r.id, b, &head).unwrap_or(false) && code.store.is_ancestor(&r.id, b, &remote).unwrap_or(false)
            });
        // No push said where GitHub started from (a reconcile after an outage): the newest of
        // GitHub's first parents that's on roll's mainline, within the commits GitHub got.
        let base = match base {
            Some(b) => Some(b),
            None => first_parent_on(code, &r.id, &remote, &head)?,
        };
        let Some(base) = base else {
            return blocked(code, r, "GitHub's history was rewritten; roll can't merge it automatically".into());
        };
        let theirs = code.store.compare(&r.id, &base, &remote)?;
        let ours: HashSet<String> = code.store.compare(&r.id, &base, &head)?.into_iter().map(|f| f.path.as_str().to_string()).collect();
        let overlap: Vec<String> = theirs.iter().map(|f| f.path.as_str().to_string()).filter(|p| ours.contains(p)).collect();
        if !overlap.is_empty() {
            return blocked(code, r, format!("GitHub and roll both changed {}; merge on one side", overlap.join(", ")));
        }
        let mut edits = Vec::with_capacity(theirs.len());
        for f in &theirs {
            let edit = match (f.new_oid, f.new_mode) {
                (Some(_), Some(Mode::Gitlink)) => return blocked(code, r, format!("{} is a submodule; merge on one side", f.path.as_str())),
                (Some(oid), Some(mode)) => Edit::Blob { oid, mode },
                _ => Edit::Delete,
            };
            edits.push((f.path.clone(), edit));
        }
        let short = &after[..after.len().min(12)];
        let message = format!(
            "Merge {branch} from GitHub ({short})\n\nGitHub's {branch} moved while roll was landing; roll merged it so both stay in sync.\n",
            branch = r.default_branch
        );
        let merge = code
            .store
            .create_changeset(
                &r.id,
                NewChangeset {
                    base: Some(head),
                    other_parents: vec![remote],
                    author: Signature::now("roll", "code@roll.sh"),
                    committer: None,
                    message,
                    edits,
                },
            )
            .await?;
        match code.land(r, None, merge, None).await? {
            LandOutcome::Landed(_) => return Ok(()),
            // The head moved under us; look again.
            LandOutcome::Conflict(_) => continue,
        }
    }
    blocked(code, r, "roll's main kept moving while merging GitHub's; will retry on the next push".into())
}

/// How far back [`first_parent_on`] walks GitHub's history.
const BASE_WALK: usize = 10_000;

/// The first of `remote`'s first-parent ancestors that's an ancestor of `head` (at most
/// [`BASE_WALK`] steps).
fn first_parent_on(code: &Code, repo: &str, remote: &ChangesetId, head: &ChangesetId) -> Result<Option<ChangesetId>> {
    let mut at = *remote;
    for _ in 0..BASE_WALK {
        let Some(meta) = code.store.meta(repo, &at)? else { return Ok(None) };
        let Some(parent) = meta.cs.parents.first().copied() else { return Ok(None) };
        if code.store.is_ancestor(repo, &parent, head)? {
            return Ok(Some(parent));
        }
        at = parent;
    }
    Ok(None)
}

async fn land(code: &Code, r: &RepoRow, cs: ChangesetId) -> Result<()> {
    match code.land(r, None, cs, None).await? {
        LandOutcome::Landed(_) => Ok(()),
        LandOutcome::Conflict(c) => blocked(code, r, format!("conflict ingesting GitHub's push: {}", c.paths.iter().map(|p| p.path.as_str()).collect::<Vec<_>>().join(", "))),
    }
}

fn blocked(code: &Code, r: &RepoRow, why: String) -> Result<()> {
    tracing::warn!(repo = %r.full_name(), "{why}");
    update_link(code, &r.id, |l| {
        l.mirror.state = "paused".into();
        l.mirror.error = Some(why.clone());
    })?;
    Ok(())
}

// ── webhooks ──

/// `POST /v1/code/github/webhook`: verified and de-duplicated by whichever node receives it.
/// Events about the App are handled here; each connected repo's part is recorded
/// ([`super::inbox`]) and handled on that repo's owner. GitHub gets 2xx only once every part
/// is handled or recorded.
pub async fn webhook(code: Arc<Code>, headers: HeaderMap, body: Bytes) -> Result<StatusCode> {
    let Some(hub) = code.github_hub().cloned() else { return Err(Error::NotFound("GitHub App".into())) };
    let header = |k: &str| headers.get(k).and_then(|v| v.to_str().ok());
    if !code_github::verify_signature(hub.config.webhook_secret.as_bytes(), &body, header("x-hub-signature-256")) {
        return Err(Error::Unauthorized);
    }
    let event_name = header("x-github-event").unwrap_or("").to_string();
    let event = Event::parse(&event_name, &body).map_err(|e| Error::Invalid(e.to_string()))?;
    let delivery = header("x-github-delivery").map(str::to_string);
    let repos: Vec<String> = match repo_of(&event) {
        Some(full_name) => repos_for(&code, full_name)?.into_iter().map(|(r, _)| r.id).collect(),
        None => Vec::new(),
    };
    let Some((receipt, parts, claimed_until)) = super::inbox::persist(&code, &hub, delivery.as_deref(), &event_name, &body, &repos)? else {
        return Ok(StatusCode::OK);
    };
    // Another product's ear (roll apps' Git URL services): pushes and pull requests, once per
    // delivery, whether roll code has the repository or not.
    if matches!(event_name.as_str(), "push" | "pull_request")
        && let Some(listener) = code.github_listener.get()
    {
        listener(&event_name, &body);
    }
    let task = tokio::spawn({
        let code = code.clone();
        async move {
            if repo_of(&event).is_none() {
                return match handle_app(&code, event) {
                    Ok(()) => (super::inbox::Outcome::Done, Vec::new()),
                    Err(e) => (super::inbox::Outcome::Failed(e), Vec::new()),
                };
            }
            let mut unreached = Vec::new();
            for (id, repo) in &parts {
                match run_part(&code, repo, id, claimed_until).await {
                    super::inbox::Outcome::Done => {}
                    super::inbox::Outcome::Unavailable => unreached.push((id.clone(), repo.clone())),
                    failed => return (failed, unreached),
                }
            }
            let outcome = if unreached.is_empty() { super::inbox::Outcome::Done } else { super::inbox::Outcome::Unavailable };
            (outcome, unreached)
        }
    });
    match tokio::time::timeout(WEBHOOK_BUDGET, task).await {
        Ok(Ok((super::inbox::Outcome::Done, _))) => Ok(StatusCode::OK),
        Ok(Ok((super::inbox::Outcome::Failed(e), _))) => {
            tracing::warn!(event = %event_name, error = %e, "GitHub webhook failed");
            // GitHub is told, and its redelivery runs the whole delivery again.
            super::inbox::forget(&code, &receipt, delivery.as_deref());
            Err(e)
        }
        // Recorded: the owners handle them once they can (or whoever takes their repos next).
        Ok(Ok((super::inbox::Outcome::Unavailable, unreached))) => {
            let ids: Vec<String> = unreached.iter().map(|(id, _)| id.clone()).collect();
            super::inbox::release(&code, &ids, claimed_until);
            for (_, repo) in &unreached {
                code.kick_owner(repo);
            }
            Ok(StatusCode::ACCEPTED)
        }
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

fn set_connected(code: &Arc<Code>, filter: impl Fn(&Link) -> bool, connected: bool, why: &str) -> Result<()> {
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
                InstallationAction::Deleted => set_connected(code, |l| l.installation_id == id, false, "the GitHub App was uninstalled"),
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
        Event::PullRequest(e) => upsert_pr(code, hub, r, link, &mapping::pull_request_draft(&e.pull_request)).await,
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
            upsert_issue(code, r, &issue_draft(hub, &e.issue), by_writer)
        }
        Event::CheckRun(e) if e.requested_action.is_some() => super::notify::visual_action(code, hub, r, link, e).await,
        Event::CheckRun(_) | Event::Status(_) | Event::Visibility(_) => Ok(()),
        Event::Ping { .. } | Event::Ignored { .. } | Event::Installation { .. } | Event::InstallationRepositories { .. } => Ok(()),
    }
}
