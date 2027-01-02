//! A host → roll, for every host (GitHub's App too): history imported byte-exactly (commit ids
//! match the host's), branch pushes and merge requests into changes, issues into work items, and
//! a push to the default branch ingested as landed history. What differs per host is a [`Side`]:
//! where git fetches from, and what the repo's link records.

use crate::db::{NewWork, now};
use crate::model::{ChangeState, RepoRow, WorkState};
use crate::service::LandOutcome;
use crate::{Caller, Code, Error, Result, cs_id};
use bytes::Bytes;
use code_forge::{ChangeDraft, ChangeState as MrState, DraftState, HostKind, PushDraft, WorkItemDraft};
use code_git::{Credentials, ObjectId, RefList};
use code_sql::{OptionalExtension, params};
use code_store::{ChangesetId, Edit, Expect, Kind, Mode, NewChangeset, Oid, Signature};
use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use serde_json::json;
use std::collections::{HashMap, HashSet};

/// Commits per `import_git` call, so progress shows while a big history imports.
const IMPORT_CHUNK: usize = 2000;

/// About how many bytes (unpacked) one fetch of an import brings: what a node holds of a history
/// at once. A single commit bigger than this still comes, alone, up to [`code_git::Limits`].
const IMPORT_BATCH_BYTES: u64 = 128 << 20;

/// Where git reaches a repository on the host, and with what.
#[derive(Clone)]
pub(crate) struct Endpoint {
    pub url: String,
    pub creds: Option<Credentials>,
}

/// How long work that asks a host may go on asking: to a limit, or until its repo starts moving to another node. What came by then is
/// stored to its end.
pub(crate) struct Until {
    at: tokio::time::Instant,
    moving: Shared<BoxFuture<'static, ()>>,
}

impl Until {
    pub(crate) fn new(limit: std::time::Duration, moving: impl Future<Output = ()> + Send + 'static) -> Until {
        Until { at: tokio::time::Instant::now() + limit, moving: moving.boxed().shared() }
    }

    pub(crate) fn is_over(&self) -> bool {
        tokio::time::Instant::now() >= self.at || self.moving.clone().now_or_never().is_some()
    }

    /// `asked`'s answer, if it comes in time.
    pub(crate) async fn wait<T>(&self, asked: impl Future<Output = T>) -> Result<T> {
        tokio::select! {
            biased;
            () = self.moving.clone() => {}
            () = tokio::time::sleep_until(self.at) => {}
            v = asked => return Ok(v),
        }
        Err(Error::Unavailable("the time for asking the host is over".into()))
    }
}

/// A connected repo's host, as ingesting needs it.
#[async_trait::async_trait]
pub(crate) trait Side: Send + Sync {
    /// How long it may be asked; without an end for a delivery or an import.
    fn until(&self) -> Option<&Until> {
        None
    }

    fn kind(&self) -> HostKind;
    fn git(&self) -> &code_git::Client;
    /// The repository's git endpoint, with fresh credentials.
    async fn endpoint(&self) -> Result<Endpoint>;
    /// Where a merge request's head is fetched from: the repository itself where the host keeps
    /// merge requests' heads there ([`HostKind::change_head_ref`]) or the change isn't a fork's,
    /// else the fork's clone URL (fetched as the tenant's URL it is).
    async fn change_endpoint(&self, code: &Code, d: &ChangeDraft) -> Result<Endpoint> {
        let base = self.endpoint().await?;
        match (&d.fork, &d.head_clone_url) {
            (Some(_), Some(url)) if self.kind().change_head_ref(d.number).is_none() => {
                code.check_host_url(url)?;
                Ok(Endpoint { url: url.clone(), creds: base.creds })
            }
            _ => Ok(base),
        }
    }
    /// The host's default branch as the link last saw it.
    fn remote_head(&self) -> Option<String>;
    /// The host's default branch was seen at `sha` (the mirror learns of it).
    fn observed(&self, code: &Code, repo_id: &str, sha: Option<String>);
    /// The mirror can't go on until someone reconciles: why, for `mirror.error`.
    fn pause(&self, code: &Code, repo_id: &str, why: String) -> Result<()>;
    /// The account the host says opened the merge request, kept as the change's
    /// `github_author` (any host's, despite the name): the one author roll previews'
    /// `skip_authors` trusts. `None` keeps what was recorded (a delivery that doesn't name
    /// them); `Some(None)` records that nobody the host vouches for opened it. Every host's API
    /// names the account that opened a merge request (GitLab's username, Bitbucket's account
    /// uuid, Gitea's login, Azure's creator), never a commit's author line.
    fn opener(&self, d: &ChangeDraft) -> Option<Option<String>> {
        d.author.clone().map(Some)
    }
}

pub(crate) fn oid_hex(s: &str) -> Option<Oid> {
    ObjectId::from_hex(s.as_bytes()).map(|o| Oid(o.0))
}

fn kind(k: code_git::Kind) -> Kind {
    match k {
        code_git::Kind::Commit => Kind::Commit,
        code_git::Kind::Tree => Kind::Tree,
        code_git::Kind::Blob => Kind::Blob,
        code_git::Kind::Tag => Kind::Tag,
    }
}

/// The name in sentences: "GitHub", "GitLab", "The git remote" at a sentence's start.
fn sentence(kind: HostKind) -> String {
    let d = kind.display();
    let mut c = d.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

// ── import ──

/// Fetch every branch and tag, import the objects (commits parents first, with progress), and
/// set roll's refs to the host's. The host's refs (for its `HEAD` and default branch) and how
/// many commits the history has. The history comes in batches of about [`IMPORT_BATCH_BYTES`]
/// ([`code_git::History`]), each stored before the next is fetched: memory stays bounded however
/// big the history is, and an import begun again goes on from what's stored.
pub(crate) async fn import_history(code: &Code, side: &dyn Side, r: &RepoRow, progress: impl Fn(usize, Option<usize>)) -> Result<(RefList, usize)> {
    let ep = side.endpoint().await?;
    let has = |o: &ObjectId| code.store.has_git_object(&r.id, &Oid(o.0)).unwrap_or(false);
    let mut history = side.git().history(&ep.url, ep.creds.as_ref(), &[], &[], IMPORT_BATCH_BYTES, has).await?;
    progress(history.done(), history.total());
    loop {
        // Credentials can expire during a long import (GitHub's installation tokens: an hour).
        history.set_auth(side.endpoint().await?.creds);
        let Some(batch) = history.next(has).await? else { break };
        store_objects(code, r, batch.objects, false).await?;
        progress(history.done(), history.total());
    }
    let total = history.total().unwrap_or(history.done());
    let refs = history.refs;
    for rf in &refs.refs {
        if !rf.name.starts_with("refs/heads/") && !rf.name.starts_with("refs/tags/") {
            continue;
        }
        let result = match code.store.changeset_of_git(&r.id, &Oid(rf.oid.0))? {
            Some(cs) => code.store.update_ref(&r.id, &rf.name, Expect::Any, Some(cs)).await,
            None if rf.peeled.is_some() => code.store.update_tag(&r.id, &rf.name, Expect::Any, Oid(rf.oid.0)).await,
            None => continue,
        };
        if let Err(e) = result {
            tracing::warn!(repo = %r.full_name(), r#ref = %rf.name, error = %e, "importing ref");
        }
    }
    Ok((refs, total))
}

/// Fetched objects into the store: trees and blobs first, then commits parents first, a chunk at a
/// time, and tags last: one that's there isn't fetched again, nor what it names. Commits from `outside` are known as such before
/// they're stored.
async fn store_objects(code: &Code, r: &RepoRow, objects: Vec<code_git::Object>, outside: bool) -> Result<()> {
    let mut commits: Vec<(ObjectId, Bytes)> = Vec::new();
    let (mut rest, mut tags) = (Vec::new(), Vec::new());
    for o in objects {
        match o.kind {
            code_git::Kind::Commit => commits.push((o.id, o.data)),
            code_git::Kind::Tag => tags.push((Kind::Tag, o.data)),
            k => rest.push((kind(k), o.data)),
        }
    }
    crate::git::import(&code.store, &r.id, rest, Default::default(), None).await?;
    for chunk in topo_order(commits).chunks(IMPORT_CHUNK) {
        let marked = match (outside, code.me.upgrade()) {
            (false, _) => None,
            (true, None) => return Err(Error::Unavailable("roll is stopping".into())),
            (true, Some(code)) => {
                let repo = r.id.clone();
                Some(Box::new(move |new: &[ChangesetId]| code.db.mark_outside(&repo, &new.iter().map(cs_id).collect::<Vec<_>>())) as crate::git::Before)
            }
        };
        crate::git::import(&code.store, &r.id, chunk.iter().map(|d| (Kind::Commit, d.clone())).collect(), Default::default(), marked).await?;
    }
    crate::git::import(&code.store, &r.id, tags, Default::default(), None).await?;
    Ok(())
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

/// Fetch `shas` (and what they need) from `ep` into the store, as code from `outside` or not ([`change_changeset`]). Bounded like
/// an import ([`import_history`]): a push of a big history comes in batches too.
async fn ensure_commits_from(code: &Code, side: &dyn Side, r: &RepoRow, ep: &Endpoint, shas: &[String], outside: bool) -> Result<()> {
    let mut wants = Vec::new();
    for s in shas {
        let Some(oid) = oid_hex(s) else { continue };
        if code.store.changeset_of_git(&r.id, &oid)?.is_none() && !code.store.has_git_object(&r.id, &oid)? {
            wants.push(ObjectId(oid.0));
        }
    }
    if wants.is_empty() {
        return Ok(());
    }
    let haves: Vec<ObjectId> = code.store.refs(&r.id)?.iter().map(|i| ObjectId(i.commit.0)).collect();
    let has = |o: &ObjectId| code.store.has_git_object(&r.id, &Oid(o.0)).unwrap_or(false);
    let mut history = in_time(side, side.git().history(&ep.url, ep.creds.as_ref(), &wants, &haves, IMPORT_BATCH_BYTES, has)).await??;
    while let Some(batch) = in_time(side, history.next(has)).await?? {
        store_objects(code, r, batch.objects, outside).await?;
    }
    Ok(())
}

/// What the host answers, in the time there is for asking it ([`Side::until`]).
async fn in_time<T>(side: &dyn Side, asked: impl Future<Output = T>) -> Result<T> {
    match side.until() {
        Some(u) => u.wait(asked).await,
        None => Ok(asked.await),
    }
}

/// Fetch commits roll doesn't have yet (anything the host can reach) from the repository.
pub(crate) async fn ensure_commits(code: &Code, side: &dyn Side, r: &RepoRow, shas: &[String]) -> Result<()> {
    ensure_commits_of(code, side, r, shas, false).await
}

/// [`ensure_commits`], as code from `outside` or not ([`change_changeset`]).
pub(crate) async fn ensure_commits_of(code: &Code, side: &dyn Side, r: &RepoRow, shas: &[String], outside: bool) -> Result<()> {
    let have = |o: &Oid| code.store.changeset_of_git(&r.id, o).ok().flatten().is_some() || code.store.has_git_object(&r.id, o).unwrap_or(false);
    if shas.iter().filter_map(|s| oid_hex(s)).all(|o| have(&o)) {
        return Ok(());
    }
    let ep = in_time(side, side.endpoint()).await??;
    ensure_commits_from(code, side, r, &ep, shas, outside).await
}

async fn changeset_for(code: &Code, side: &dyn Side, r: &RepoRow, sha: &str) -> Result<ChangesetId> {
    ensure_commits(code, side, r, &[sha.to_string()]).await?;
    let oid = oid_hex(sha).ok_or_else(|| Error::Invalid(format!("bad commit id {sha}")))?;
    code.store.changeset_of_git(&r.id, &oid)?.ok_or_else(|| Error::NotFound(format!("commit {sha}")))
}

/// Whether what merge request `d` brings is code from outside.
pub(crate) fn is_outside(d: &ChangeDraft) -> bool {
    d.fork.is_some() || d.outside
}

/// A merge request's head: what fetching it brought in is outside code when it's a fork's (or
/// otherwise outside, [`ChangeDraft::outside`]: MCP's lockdown), every commit of it, not just
/// the head.
pub(crate) async fn change_changeset(code: &Code, side: &dyn Side, r: &RepoRow, d: &ChangeDraft) -> Result<ChangesetId> {
    let oid = oid_hex(&d.head_sha).ok_or_else(|| Error::Invalid(format!("bad commit id {}", d.head_sha)))?;
    if code.store.changeset_of_git(&r.id, &oid)?.is_none() {
        let ep = in_time(side, side.change_endpoint(code, d)).await??;
        ensure_commits_from(code, side, r, &ep, std::slice::from_ref(&d.head_sha), is_outside(d)).await?;
    }
    code.store.changeset_of_git(&r.id, &oid)?.ok_or_else(|| Error::NotFound(format!("commit {}", d.head_sha)))
}

// ── work items and changes from issues and merge requests ──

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

/// An issue as a work item. `closed_by_writer`: the close of an issue roll opened (a preview
/// note's) by someone the host says can push, which resolves the note
/// (`Code::work_closed_by_team`).
pub(crate) fn upsert_issue(code: &Code, host: HostKind, r: &RepoRow, d: &WorkItemDraft, closed_by_writer: bool) -> Result<()> {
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
                // Reopened on the host: back in the queue.
                WorkState::Open if finished => {
                    w.state = WorkState::Open;
                    w.claimed_by = None;
                    w.lease_until = None;
                    crate::github::clear_mark(code, &format!("issue-closed:{}", w.id))?;
                }
                WorkState::Open => {}
                s => {
                    w.state = s;
                    w.lease_until = None;
                    // Closed on the host: nothing to tell it back. Who closed it is the close's
                    // word only: a later edit of the closed issue, or roll's own close of an item
                    // finished in roll, keeps the mark it has.
                    let key = format!("issue-closed:{}", w.id);
                    if closed_by_writer {
                        crate::github::set_mark(code, &key, crate::github::CLOSED_BY_WRITER)?;
                    } else if !finished {
                        crate::github::set_mark(code, &key, host.as_str())?;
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

/// The change a host's merge request `number` became.
pub(crate) fn change_by_number(code: &Code, repo_id: &str, number: u64) -> Result<Option<String>> {
    Ok(code
        .db
        .sql()
        .query_row("SELECT id FROM changes WHERE repo_id = ? AND github_pr = ? ORDER BY number DESC LIMIT 1", params![repo_id, number as i64], |r| r.get(0))
        .optional()?)
}

/// The longest base branch name roll keeps (git hosts stop at 244 to 255 bytes).
const MAX_BRANCH: usize = 255;

/// The branch merge request `d` is into, when it isn't the repo's default branch
/// ([`crate::model::Change::base_branch`]): a stack's lower branch, a release branch. A draft
/// that names no base branch is refused: roll would take it for one into the default branch, and
/// offer to land there what its host merges somewhere else.
pub(crate) fn into_branch<'a>(default_branch: &str, d: &'a ChangeDraft) -> Result<Option<&'a str>> {
    let base = d.base_ref.trim();
    if base.is_empty() {
        return Err(Error::Invalid(format!("merge request {} names no base branch: roll can't tell what it's into", d.number)));
    }
    if base.len() > MAX_BRANCH {
        return Err(Error::Invalid(format!("merge request {}'s base branch's name is over {MAX_BRANCH} bytes", d.number)));
    }
    Ok((base != default_branch).then_some(base))
}

/// A merge request as a change: opened, revised, drafted, closed, reopened or landed on the
/// host. One into another branch than the default one is a change too, its base branch kept
/// ([`into_branch`]): it has its checks, its preview and its comment, and its host lands it
/// (roll lands on the default branch only). Retargeted on the host (or moved to the default
/// branch when the branch under it merged), the same change follows ([`Code::follow_base`]).
pub(crate) async fn upsert_change(code: &Code, side: &dyn Side, r: &RepoRow, d: &ChangeDraft) -> Result<()> {
    let into = into_branch(&r.default_branch, d)?;
    // A fork's, or outside code pushed to the repository itself (AGit flow), is someone's who may
    // not be able to push: untrusted, and it adopts no branch.
    let same_repo = d.fork.is_none() && !d.outside;
    // Its branch's change is this merge request's, unless another merge request has it: one
    // branch can be the head of two, into different branches, and each is a change of its own
    // (the second without the branch: its merge request's deliveries move it, not the push).
    let by_branch = if same_repo { code.db.change_by_branch(&r.id, &d.head_ref)? } else { None };
    let taken = by_branch.as_ref().is_some_and(|c| c.github_pr.is_some_and(|n| n != d.number));
    let existing = match change_by_number(code, &r.id, d.number)? {
        Some(id) => code.db.change(&id)?,
        None if !taken => by_branch,
        None => None,
    };
    let title: String = d.title.chars().take(300).collect();
    let id = match (d.state, existing) {
        (MrState::Open, None) => {
            let cs = change_changeset(code, side, r, d).await?;
            // By the account that opened it, as the host shows it; a draft that doesn't say (the
            // caller reads the merge request in full first) leaves it to the head's commit author.
            let input = json!({
                "title": title,
                "body": d.body,
                "changeset": cs_id(&cs),
                "author": shown_author(d),
                "draft": d.draft,
            });
            let branch = (same_repo && !taken).then_some(d.head_ref.as_str());
            // A fork's merge request is code from outside the repo: no automatic checks or
            // previews.
            code.create_change_with(r, &Caller::Admin, &input, branch, crate::service::Made { trusted: same_repo, into, ..Default::default() }).await?.id
        }
        (MrState::Open, Some(c)) => {
            let cs = change_changeset(code, side, r, d).await?;
            if c.state == ChangeState::Closed {
                code.db.set_change_state(&c.id, ChangeState::Open, None, None)?;
            }
            // Into the branch its host says now, before its head moves: a revision's base is
            // where it left that one.
            // A merge request adopting its branch's change (pushed before it opened) moves nothing
            // anyone was told of.
            code.follow_base(r, &code.change_or_404(&c.id)?, into, c.github_pr.is_some())?;
            if c.head != cs_id(&cs) && c.state != ChangeState::Landed {
                code.revise_change(r, &Caller::Admin, &code.change_or_404(&c.id)?, &json!({ "changeset": cs_id(&cs) })).await?;
            }
            // Draft on the host, draft in roll (marking a queued change draft dequeues it).
            let now_c = code.change_or_404(&c.id)?;
            if now_c.draft != d.draft && now_c.state != ChangeState::Landed {
                code.update_change(r, &now_c, &json!({ "draft": d.draft }))?;
            }
            c.id
        }
        (MrState::Closed, Some(c)) => {
            if !matches!(c.state, ChangeState::Landed | ChangeState::Closed) {
                // Through close_change, so a queued change leaves the queue (and its batch).
                code.close_change(&c, None)?;
            }
            c.id
        }
        // Merged on the host: the push to the default branch brings the commits (one into
        // another branch is merged there, its base branch kept: landed where it was for).
        (MrState::Merged, Some(c)) => {
            code.follow_base(r, &c, into, c.github_pr.is_some())?;
            if c.state != ChangeState::Landed {
                // It mustn't land a second time from the merge queue.
                code.queued_change_moved(r, &c, false)?;
                code.db.set_change_state(&c.id, ChangeState::Landed, None, None)?;
                crate::github::set_mark(code, &format!("pr-landed:{}", c.id), side.kind().as_str())?;
            }
            c.id
        }
        (_, None) => return Ok(()),
    };
    // Its labels are the merge request's (at most 20, 50 characters each, as roll's own; the
    // ones roll acts on first, so a long list doesn't lose them).
    let mut labels: Vec<String> = d.labels.iter().map(|l| l.trim().chars().take(50).collect::<String>()).filter(|l| !l.is_empty()).collect();
    labels.sort_by_key(|l| !matches!(l.to_ascii_lowercase().as_str(), "no-preview" | "preview"));
    labels.truncate(20);
    let opener = side.opener(d);
    let shown = opener.as_ref().map(|o| o.as_ref().and(shown_author(d)));
    // A change made before roll read a merge request's author in full is named after its host
    // (`gitlab`): the opener's name replaces that.
    code.db.sql().execute(
        "UPDATE changes SET github_pr = ?, github_url = ?, host = ?, github_author = CASE WHEN ? = 1 THEN ? ELSE github_author END, \
         host_author = CASE WHEN ? = 1 THEN ? ELSE host_author END, author = CASE WHEN author = ? AND ? = 1 THEN ? ELSE author END, \
         title = ?, body = ?, labels = ?, updated_at = ? WHERE id = ?",
        params![
            d.number as i64,
            d.url,
            side.kind().as_str(),
            opener.is_some() as i64,
            opener.clone().flatten(),
            shown.is_some() as i64,
            shown.clone().flatten(),
            side.kind().as_str(),
            shown.as_ref().is_some_and(Option::is_some) as i64,
            shown.flatten().unwrap_or_default(),
            title,
            d.body,
            serde_json::to_string(&labels).unwrap_or_else(|_| "[]".into()),
            now(),
            id
        ],
    )?;
    let c = code.change_or_404(&id)?;
    code.emit(&r.id, "change", serde_json::to_value(&c).unwrap_or_default());
    Ok(())
}

/// How the host shows the account that opened merge request `d` to people.
fn shown_author(d: &ChangeDraft) -> Option<String> {
    d.author_name.clone().or_else(|| d.author.clone()).map(|a| a.chars().take(200).collect())
}

/// The merge request's change already says what the host says.
pub(crate) fn change_in_sync(code: &Code, side: &dyn Side, r: &RepoRow, d: &ChangeDraft) -> Result<bool> {
    let Some(id) = change_by_number(code, &r.id, d.number)? else { return Ok(false) };
    let c = code.change_or_404(&id)?;
    // Who opened it, once the host names them (a change from before roll kept it learns it).
    if side.opener(d).is_some_and(|o| o != c.github_author || (o.is_some() && c.origin.as_ref().and_then(|g| g.author.clone()) != shown_author(d))) {
        return Ok(false);
    }
    // Into another branch than roll has it (retargeted on the host).
    if d.state != MrState::Closed && c.base_branch.as_deref() != into_branch(&r.default_branch, d)? {
        return Ok(false);
    }
    Ok(match d.state {
        MrState::Merged => c.state == ChangeState::Landed,
        MrState::Closed => matches!(c.state, ChangeState::Closed | ChangeState::Landed),
        MrState::Open => {
            let head = code.store.resolve(&r.id, &c.head)?.and_then(|cs| code.store.git_of(&r.id, &cs).ok().flatten()).map(|(g, _)| g.hex());
            !matches!(c.state, ChangeState::Closed)
                && (c.state == ChangeState::Landed || head.as_deref().is_some_and(|h| same_commit(h, &d.head_sha)))
                && c.draft == d.draft
                && c.title == d.title.chars().take(300).collect::<String>()
                && c.body == d.body
        }
    })
}

/// `full` is the commit a host named as `sha`, which some hosts shorten (Bitbucket's 12
/// characters).
fn same_commit(full: &str, sha: &str) -> bool {
    full == sha || (sha.len() >= 7 && sha.len() < full.len() && full.starts_with(sha))
}

/// The issue's work item already says what the host says (or there's nothing to make: an issue
/// roll never had, closed): a look that finds it changes nothing and emits nothing.
pub(crate) fn issue_in_sync(code: &Code, r: &RepoRow, d: &WorkItemDraft) -> Result<bool> {
    let Some(w) = code.db.work_by_source(&r.id, &d.external_id)? else { return Ok(d.state != DraftState::Open) };
    let state = match d.state {
        DraftState::Open => matches!(w.state, WorkState::Open | WorkState::Claimed | WorkState::Review),
        DraftState::Completed => w.state == WorkState::Done,
        DraftState::NotPlanned => w.state == WorkState::Closed,
    };
    Ok(state
        && w.title == d.title.chars().take(300).collect::<String>()
        && w.body == d.body
        && w.labels == d.labels
        && w.outside == d.outside
        // An address that's no link is read as none (`db::work_row`): nothing to bring in.
        && d.url.as_deref().is_none_or(|u| !crate::model::web_link(u) || w.github_url.as_deref() == Some(u)))
}

/// The host's default branch is roll's head, or behind it (the mirror catches it up).
pub(crate) fn default_in_sync(code: &Code, r: &RepoRow, remote: &str) -> Result<bool> {
    let Some(oid) = oid_hex(remote) else { return Ok(false) };
    let (Some(remote), Some(head)) = (code.store.changeset_of_git(&r.id, &oid)?, code.head(r)?) else { return Ok(false) };
    Ok(code.store.is_ancestor(&r.id, &remote, &head)?)
}

// ── pushes ──

/// A push someone else than roll made on the host, brought into roll.
pub(crate) async fn apply_push(code: &Code, side: &dyn Side, r: &RepoRow, p: &PushDraft, is_default: bool) -> Result<()> {
    if is_default {
        side.observed(code, &r.id, p.after.clone());
        let Some(after) = &p.after else { return Ok(()) };
        return ingest_default(code, side, r, p.before.as_deref(), after).await;
    }
    if let Some(tag) = p.ref_name.strip_prefix("refs/tags/") {
        let name = format!("refs/tags/{tag}");
        return match &p.after {
            None => Ok(code.store.update_ref(&r.id, &name, Expect::Any, None).await?),
            Some(after) => {
                ensure_commits(code, side, r, std::slice::from_ref(after)).await?;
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
    // Deliveries come late, twice and out of order: a push moves roll's branch only from where the
    // push says it started (a compare-and-swap), or forward. An older push retried after a newer
    // one, or one that doesn't say where roll's branch is, leaves it for the reconcile, which
    // compares roll's branch with the host's head.
    let current = code.store.get_ref(&r.id, &name)?;
    let before = p.before.as_deref().and_then(oid_hex).and_then(|o| code.store.changeset_of_git(&r.id, &o).ok().flatten());
    let expect = |c: Option<ChangesetId>| c.map_or(Expect::Absent, Expect::Is);
    let Some(after) = &p.after else {
        let Some(c) = current else { return Ok(()) };
        if before.is_some_and(|b| b != c) || (before.is_none() && p.before.is_some()) {
            tracing::debug!(repo = %r.full_name(), branch, "a deletion of a branch that has moved since: left to the reconcile");
            return Ok(());
        }
        code.store.update_ref(&r.id, &name, Expect::Is(c), None).await?;
        if let Some(c) = code.db.change_by_branch(&r.id, branch)?
            && c.github_pr.is_none()
        {
            code.close_change(&c, None)?;
        }
        return Ok(());
    };
    let cs = changeset_for(code, side, r, after).await?;
    match current {
        Some(c) if c == cs => {}
        // roll's branch is past it already: an older push.
        Some(c) if code.store.is_ancestor(&r.id, &cs, &c)? => return Ok(()),
        Some(c) if before == Some(c) || code.store.is_ancestor(&r.id, &c, &cs)? => code.store.update_ref(&r.id, &name, expect(current), Some(cs)).await?,
        Some(_) => {
            tracing::debug!(repo = %r.full_name(), branch, "a push that doesn't start where roll's branch is: left to the reconcile");
            return Ok(());
        }
        None => code.store.update_ref(&r.id, &name, Expect::Absent, Some(cs)).await?,
    }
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
                "author": p.sender.clone().unwrap_or_else(|| side.kind().as_str().into()),
            });
            code.create_change(r, &Caller::Admin, &input, Some(branch)).await?;
        }
    }
    Ok(())
}

/// Someone pushed to the default branch on the host. It's landed history: a fast-forward when
/// roll has nothing newer; when both moved, roll merges the host's commits in (first parent stays
/// roll's mainline, so the host fast-forwards to the merge). Overlapping files pause the mirror.
async fn ingest_default(code: &Code, side: &dyn Side, r: &RepoRow, before: Option<&str>, after: &str) -> Result<()> {
    let host = side.kind().display();
    let remote = changeset_for(code, side, r, after).await?;
    for _ in 0..3 {
        let head = code.head(r)?;
        let Some(head) = head else {
            return land(code, side, r, remote).await;
        };
        // roll's own mirror push coming back.
        if head == remote {
            return Ok(());
        }
        if code.store.is_ancestor(&r.id, &head, &remote)? {
            return land(code, side, r, remote).await;
        }
        if code.store.is_ancestor(&r.id, &remote, &head)? {
            return Ok(());
        }
        // A read that fails ends this try, which comes again (the delivery's retry, the reconcile):
        // it never counts as "no common base", which would pause the mirror.
        let on_both = |sha: Option<&str>| -> Result<Option<ChangesetId>> {
            let Some(b) = sha.and_then(oid_hex).map(|o| code.store.changeset_of_git(&r.id, &o)).transpose()?.flatten() else { return Ok(None) };
            Ok((code.store.is_ancestor(&r.id, &b, &head)? && code.store.is_ancestor(&r.id, &b, &remote)?).then_some(b))
        };
        let known = match on_both(before)? {
            Some(b) => Some(b),
            None => on_both(side.remote_head().as_deref())?,
        };
        // The newest of the host's first parents that's on roll's mainline, within the commits it
        // got, unless what the push or the link names is newer. Theirs can be far too old (the
        // link's, when another branch is the default one since), and then everything after it
        // looks changed on both sides.
        let base = match (known, first_parent_on(code, &r.id, &remote, &head)?) {
            (Some(known), Some(parent)) if code.store.is_ancestor(&r.id, &known, &parent)? => Some(parent),
            (known, parent) => known.or(parent),
        };
        let Some(base) = base else {
            return side.pause(code, &r.id, format!("{host}'s history was rewritten; roll can't merge it automatically"));
        };
        let theirs = code.store.compare(&r.id, &base, &remote)?;
        let ours: HashSet<String> = code.store.compare(&r.id, &base, &head)?.into_iter().map(|f| f.path.as_str().to_string()).collect();
        let overlap: Vec<String> = theirs.iter().map(|f| f.path.as_str().to_string()).filter(|p| ours.contains(p)).collect();
        if !overlap.is_empty() {
            return side.pause(code, &r.id, format!("{} and roll both changed {}; merge on one side", sentence(side.kind()), overlap.join(", ")));
        }
        let mut edits = Vec::with_capacity(theirs.len());
        for f in &theirs {
            let edit = match (f.new_oid, f.new_mode) {
                (Some(_), Some(Mode::Gitlink)) => return side.pause(code, &r.id, format!("{} is a submodule; merge on one side", f.path.as_str())),
                (Some(oid), Some(mode)) => Edit::Blob { oid, mode },
                _ => Edit::Delete,
            };
            edits.push((f.path.clone(), edit));
        }
        let short = &after[..after.len().min(12)];
        let message = format!(
            "Merge {branch} from {host} ({short})\n\n{host_s}'s {branch} moved while roll was landing; roll merged it so both stay in sync.\n",
            branch = r.default_branch,
            host_s = sentence(side.kind()),
        );
        let merge = code
            .store
            .create_changeset(&r.id, NewChangeset { base: Some(head), other_parents: vec![remote], author: Signature::now("roll", "code@roll.sh"), committer: None, message, edits })
            .await?;
        match code.land(r, None, merge, None).await? {
            LandOutcome::Landed(_) => return Ok(()),
            // The head moved under us; look again.
            LandOutcome::Conflict(_) => continue,
        }
    }
    side.pause(code, &r.id, format!("roll's main kept moving while merging {host}'s; will retry on the next push"))
}

/// How far back [`first_parent_on`] walks the host's history.
const BASE_WALK: usize = 10_000;

/// The first of `remote`'s first-parent ancestors that's an ancestor of `head` (at most
/// [`BASE_WALK`] steps). A commit whose record isn't there is an error: nobody read the history to
/// its end.
fn first_parent_on(code: &Code, repo: &str, remote: &ChangesetId, head: &ChangesetId) -> Result<Option<ChangesetId>> {
    let mut at = *remote;
    for _ in 0..BASE_WALK {
        let meta = code.store.meta(repo, &at)?.ok_or_else(|| anyhow::anyhow!("a commit's record is missing from the history the host sent"))?;
        let Some(parent) = meta.cs.parents.first().copied() else { return Ok(None) };
        if code.store.is_ancestor(repo, &parent, head)? {
            return Ok(Some(parent));
        }
        at = parent;
    }
    Ok(None)
}

async fn land(code: &Code, side: &dyn Side, r: &RepoRow, cs: ChangesetId) -> Result<()> {
    match code.land(r, None, cs, None).await? {
        LandOutcome::Landed(_) => Ok(()),
        LandOutcome::Conflict(c) => side.pause(
            code,
            &r.id,
            format!("conflict ingesting {}'s push: {}", side.kind().display(), c.paths.iter().map(|p| p.path.as_str()).collect::<Vec<_>>().join(", ")),
        ),
    }
}

/// Compare the host's branch heads (`ls-refs`) with roll's: the pushes that bring roll level,
/// for the caller to apply through its push path ([`apply_push`] and what goes with it). The
/// default branch whenever the host has what roll doesn't (fast-forward, merge, or nothing when
/// roll is ahead); another branch whenever roll's isn't the host's head or past it, as a push
/// from where roll's branch is (so it applies however the host got there). Branches only roll
/// has stay.
pub(crate) async fn stale_refs(code: &Code, side: &dyn Side, r: &RepoRow) -> Result<Vec<PushDraft>> {
    stale_in(code, side, r, &host_refs(side).await?)
}

/// The host's refs now.
pub(crate) async fn host_refs(side: &dyn Side) -> Result<RefList> {
    let ep = in_time(side, side.endpoint()).await??;
    Ok(in_time(side, side.git().ls_refs(&ep.url, ep.creds.as_ref())).await??)
}

/// [`stale_refs`] among `refs`, which the host answered before.
pub(crate) fn stale_in(code: &Code, side: &dyn Side, r: &RepoRow, refs: &RefList) -> Result<Vec<PushDraft>> {
    let default_ref = code_store::full_ref(&r.default_branch);
    let mut out = Vec::new();
    for rf in refs.refs.iter().filter(|x| x.name.starts_with("refs/heads/")) {
        let is_default = rf.name == default_ref;
        let before = if is_default {
            if default_in_sync(code, r, &rf.oid.to_hex())? {
                side.observed(code, &r.id, Some(rf.oid.to_hex()));
                continue;
            }
            side.remote_head()
        } else {
            let current = code.store.get_ref(&r.id, &rf.name)?;
            let host = code.store.changeset_of_git(&r.id, &Oid(rf.oid.0))?;
            if let (Some(c), Some(h)) = (current, host)
                && (c == h || code.store.is_ancestor(&r.id, &h, &c)?)
            {
                continue;
            }
            current.map(|c| code.store.derive_git(&r.id, &c)).transpose()?.map(|(g, _)| g.hex())
        };
        out.push(PushDraft {
            ref_name: rf.name.clone(),
            before,
            after: Some(rf.oid.to_hex()),
            forced: !is_default,
            default_branch: is_default,
            commits: Vec::new(),
            sender: None,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A host whose merge requests' heads aren't kept on the repository (Bitbucket's), so a fork's
    /// comes from the fork's own clone URL.
    struct Forks(code_git::Client);

    #[async_trait::async_trait]
    impl Side for Forks {
        fn kind(&self) -> HostKind {
            HostKind::Bitbucket
        }
        fn git(&self) -> &code_git::Client {
            &self.0
        }
        async fn endpoint(&self) -> Result<Endpoint> {
            Ok(Endpoint { url: "https://bitbucket.org/acme/app.git".into(), creds: None })
        }
        fn remote_head(&self) -> Option<String> {
            None
        }
        fn observed(&self, _: &Code, _: &str, _: Option<String>) {}
        fn pause(&self, _: &Code, _: &str, _: String) -> Result<()> {
            Ok(())
        }
    }

    fn draft() -> ChangeDraft {
        ChangeDraft {
            number: 4,
            title: "fix".into(),
            body: String::new(),
            head_ref: "fix".into(),
            head_sha: "a".repeat(40),
            base_ref: "main".into(),
            base_sha: String::new(),
            state: MrState::Open,
            draft: false,
            url: None,
            author: None,
            author_name: None,
            fork: Some("eve/app".into()),
            outside: false,
            head_clone_url: Some("https://bitbucket.org/eve/app.git".into()),
            labels: vec![],
        }
    }

    /// Into the default branch there's no base branch to keep; another one is kept as the host
    /// names it; a draft that names none is refused, never taken for one into the default branch
    /// (which roll would offer to land).
    #[test]
    fn a_merge_request_that_names_no_base_branch_is_refused() {
        let mut d = draft();
        assert_eq!(into_branch("main", &d).unwrap(), None);
        d.base_ref = "release/2".into();
        assert_eq!(into_branch("main", &d).unwrap(), Some("release/2"));
        for none in ["", "  "] {
            d.base_ref = none.into();
            let e = into_branch("main", &d).unwrap_err().to_string();
            assert!(e.contains("names no base branch"), "{e}");
        }
        d.base_ref = "b".repeat(MAX_BRANCH + 1);
        assert!(into_branch("main", &d).is_err());
    }

    #[tokio::test]
    async fn a_forks_clone_url_is_a_tenants() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = crate::Config::local(dir.path().to_path_buf());
        // A locked daemon: only public addresses, over HTTPS.
        config.admin_token = Some("admin".into());
        let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(dir.path().join("objects"))).unwrap();
        let code = Code::open(config, objects).unwrap();
        let side = Forks(code_git::Client::new(code_git::Limits::default()));
        let mut d = draft();
        assert_eq!(side.change_endpoint(&code, &d).await.unwrap().url, "https://bitbucket.org/eve/app.git");
        for url in ["https://10.0.0.7/eve/app.git", "http://bitbucket.org/eve/app.git", "https://[::1]/eve/app.git"] {
            d.head_clone_url = Some(url.into());
            assert!(side.change_endpoint(&code, &d).await.is_err(), "{url}");
        }
    }
}
