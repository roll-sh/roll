//! Bitbucket Cloud, REST 2.0 (docs/code/hosts/bitbucket.md).
//!
//! One [`Client`] is one connection: a workspace and the credentials someone gave roll for it.
//! Atlassian removed Bitbucket Cloud's issue tracker on 2026-08-20 (its endpoints answer 410,
//! CHANGE-3071), so a connection has pull requests, commit statuses and webhooks, no issues.
//!
//! Two things Bitbucket does differently from the other hosts:
//!
//! - It keeps no ref for a pull request's head: git fetches the source branch, from the fork's
//!   clone URL for a fork ([`ChangeDraft::head_clone_url`]).
//! - Pull requests carry 12-character commit hashes. The client resolves the head's full hash
//!   against the base repository (forks share its objects); a webhook delivery can't, so a
//!   [`crate::Event::Change`] from [`parse`] has the short one ([`Client::change`] reads it whole).

mod api;
mod model;
mod webhook;

pub use webhook::{delivery_id, parse, parse_all, repository_id, sign, signature, verify, HOOK_EVENTS, PARSE_HEADERS};

use crate::draft::ChangeDraft;
use crate::error::ForgeError;
use crate::forge::{
    CommitState, CommitStatus, Features, Forge, GitCredentials, HookSpec, HostKind, NewChange, Page, PageRequest, Position, RemoteRepo, RepoPath, Secret,
    Side, Thread, Verdict,
};
use crate::Result;
use async_trait::async_trait;
use model::{Comment, Paged, PullRequest, Repository};
use reqwest::Method;
use serde::Deserialize;
use serde_json::json;
use roll_crypto::sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::Mutex;
use url::Url;

/// Bitbucket Cloud's API.
pub const API: &str = "https://api.bitbucket.org/2.0";

/// Bitbucket's largest page of pull requests (other lists take [`crate::MAX_PAGE`]).
const PULL_REQUEST_PAGE: usize = 50;
/// The most pages of hooks or branch restrictions read to find one: a repository has a handful.
const SCAN_PAGES: usize = 20;
/// Short hash → full hash, per repository. A mapping that never changes, so it's only bounded.
const HASH_CACHE: usize = 4096;

/// What roll authenticates to Bitbucket with. App passwords are gone (Atlassian disabled them
/// in 2026); these are what a person can create today.
#[derive(Clone, Debug)]
pub enum Credentials {
    /// A repository, project or workspace access token (`Authorization: Bearer`). It acts as a
    /// bot of its own, not as a person.
    AccessToken(Secret),
    /// A person's Atlassian API token with Bitbucket scopes: Basic with the Atlassian account's
    /// email, or Bearer when no email is given.
    ApiToken { email: Option<String>, token: Secret },
}

impl Credentials {
    fn token(&self) -> &Secret {
        match self {
            Credentials::AccessToken(t) | Credentials::ApiToken { token: t, .. } => t,
        }
    }

    /// The fixed username git sends with each kind of token over HTTPS.
    fn git_username(&self) -> &'static str {
        match self {
            Credentials::AccessToken(_) => "x-token-auth",
            Credentials::ApiToken { .. } => "x-bitbucket-api-token-auth",
        }
    }
}

pub struct Client {
    http: reqwest::Client,
    api: Url,
    workspace: String,
    credentials: Credentials,
    hashes: Mutex<HashMap<String, String>>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client").field("api", &self.api.as_str()).field("workspace", &self.workspace).finish_non_exhaustive()
    }
}

impl Client {
    /// A connection to Bitbucket Cloud. `http` is the caller's (public addresses only, no
    /// redirects); `workspace` is the slug whose repositories the picker lists.
    pub fn new(http: reqwest::Client, workspace: impl Into<String>, credentials: Credentials) -> Client {
        Client::with_api(http, API, workspace, credentials).expect("Bitbucket's API URL is valid")
    }

    /// The same, against another API base (a test's mock).
    pub fn with_api(http: reqwest::Client, api: &str, workspace: impl Into<String>, credentials: Credentials) -> Result<Client> {
        let bad = || ForgeError::Invalid(format!("not a Bitbucket API URL: {api}"));
        let mut api = Url::parse(api).map_err(|_| bad())?;
        if !matches!(api.scheme(), "https" | "http") || api.cannot_be_a_base() || !api.username().is_empty() || api.password().is_some() {
            return Err(bad());
        }
        api.set_query(None);
        api.set_fragment(None);
        let path = api.path().trim_end_matches('/').to_owned();
        api.set_path(&path);
        Ok(Client { http, api, workspace: workspace.into(), credentials, hashes: Mutex::new(HashMap::new()) })
    }

    /// One pull request, with its head's full hash: what a webhook's [`crate::Event::Change`]
    /// is read again with.
    pub async fn change(&self, repo: &RepoPath, number: u64) -> Result<ChangeDraft> {
        let pr: PullRequest = self.get(self.repo_url(repo, &["pullrequests", &number.to_string()])?).await?;
        self.resolved(repo, &pr).await
    }

    fn url(&self, segments: &[&str]) -> Url {
        let mut u = self.api.clone();
        u.path_segments_mut().expect("checked in with_api").pop_if_empty().extend(segments);
        u
    }

    /// `/repositories/{workspace}/{slug}/…`. A path that is only a `{uuid}` finds the repository
    /// by its id wherever it moved (`{}` stands for any workspace).
    fn repo_url(&self, repo: &RepoPath, rest: &[&str]) -> Result<Url> {
        let (workspace, slug) = split(repo)?;
        let mut segments = vec!["repositories", workspace, slug];
        segments.extend_from_slice(rest);
        Ok(self.url(&segments))
    }

    /// A cursor a caller hands back: a `next` link from an earlier page, on the API only.
    fn cursor(&self, cursor: &str) -> Result<Url> {
        Url::parse(cursor).ok().filter(|u| self.on_api(u)).ok_or_else(|| ForgeError::Invalid("not a Bitbucket page cursor".into()))
    }

    /// The repository's `workspace/slug`, read from the host when `repo` is a `{uuid}`.
    async fn full_name(&self, repo: &RepoPath) -> Result<String> {
        if split(repo)?.0 != "{}" {
            return Ok(repo.0.clone());
        }
        let r: Repository = self.get(self.repo_url(repo, &[])?).await?;
        Ok(r.full_name)
    }

    /// Whether this connection's person can push to `full_name`; `None` for access tokens, whose
    /// rights are their scopes, which Bitbucket doesn't report.
    async fn own_permission(&self, full_name: &str) -> Result<Option<bool>> {
        let Credentials::ApiToken { .. } = self.credentials else {
            return Ok(None);
        };
        let Some((workspace, _)) = full_name.split_once('/') else {
            return Ok(None);
        };
        let mut url = self.url(&["user", "workspaces", workspace, "permissions", "repositories"]);
        url.query_pairs_mut().append_pair("q", &format!("repository.full_name={}", bbql(full_name)));
        match self.get::<Paged<Permission>>(url).await {
            Ok(p) => Ok(Some(p.values.iter().any(Permission::writes))),
            // The token lacks the scope to say: unknown, not refused.
            Err(ForgeError::Refused { .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn resolved(&self, repo: &RepoPath, pr: &PullRequest) -> Result<ChangeDraft> {
        let mut draft = pr.draft();
        draft.head_sha = self.full_hash(repo, &draft.head_sha).await?;
        Ok(draft)
    }

    /// The full hash of `short` in `repo`. A commit that's gone (a declined fork's) keeps its
    /// short hash.
    async fn full_hash(&self, repo: &RepoPath, short: &str) -> Result<String> {
        if short.len() == 40 || short.is_empty() || !short.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(short.to_owned());
        }
        let key = format!("{}\n{short}", repo.0);
        if let Some(full) = self.hashes.lock().expect("hash cache").get(&key) {
            return Ok(full.clone());
        }
        let mut url = self.repo_url(repo, &["commit", short])?;
        url.query_pairs_mut().append_pair("fields", "hash");
        let full = match self.get::<model::Commit>(url).await {
            Ok(c) if c.hash.len() == 40 && c.hash.starts_with(short) => c.hash,
            Ok(_) => return Err(ForgeError::Invalid(format!("bitbucket resolved {short} to something else"))),
            Err(ForgeError::NotFound) => return Ok(short.to_owned()),
            Err(e) => return Err(e),
        };
        let mut cache = self.hashes.lock().expect("hash cache");
        if cache.len() >= HASH_CACHE {
            cache.clear();
        }
        cache.insert(key, full.clone());
        Ok(full)
    }

    /// Every row of a short list (hooks, branch restrictions), up to [`SCAN_PAGES`] pages.
    async fn scan<T: serde::de::DeserializeOwned>(&self, mut url: Url) -> Result<Vec<T>> {
        let mut out = Vec::new();
        for _ in 0..SCAN_PAGES {
            let (rows, next) = self.get::<Paged<T>>(url).await?.take();
            out.extend(rows);
            match self.follow(next) {
                Some(n) => url = Url::parse(&n).expect("follow parsed it"),
                None => return Ok(out),
            }
        }
        tracing::warn!(pages = SCAN_PAGES, "bitbucket list cut short");
        Ok(out)
    }

    /// An open pull request from `head` to `base` in the repository itself, if there is one.
    async fn open_between(&self, repo: &RepoPath, head: &str, base: &str) -> Result<Option<PullRequest>> {
        let mut url = self.repo_url(repo, &["pullrequests"])?;
        url.query_pairs_mut()
            .append_pair("state", "OPEN")
            .append_pair("q", &format!("source.branch.name={} AND destination.branch.name={}", bbql(head), bbql(base)));
        let found: Paged<PullRequest> = self.get(url).await?;
        Ok(found.take().0.into_iter().find(|pr| pr.draft().fork.is_none()))
    }

    /// Whether a push restriction on `branch` exists. `None` when the credentials can't read
    /// restrictions (they need repository admin).
    async fn push_restricted(&self, repo: &RepoPath, branch: &str) -> Result<Option<bool>> {
        let mut url = self.repo_url(repo, &["branch-restrictions"])?;
        url.query_pairs_mut().append_pair("kind", "push").append_pair("pagelen", &crate::MAX_PAGE.to_string());
        let rules: Vec<Restriction> = match self.scan(url).await {
            Ok(r) => r,
            Err(ForgeError::Refused { status: 403, .. }) => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut model: Option<BranchingModel> = None;
        for rule in rules.iter().filter(|r| r.kind == "push") {
            let hit = if rule.branch_match_kind == "branching_model" {
                if model.is_none() {
                    model = Some(self.get(self.repo_url(repo, &["effective-branching-model"])?).await?);
                }
                model.as_ref().is_some_and(|m| m.is(&rule.branch_type, branch))
            } else {
                glob(&rule.pattern, branch)
            };
            if hit {
                return Ok(Some(true));
            }
        }
        Ok(Some(false))
    }
}

#[async_trait]
impl Forge for Client {
    fn kind(&self) -> HostKind {
        HostKind::Bitbucket
    }

    fn features(&self) -> Features {
        Features { issues: false, changes: true, hooks: true, statuses: true, listing: true }
    }

    async fn repository(&self, repo: &RepoPath) -> Result<RemoteRepo> {
        let r: Repository = self.get(self.repo_url(repo, &[])?).await?;
        let can_push = self.own_permission(&r.full_name).await?;
        Ok(r.remote(can_push))
    }

    async fn repositories(&self, page: PageRequest) -> Result<Page<RemoteRepo>> {
        let url = match &page.cursor {
            Some(c) => self.cursor(c)?,
            None => {
                let mut url = self.url(&["repositories", &self.workspace]);
                let mut q = url.query_pairs_mut();
                q.append_pair("pagelen", &pagelen(page.limit, crate::MAX_PAGE).to_string()).append_pair("sort", "-updated_on");
                // A person sees every public repository in the workspace; only theirs are worth picking.
                if let Credentials::ApiToken { .. } = self.credentials {
                    q.append_pair("role", "member");
                }
                if let Some(s) = page.search.as_deref().filter(|s| !s.is_empty()) {
                    q.append_pair("q", &format!("name~{}", bbql(s)));
                }
                drop(q);
                url
            }
        };
        let (rows, next) = self.get::<Paged<Repository>>(url).await?.take();
        Ok(Page { items: rows.iter().map(|r| r.remote(None)).collect(), next: self.follow(next) })
    }

    async fn git_credentials(&self, _repo: &RepoPath) -> Result<Option<GitCredentials>> {
        Ok(Some(GitCredentials { username: self.credentials.git_username().into(), password: self.credentials.token().clone() }))
    }

    async fn change(&self, repo: &RepoPath, number: u64) -> Result<ChangeDraft> {
        Client::change(self, repo, number).await
    }

    async fn branch_protected(&self, repo: &RepoPath, branch: &str) -> Result<Option<bool>> {
        self.push_restricted(repo, branch).await
    }

    /// The account's `{uuid}`. An access token acts as a bot account of its own, which `/user`
    /// answers too.
    async fn whoami(&self) -> Result<crate::forge::Me> {
        let me: model::Account = self.get(self.url(&["user"])).await?;
        let name = me.id().filter(|id| !id.is_empty()).ok_or_else(|| ForgeError::Invalid("Bitbucket's /user has no uuid".into()))?;
        // The uuid is both: drafts name authors by it.
        Ok(crate::forge::Me { id: Some(name.clone()), name, product: None, bot: false })
    }

    /// `user` is a Bitbucket account's `{uuid}` (what drafts carry as `author`) or its Atlassian
    /// account id. Needs repository admin: Bitbucket only shows others' rights to admins.
    async fn can_push(&self, repo: &RepoPath, user: &str) -> Result<bool> {
        if user.is_empty() || !user.bytes().all(|b| b.is_ascii_alphanumeric() || b"{}-:".contains(&b)) {
            return Err(ForgeError::Invalid("not a Bitbucket account id".into()));
        }
        let full_name = self.full_name(repo).await?;
        let (workspace, slug) = full_name.split_once('/').ok_or_else(|| ForgeError::Invalid("bitbucket repository without a workspace".into()))?;
        let field = if user.starts_with('{') { "user.uuid" } else { "user.account_id" };
        let mut url = self.url(&["workspaces", workspace, "permissions", "repositories", slug]);
        url.query_pairs_mut().append_pair("q", &format!("{field}={}", bbql(user)));
        let found: Paged<Permission> = self.get(url).await?;
        Ok(found.values.iter().any(Permission::writes))
    }

    async fn ensure_hook(&self, repo: &RepoPath, hook: &HookSpec) -> Result<String> {
        let body = json!({
            "description": "roll",
            "url": hook.url,
            "active": true,
            "secret": hook.secret.expose(),
            "events": HOOK_EVENTS,
        });
        let hooks: Vec<Hook> = self.scan(self.repo_url(repo, &["hooks"])?).await?;
        let made: Hook = match hooks.iter().find(|h| h.url == hook.url) {
            Some(h) => self.send(Method::PUT, self.repo_url(repo, &["hooks", &h.uuid])?, &body).await?,
            None => self.send(Method::POST, self.repo_url(repo, &["hooks"])?, &body).await?,
        };
        if made.uuid.is_empty() {
            return Err(ForgeError::Invalid("bitbucket answered a hook without a uuid".into()));
        }
        Ok(made.uuid)
    }

    async fn remove_hook(&self, repo: &RepoPath, id: &str) -> Result<()> {
        match self.call(Method::DELETE, self.repo_url(repo, &["hooks", id])?, None).await {
            Ok(_) | Err(ForgeError::NotFound) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Open pull requests when there's no `since`; with one, every state updated since then.
    async fn changes(&self, repo: &RepoPath, since: Option<&str>, page: PageRequest) -> Result<Page<ChangeDraft>> {
        let url = match &page.cursor {
            Some(c) => self.cursor(c)?,
            None => {
                let mut url = self.repo_url(repo, &["pullrequests"])?;
                let mut q = url.query_pairs_mut();
                q.append_pair("pagelen", &pagelen(page.limit, PULL_REQUEST_PAGE).to_string()).append_pair("sort", "updated_on");
                match since {
                    None => {
                        q.append_pair("state", "OPEN");
                    }
                    Some(since) => {
                        let at = chrono::DateTime::parse_from_rfc3339(since).map_err(|_| ForgeError::Invalid(format!("not an RFC 3339 time: {since}")))?;
                        for state in ["OPEN", "MERGED", "DECLINED", "SUPERSEDED"] {
                            q.append_pair("state", state);
                        }
                        // Inclusive: a pull request updated in the same instant isn't lost.
                        q.append_pair("q", &format!("updated_on>={}", at.to_utc().format("%Y-%m-%dT%H:%M:%S%.6fZ")));
                    }
                }
                drop(q);
                url
            }
        };
        let (rows, next) = self.get::<Paged<PullRequest>>(url).await?.take();
        let mut items = Vec::with_capacity(rows.len());
        for pr in &rows {
            items.push(self.resolved(repo, pr).await?);
        }
        Ok(Page { items, next: self.follow(next) })
    }

    async fn comment(&self, repo: &RepoPath, on: Thread, body: &crate::body::Body) -> Result<String> {
        let Thread::Change(n) = on else {
            return Err(ForgeError::Unsupported { what: "issues", host: HostKind::Bitbucket });
        };
        let made: Comment = self.send(Method::POST, self.repo_url(repo, &["pullrequests", &n.to_string(), "comments"])?, &json!({ "content": { "raw": body.render(HostKind::Bitbucket) } })).await?;
        Ok(made.id.to_string())
    }

    async fn edit_comment(&self, repo: &RepoPath, on: Thread, id: &str, body: &crate::body::Body) -> Result<()> {
        let Thread::Change(n) = on else {
            return Err(ForgeError::Unsupported { what: "issues", host: HostKind::Bitbucket });
        };
        let url = self.repo_url(repo, &["pullrequests", &n.to_string(), "comments", id])?;
        self.call(Method::PUT, url, Some(&json!({ "content": { "raw": body.render(HostKind::Bitbucket) } }))).await?;
        Ok(())
    }

    /// An inline comment: `to` a line of the new file, or `from` one of the old. Its thread is the
    /// comment itself (replies name it as their parent).
    async fn start_thread(&self, repo: &RepoPath, number: u64, _head: &str, at: &Position, body: &crate::body::Body) -> Result<String> {
        let line = match at.side {
            Side::New => json!({ "path": at.path, "to": at.line }),
            Side::Old => json!({ "path": at.path, "from": at.line }),
        };
        let made: Comment = self.send(Method::POST, self.repo_url(repo, &["pullrequests", &number.to_string(), "comments"])?, &json!({ "content": { "raw": body.render(HostKind::Bitbucket) }, "inline": line })).await?;
        Ok(made.id.to_string())
    }

    async fn reply(&self, repo: &RepoPath, number: u64, thread: &str, body: &crate::body::Body) -> Result<String> {
        let parent: u64 = thread.parse().map_err(|_| ForgeError::Invalid(format!("{thread:?} isn't a Bitbucket comment id")))?;
        let made: Comment = self.send(Method::POST, self.repo_url(repo, &["pullrequests", &number.to_string(), "comments"])?, &json!({ "content": { "raw": body.render(HostKind::Bitbucket) }, "parent": { "id": parent } })).await?;
        Ok(made.id.to_string())
    }

    /// Resolving is per comment: the thread's first.
    async fn resolve_thread(&self, repo: &RepoPath, number: u64, thread: &str, resolved: bool) -> Result<()> {
        let id: u64 = thread.parse().map_err(|_| ForgeError::Invalid(format!("{thread:?} isn't a Bitbucket comment id")))?;
        let url = self.repo_url(repo, &["pullrequests", &number.to_string(), "comments", &id.to_string(), "resolve"])?;
        match self.call(if resolved { Method::POST } else { Method::DELETE }, url, None).await {
            Ok(_) => Ok(()),
            // Already as asked: Bitbucket refuses resolving a resolved comment (409) and
            // reopening an open one (404).
            Err(ForgeError::Refused { status: 409, .. }) if resolved => Ok(()),
            Err(ForgeError::NotFound) if !resolved => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// An approval or a request for changes, each one per person; `Comment` takes back both.
    /// Each participant's verdict now, from the pull request itself (`participants`: one approval
    /// and one request for changes per person, the whole list in the one answer). It names no
    /// head: the caller knows it from the verdict's event. More verdicts than roll reads is
    /// [`ForgeError::TooMany`], never the first of them: the caller takes a read for the whole
    /// list, and dismisses what it doesn't name.
    async fn reviews(&self, repo: &RepoPath, number: u64) -> Result<Vec<crate::event::ReviewDraft>> {
        let pr: PullRequest = self.get(self.repo_url(repo, &["pullrequests", &number.to_string()])?).await?;
        let verdicts: Vec<crate::event::ReviewDraft> = pr
            .participants
            .iter()
            .filter_map(|p| {
                let who = p.user.as_ref().and_then(model::Account::id)?;
                let verdict = match p.state.as_deref() {
                    Some("changes_requested") => Verdict::RequestChanges,
                    _ if p.approved || p.state.as_deref() == Some("approved") => Verdict::Approve,
                    _ => return None,
                };
                Some(crate::event::ReviewDraft {
                    change: number,
                    id: format!("verdict:{who}"),
                    author: Some(who),
                    author_id: None,
                    verdict,
                    body: String::new(),
                    outside: true,
                    head: None,
                    url: pr.links.html(),
                })
            })
            .take(crate::MAX_PAGE + 1)
            .collect();
        if verdicts.len() > crate::MAX_PAGE {
            return Err(ForgeError::TooMany(format!("more than {} people's verdicts", crate::MAX_PAGE)));
        }
        Ok(verdicts)
    }

    async fn set_verdict(&self, repo: &RepoPath, number: u64, _head: &str, verdict: Verdict, _body: &crate::body::Body, _given: &[String]) -> Result<crate::forge::Placed> {
        let n = number.to_string();
        let url = |what: &str| self.repo_url(repo, &["pullrequests", &n, what]);
        let gone = |r: Result<bytes::Bytes>| match r {
            Ok(_) | Err(ForgeError::NotFound) => Ok(()),
            Err(e) => Err(e),
        };
        match verdict {
            Verdict::Approve => {
                gone(self.call(Method::DELETE, url("request-changes")?, None).await)?;
                self.call(Method::POST, url("approve")?, None).await?;
            }
            Verdict::RequestChanges => {
                gone(self.call(Method::DELETE, url("approve")?, None).await)?;
                self.call(Method::POST, url("request-changes")?, None).await?;
            }
            Verdict::Comment => {
                gone(self.call(Method::DELETE, url("approve")?, None).await)?;
                gone(self.call(Method::DELETE, url("request-changes")?, None).await)?;
            }
        }
        Ok(crate::forge::Placed::default())
    }

    /// Bitbucket calls closing without merging "declining".
    async fn close_change(&self, repo: &RepoPath, number: u64) -> Result<()> {
        let n = number.to_string();
        match self.call(Method::POST, self.repo_url(repo, &["pullrequests", &n, "decline"])?, None).await {
            Ok(_) => Ok(()),
            // Already declined or merged: Bitbucket refuses, and that's done.
            Err(refused @ ForgeError::Refused { .. }) => {
                let pr: PullRequest = self.get(self.repo_url(repo, &["pullrequests", &n])?).await?;
                if pr.state == "OPEN" { Err(refused) } else { Ok(()) }
            }
            Err(e) => Err(e),
        }
    }

    /// The open pull request from `head` to `base` when there already is one, so a retry doesn't
    /// open a second.
    async fn open_change(&self, repo: &RepoPath, new: &NewChange) -> Result<ChangeDraft> {
        if let Some(pr) = self.open_between(repo, &new.head, &new.base).await? {
            return self.resolved(repo, &pr).await;
        }
        let body = json!({
            "title": new.title,
            "description": new.body.render(HostKind::Bitbucket),
            "source": { "branch": { "name": new.head } },
            "destination": { "branch": { "name": new.base } },
            "draft": new.draft,
        });
        let pr: PullRequest = self.send(Method::POST, self.repo_url(repo, &["pullrequests"])?, &body).await?;
        self.resolved(repo, &pr).await
    }

    /// A build status keyed by the check's context, so a later state replaces it.
    async fn set_status(&self, repo: &RepoPath, sha: &str, status: &CommitStatus) -> Result<()> {
        let state = match status.state {
            CommitState::Pending => "INPROGRESS",
            CommitState::Success => "SUCCESSFUL",
            // STOPPED reads as cancelled; an error has to block a merge that requires passing builds.
            CommitState::Failure | CommitState::Error => "FAILED",
        };
        let mut body = json!({
            "key": status_key(&status.context),
            "name": status.context,
            "state": state,
            "description": status.description,
        });
        if let Some(url) = &status.target_url {
            body["url"] = json!(url);
        }
        self.call(Method::POST, self.repo_url(repo, &["commit", sha, "statuses", "build"])?, Some(&body)).await?;
        Ok(())
    }
}

/// `workspace/slug`, or a bare `{uuid}` under any workspace.
fn split(repo: &RepoPath) -> Result<(&str, &str)> {
    let p = repo.as_str();
    if p.starts_with('{') && p.ends_with('}') && !p.contains('/') {
        return Ok(("{}", p));
    }
    match p.split_once('/') {
        Some((w, s)) if !w.is_empty() && !s.is_empty() && !s.contains('/') => Ok((w, s)),
        _ => Err(ForgeError::Invalid(format!("not a Bitbucket repository path: {p}"))),
    }
}

fn pagelen(limit: usize, max: usize) -> usize {
    if limit == 0 { max } else { limit.min(max) }
}

/// A string in Bitbucket's query language.
fn bbql(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// A build status key is at most 40 characters: a longer context keeps its start and a hash of
/// the whole, so two long contexts never share a key.
fn status_key(context: &str) -> String {
    if context.chars().count() <= 40 {
        return context.to_owned();
    }
    let head: String = context.chars().take(31).collect();
    format!("{head}-{}", &hex::encode(Sha256::digest(context.as_bytes()))[..8])
}

/// A branch restriction pattern: `*` matches any run of characters, `/` included.
fn glob(pattern: &str, name: &str) -> bool {
    let (p, n) = (pattern.as_bytes(), name.as_bytes());
    let (mut i, mut j) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while j < n.len() {
        if i < p.len() && p[i] == b'*' {
            star = Some((i, j));
            i += 1;
        } else if i < p.len() && p[i] == n[j] {
            i += 1;
            j += 1;
        } else if let Some((si, sj)) = star {
            i = si + 1;
            j = sj + 1;
            star = Some((si, sj + 1));
        } else {
            return false;
        }
    }
    p[i..].iter().all(|&b| b == b'*')
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Permission {
    permission: String,
}

impl Permission {
    fn writes(&self) -> bool {
        matches!(self.permission.as_str(), "write" | "admin")
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Hook {
    uuid: String,
    url: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Restriction {
    kind: String,
    branch_match_kind: String,
    branch_type: String,
    pattern: String,
}

/// The branch types a repository's branching model names (`feature/`, the production branch…).
#[derive(Default, Deserialize)]
#[serde(default)]
struct BranchingModel {
    branch_types: Vec<BranchType>,
    development: Option<model::Named>,
    production: Option<model::Named>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct BranchType {
    kind: String,
    prefix: String,
}

impl BranchingModel {
    fn is(&self, kind: &str, branch: &str) -> bool {
        let named = |b: &Option<model::Named>| b.as_ref().is_some_and(|b| !b.name.is_empty() && b.name == branch);
        match kind {
            "development" => named(&self.development),
            "production" => named(&self.production),
            _ => self.branch_types.iter().any(|t| t.kind == kind && !t.prefix.is_empty() && branch.starts_with(&t.prefix)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restriction_patterns_match_like_bitbucket() {
        assert!(glob("main", "main"));
        assert!(!glob("main", "mainline"));
        assert!(glob("release/*", "release/1.2"));
        assert!(glob("release/*", "release/1/hotfix"));
        assert!(glob("*", "anything"));
        assert!(glob("*-stable", "v2-stable"));
        assert!(!glob("release/*", "feature/x"));
    }

    #[test]
    fn long_contexts_get_distinct_keys_of_forty() {
        let a = status_key(&"roll/test/".repeat(6));
        let b = status_key(&format!("{}x", "roll/test/".repeat(6)));
        assert_eq!(a.chars().count(), 40);
        assert_ne!(a, b);
        assert_eq!(status_key("roll/test"), "roll/test");
    }
}
