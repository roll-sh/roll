//! Bitbucket Data Center (formerly Bitbucket Server), REST `latest` (docs/code/hosts/bitbucket-dc.md),
//! written against the 8.19 and 9.4 OpenAPI documents Atlassian publishes.
//!
//! One [`Client`] is one connection: a server (its base URL, which may carry a context path such
//! as `https://host/bitbucket`) and an HTTP access token, a person's or a project's or a
//! repository's, always sent as `Authorization: Bearer`. A repository is `KEY/slug` (a personal
//! one's key is `~USER`), or its numeric id.
//!
//! What Data Center does differently from the other hosts:
//!
//! - No issues: they live in Jira.
//! - A pull request's head is kept on the target repository at `refs/pull-requests/<id>/from`
//!   ([`crate::HostKind::change_head_ref`]), so a fork's is fetched without the fork's address.
//! - No REST call names the account a token acts as. Every answer to a signed-in request carries
//!   it in `X-AUSERID` and `X-AUSERNAME` (what Atlassian's own front end reads); [`Client::whoami`]
//!   reads those, then finds the account's slug among users.
//! - No REST call finds a repository by its id: [`Client::repository`] given one looks through
//!   the repositories the token reads, up to [`ID_PAGES`] pages, and says it's gone only when one
//!   page the server called the last didn't have it.
//! - Lists page by offset, so a row can move between pages while someone changes the list: a
//!   "no" that decides something (who can push, a protected branch, roll's hook) comes only from
//!   one page the server called the last; anything else is unknown ([`ForgeError::TooMany`]).
//! - Writes to a comment or a pull request carry the `version` they change; a stale one is
//!   refused (409) and read again once.

mod http;
mod model;
mod webhook;

pub use webhook::{delivery_id, parse_all, repository_id, sign, signature, verify, HOOK_EVENTS, PARSE_HEADERS};

use crate::draft::ChangeDraft;
use crate::error::ForgeError;
use crate::event::ReviewDraft;
use crate::forge::{
    CommitState, CommitStatus, Features, Forge, GitCredentials, HookSpec, HostKind, Me, NewChange, Page, PageRequest, Position, RemoteRepo, RepoPath, Secret,
    Side, Thread, Verdict,
};
use crate::Result;
use async_trait::async_trait;
use http::Read;
use model::{Comment, PullRequest, Repository, User};
use reqwest::Method;
use serde::Deserialize;
use serde_json::json;
use roll_crypto::sha2::{Digest, Sha256};
use std::sync::Mutex;
use url::Url;

/// Pages of 100 read to find a repository by its id, or roll's account among users.
const ID_PAGES: usize = 20;
/// Pages read of a short list: hooks, branch restrictions, one person's permission.
const SCAN_PAGES: usize = 10;
/// The username git sends with a project's or a repository's token (Atlassian, "HTTP access
/// tokens"): a person's token goes with their own username.
const TOKEN_USER: &str = "x-token-auth";

pub struct Client {
    http: reqwest::Client,
    base: Url,
    token: Secret,
    /// The person's username, given with a personal token for git.
    username: Option<String>,
    /// roll's account as the server named it once: (who, its slug).
    me: Mutex<Option<(Me, Option<String>)>>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client").field("base", &self.base.as_str()).finish_non_exhaustive()
    }
}

/// Where a repository is: its project and slug, or only its id.
enum At<'a> {
    Path(&'a str, &'a str),
    Id(u64),
}

impl Client {
    /// A connection to the server at `base` (its web address, context path included). `http` is
    /// the caller's (public addresses only, no redirects).
    pub fn new(http: reqwest::Client, base: &str, token: Secret, username: Option<String>) -> Result<Client> {
        let mut base = crate::base_url(base)?;
        let path = base.path().trim_end_matches('/').to_owned();
        base.set_path(&path);
        Ok(Client { http, base, token, username: username.filter(|u| !u.trim().is_empty()), me: Mutex::new(None) })
    }

    fn at(repo: &RepoPath) -> Result<At<'_>> {
        let p = repo.as_str();
        if let Ok(id) = p.parse::<u64>() {
            return Ok(At::Id(id));
        }
        match p.split_once('/') {
            Some((key, slug)) if !key.is_empty() && !slug.is_empty() && !slug.contains('/') => Ok(At::Path(key, slug)),
            _ => Err(ForgeError::Invalid(format!("not a Bitbucket Data Center repository (PROJECT/slug): {p}"))),
        }
    }

    /// `KEY` and `slug` of `repo`, found by id where it's one.
    async fn locate(&self, repo: &RepoPath) -> Result<(String, String)> {
        match Client::at(repo)? {
            At::Path(key, slug) => Ok((key.to_owned(), slug.to_owned())),
            At::Id(id) => {
                // Archived ones too: the list holds only active ones unless asked (8.0 on), and an
                // archived repository is archived, not gone.
                let (all, read) = self.scan::<Repository>(self.rest("api", &["repos"], &[("archived", "ALL".into())]), ID_PAGES).await?;
                match all.into_iter().find(|r| r.id == Some(id)) {
                    Some(r) => Ok((r.project.key, r.slug)),
                    // Gone only by one page the server said was the last: across pages, a repository
                    // can move from one not yet read to one already read while others change.
                    None if read == Read::Atomic => Err(ForgeError::NotFound),
                    None => Err(ForgeError::Unsupported { what: "proving a repository gone among more than 100 repositories", host: HostKind::BitbucketDc }),
                }
            }
        }
    }

    /// `…/rest/<module>/latest/projects/{key}/repos/{slug}/<rest…>`.
    fn repo_url(&self, module: &str, at: &(String, String), rest: &[&str], query: &[(&str, String)]) -> Url {
        let mut segments = vec!["projects", at.0.as_str(), "repos", at.1.as_str()];
        segments.extend_from_slice(rest);
        self.rest(module, &segments, query)
    }

    fn pr_url(&self, at: &(String, String), number: u64, rest: &[&str]) -> Url {
        let n = number.to_string();
        let mut segments = vec!["pull-requests", n.as_str()];
        segments.extend_from_slice(rest);
        self.repo_url("api", at, &segments, &[])
    }

    async fn pull_request(&self, at: &(String, String), number: u64) -> Result<PullRequest> {
        self.get(self.pr_url(at, number, &[])).await
    }

    /// Whether the token can push to `r`: it's among the project's repositories it writes to.
    /// `None` where the server won't say.
    async fn own_permission(&self, r: &Repository) -> Result<Option<bool>> {
        let mut query = vec![("projectkey", r.project.key.clone()), ("permission", "REPO_WRITE".to_string()), ("archived", "ALL".to_string())];
        if !r.name.is_empty() {
            query.push(("name", r.name.clone()));
        }
        let url = self.rest("api", &["repos"], &query);
        match self.scan::<Repository>(url, SCAN_PAGES).await {
            Ok((rows, _)) if rows.iter().any(|x| x.id.is_some() && x.id == r.id) => Ok(Some(true)),
            Ok((_, Read::Atomic)) => Ok(Some(false)),
            Ok(_) | Err(ForgeError::Refused { .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// The repository's configured default branch, where its record didn't say.
    async fn configured_default(&self, at: &(String, String)) -> Result<Option<String>> {
        #[derive(Deserialize)]
        struct MinimalRef {
            #[serde(default)]
            id: String,
        }
        match self.get::<MinimalRef>(self.repo_url("api", at, &["default-branch"], &[])).await {
            Ok(r) => Ok(Some(model::branch_name(&r.id)).filter(|b| !b.is_empty())),
            Err(ForgeError::NotFound) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// roll's account and its slug, read once per client.
    async fn me(&self) -> Result<(Me, Option<String>)> {
        if let Some(known) = self.me.lock().expect("me").clone() {
            return Ok(known);
        }
        let answer = self.send(Method::GET, self.rest("api", &["application-properties"], &[]), None).await?;
        let header = |n: &str| answer.headers.get(n).and_then(|v| v.to_str().ok()).map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned);
        let (Some(id), Some(name)) = (header("X-AUSERID"), header("X-AUSERNAME")) else {
            return Err(ForgeError::Unsupported { what: "naming the token's account (no X-AUSERID)", host: HostKind::BitbucketDc });
        };
        let id: u64 = id.parse().map_err(|_| ForgeError::Invalid("X-AUSERID isn't a number".into()))?;
        // The login, percent-encoded in the header.
        let name = url::form_urlencoded::parse(format!("n={}", name.replace('+', "%2B")).as_bytes()).next().map(|(_, v)| v.into_owned()).unwrap_or(name);
        let (users, read) = self.scan::<User>(self.rest("api", &["users"], &[("filter", name.clone())]), SCAN_PAGES).await?;
        let found = users.into_iter().find(|u| u.id == Some(id));
        if found.is_none() && read != Read::Atomic {
            return Err(ForgeError::TooMany(format!("more users match {name:?} than roll reads to find its own account")));
        }
        let me = Me { name: found.as_ref().and_then(User::login).unwrap_or(name), id: Some(id.to_string()), product: None, bot: false };
        let known = (me, found.map(|u| u.slug).filter(|s| !s.is_empty()));
        *self.me.lock().expect("me") = Some(known.clone());
        Ok(known)
    }

    /// The open pull request from `head` to `base` in the repository itself, if there is one.
    async fn open_between(&self, at: &(String, String), head: &str, base: &str) -> Result<Option<PullRequest>> {
        let url = self.repo_url(
            "api",
            at,
            &["pull-requests"],
            &[("at", format!("refs/heads/{head}")), ("direction", "OUTGOING".into()), ("state", "OPEN".into())],
        );
        let (rows, _) = self.scan::<PullRequest>(url, 2).await?;
        Ok(rows.into_iter().find(|pr| pr.to_ref.id == format!("refs/heads/{base}") && pr.draft().fork.is_none()))
    }

    /// `PUT` `body` (plus the current `version`) on a record read at `url`, once more if it moved
    /// in between (409).
    async fn put_versioned(&self, url: Url, body: serde_json::Value) -> Result<()> {
        #[derive(Deserialize)]
        struct Versioned {
            #[serde(default)]
            version: i64,
        }
        for attempt in 0..2 {
            let now: Versioned = self.get(url.clone()).await?;
            let mut b = body.clone();
            b["version"] = json!(now.version);
            match self.send(Method::PUT, url.clone(), Some(&b)).await {
                Ok(_) => return Ok(()),
                Err(ForgeError::Refused { status: 409, .. }) if attempt == 0 => continue,
                Err(e) => return Err(e),
            }
        }
        unreachable!("the loop returns")
    }

    /// Whether `branch` matches a restriction of the kinds that stop someone pushing to it. `None`
    /// when the credentials can't read restrictions (they need repository admin), or one rides on
    /// the branching model, which no REST call reads.
    async fn push_restricted(&self, at: &(String, String), branch: &str) -> Result<Option<bool>> {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Restriction {
            #[serde(rename = "type")]
            kind: String,
            matcher: Matcher,
        }
        #[derive(Default, Deserialize)]
        #[serde(default, rename_all = "camelCase")]
        struct Matcher {
            id: String,
            display_id: String,
            #[serde(rename = "type")]
            kind: MatcherType,
        }
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct MatcherType {
            id: String,
        }
        let (rules, read): (Vec<Restriction>, Read) = match self.scan(self.repo_url("branch-permissions", at, &["restrictions"], &[]), SCAN_PAGES).await {
            Ok(r) => r,
            Err(ForgeError::Refused { status: 401 | 403, .. }) => return Ok(None),
            Err(e) => return Err(e),
        };
        let full = format!("refs/heads/{branch}");
        let mut unknown = false;
        // `read-only` stops pushes from everyone but its exceptions; `pull-request-only` stops
        // pushes without a pull request. `no-deletes` and `fast-forward-only` let anyone push.
        for rule in rules.iter().filter(|r| matches!(r.kind.as_str(), "read-only" | "pull-request-only")) {
            let hit = match rule.matcher.kind.id.as_str() {
                "ANY_REF" => true,
                "BRANCH" => rule.matcher.id == full || (!rule.matcher.id.starts_with("refs/") && rule.matcher.display_id == branch),
                "PATTERN" => ant_suffix(&rule.matcher.id, &full),
                _ => {
                    unknown = true;
                    false
                }
            };
            if hit {
                return Ok(Some(true));
            }
        }
        // Only one whole page says no restriction matches.
        Ok(if unknown || read != Read::Atomic { None } else { Some(false) })
    }
}

#[async_trait]
impl Forge for Client {
    fn kind(&self) -> HostKind {
        HostKind::BitbucketDc
    }

    fn features(&self) -> Features {
        crate::connect::features(HostKind::BitbucketDc)
    }

    async fn repository(&self, repo: &RepoPath) -> Result<RemoteRepo> {
        let at = self.locate(repo).await?;
        let r: Repository = self.get(self.repo_url("api", &at, &[], &[])).await?;
        let mut remote = r.remote(&self.base, self.own_permission(&r).await?);
        if remote.default_branch.is_none() {
            remote.default_branch = self.configured_default(&at).await?;
        }
        Ok(remote)
    }

    /// The repositories the token reads (`REPO_READ`: not every public one), by name.
    async fn repositories(&self, page: PageRequest) -> Result<Page<RemoteRepo>> {
        let start = cursor(page.cursor.as_deref())?;
        let mut query = vec![("permission", "REPO_READ".to_string())];
        if let Some(s) = page.search.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            query.push(("name", s.to_owned()));
        }
        let (rows, after) = self.page::<Repository>(self.rest("api", &["repos"], &query), start, page.limit).await?;
        Ok(Page { items: rows.iter().map(|r| r.remote(&self.base, None)).collect(), next: after.next().map(|n| n.to_string()) })
    }

    /// A person's token goes with their username (given, else the one the server names); a
    /// project's or a repository's with `x-token-auth`.
    async fn git_credentials(&self, _repo: &RepoPath) -> Result<Option<GitCredentials>> {
        let username = match &self.username {
            Some(u) => u.clone(),
            None => match self.me().await {
                // A project's or a repository's token acts as `access-token-user/<scope>/<id>`.
                Ok((me, _)) if !me.name.contains('/') => me.name,
                Ok(_) | Err(ForgeError::Unsupported { .. }) => TOKEN_USER.into(),
                Err(e) => return Err(e),
            },
        };
        Ok(Some(GitCredentials { username, password: self.token.clone() }))
    }

    async fn branch_protected(&self, repo: &RepoPath, branch: &str) -> Result<Option<bool>> {
        let at = self.locate(repo).await?;
        self.push_restricted(&at, branch).await
    }

    /// `user` is a login (what drafts carry as `author`). The server answers which users hold
    /// `REPO_WRITE` on the repository however they got it (their own grant, a group's, the
    /// project's, a global one): the user list's permission filter.
    async fn can_push(&self, repo: &RepoPath, user: &str) -> Result<bool> {
        let user = user.trim();
        if user.is_empty() || user.len() > 255 || user.chars().any(char::is_control) {
            return Err(ForgeError::Invalid("not a Bitbucket Data Center login".into()));
        }
        let at = self.locate(repo).await?;
        let url = self.rest(
            "api",
            &["users"],
            &[
                ("filter", user.to_owned()),
                ("permission.1", "REPO_WRITE".into()),
                ("permission.1.projectKey", at.0.clone()),
                ("permission.1.repositorySlug", at.1.clone()),
            ],
        );
        let (rows, read) = self.scan::<User>(url, SCAN_PAGES).await?;
        if rows.iter().any(|u| u.name.eq_ignore_ascii_case(user) && u.active != Some(false)) {
            return Ok(true);
        }
        // "No" only from one whole page: anything else says nothing (the caller counts them outside).
        if read != Read::Atomic {
            return Err(ForgeError::TooMany(format!("more users with write access match {user:?} than roll reads")));
        }
        Ok(false)
    }

    async fn whoami(&self) -> Result<Me> {
        Ok(self.me().await?.0)
    }

    async fn ensure_hook(&self, repo: &RepoPath, hook: &HookSpec) -> Result<String> {
        #[derive(Default, Deserialize)]
        #[serde(default)]
        struct Hook {
            id: Option<u64>,
            url: String,
        }
        let at = self.locate(repo).await?;
        let body = json!({
            "name": "roll",
            "url": hook.url,
            "active": true,
            "events": HOOK_EVENTS,
            "configuration": { "secret": hook.secret.expose() },
        });
        let (hooks, read) = self.scan::<Hook>(self.repo_url("api", &at, &["webhooks"], &[]), SCAN_PAGES).await?;
        if read != Read::Atomic && !hooks.iter().any(|h| h.url == hook.url) {
            // roll's may be past what was read: making another would leave two.
            return Err(ForgeError::TooMany("the repository has more webhooks than roll reads".into()));
        }
        let made: Hook = match hooks.iter().find(|h| h.url == hook.url).and_then(|h| h.id) {
            Some(id) => self.send(Method::PUT, self.repo_url("api", &at, &["webhooks", &id.to_string()], &[]), Some(&body)).await?.json()?,
            None => self.send(Method::POST, self.repo_url("api", &at, &["webhooks"], &[]), Some(&body)).await?.json()?,
        };
        made.id.map(|i| i.to_string()).ok_or_else(|| ForgeError::Invalid("Bitbucket Data Center answered a webhook without an id".into()))
    }

    async fn remove_hook(&self, repo: &RepoPath, id: &str) -> Result<()> {
        let id: u64 = id.parse().map_err(|_| ForgeError::Invalid(format!("{id:?} isn't a Bitbucket Data Center webhook id")))?;
        let at = self.locate(repo).await?;
        match self.send(Method::DELETE, self.repo_url("api", &at, &["webhooks", &id.to_string()], &[]), None).await {
            Ok(_) | Err(ForgeError::NotFound) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Open pull requests when there's no `since`; with one, every state, newest first, those
    /// updated since `since`. The reference doesn't say whether `NEWEST` means last updated or
    /// created, so the walk stops at a row older than `since` only while every row so far (this
    /// page's, and the last of the page before, which the cursor carries) came in update order;
    /// otherwise it reads on to the caller's bound. The cursor is `<start>`, or with `since`
    /// `<start>@<the last row's updatedDate>` or `<start>@unordered`.
    async fn changes(&self, repo: &RepoPath, since: Option<&str>, page: PageRequest) -> Result<Page<ChangeDraft>> {
        let at = self.locate(repo).await?;
        let bad = || ForgeError::Invalid("not a Bitbucket Data Center page cursor".into());
        // Where the page starts, the last row's updatedDate, and whether every row so far came in
        // update order, newest first.
        let (start, mut last, mut ordered) = match page.cursor.as_deref().map(|c| c.split_once('@')) {
            Some(Some((start, "unordered"))) => (cursor(Some(start))?, None, false),
            Some(Some((start, at))) => (cursor(Some(start))?, Some(at.parse::<i64>().map_err(|_| bad())?), true),
            _ => (cursor(page.cursor.as_deref())?, None, true),
        };
        let since = since
            .map(|s| chrono::DateTime::parse_from_rfc3339(s).map(|t| t.timestamp_millis()).map_err(|_| ForgeError::Invalid(format!("not an RFC 3339 time: {s}"))))
            .transpose()?;
        let state = if since.is_some() { "ALL" } else { "OPEN" };
        let url = self.repo_url("api", &at, &["pull-requests"], &[("state", state.into()), ("order", "NEWEST".into())]);
        let (rows, after) = self.page::<PullRequest>(url, start, page.limit).await?;
        let mut next = after.next();
        // The whole page first: is it, with the row before it, in update order?
        for u in rows.iter().filter_map(|pr| pr.updated_date) {
            if last.is_some_and(|before| u > before) {
                ordered = false;
            }
            last = Some(u);
        }
        let older = |pr: &PullRequest| matches!((since, pr.updated_date), (Some(s), Some(u)) if u < s);
        // Older than the look, and so is everything after it: only when the order held.
        if ordered && rows.iter().any(older) {
            next = None;
        }
        let items: Vec<ChangeDraft> = rows.iter().filter(|pr| !older(pr)).map(PullRequest::draft).collect();
        let next = next.map(|n| match (since, last) {
            // Out of order once, it stays so: no stopping early from here on.
            (Some(_), _) if !ordered => format!("{n}@unordered"),
            (Some(_), Some(at)) => format!("{n}@{at}"),
            _ => n.to_string(),
        });
        Ok(Page { items, next })
    }

    async fn change(&self, repo: &RepoPath, number: u64) -> Result<ChangeDraft> {
        let at = self.locate(repo).await?;
        Ok(self.pull_request(&at, number).await?.draft())
    }

    async fn comment(&self, repo: &RepoPath, on: Thread, body: &crate::body::Body) -> Result<String> {
        let Thread::Change(n) = on else {
            return Err(ForgeError::Unsupported { what: "issues", host: HostKind::BitbucketDc });
        };
        let at = self.locate(repo).await?;
        let made: Comment = self.send(Method::POST, self.pr_url(&at, n, &["comments"]), Some(&json!({ "text": body.render(HostKind::BitbucketDc) }))).await?.json()?;
        Ok(made.id.to_string())
    }

    async fn edit_comment(&self, repo: &RepoPath, on: Thread, id: &str, body: &crate::body::Body) -> Result<()> {
        let Thread::Change(n) = on else {
            return Err(ForgeError::Unsupported { what: "issues", host: HostKind::BitbucketDc });
        };
        let id = comment_id(id)?;
        let at = self.locate(repo).await?;
        self.put_versioned(self.pr_url(&at, n, &["comments", &id.to_string()]), json!({ "text": body.render(HostKind::BitbucketDc) })).await
    }

    async fn close_change(&self, repo: &RepoPath, number: u64) -> Result<()> {
        let at = self.locate(repo).await?;
        for attempt in 0..2 {
            let pr = self.pull_request(&at, number).await?;
            if pr.state != "OPEN" {
                return Ok(());
            }
            let mut url = self.pr_url(&at, number, &["decline"]);
            url.query_pairs_mut().append_pair("version", &pr.version.unwrap_or(0).to_string());
            match self.send(Method::POST, url, Some(&json!({}))).await {
                Ok(_) => return Ok(()),
                // Moved in between (or declined by someone else): read it again.
                Err(ForgeError::Refused { status: 409, .. }) if attempt == 0 => continue,
                Err(e) => return Err(e),
            }
        }
        let pr = self.pull_request(&at, number).await?;
        if pr.state == "OPEN" { Err(ForgeError::Refused { status: 409, message: "the pull request kept changing".into() }) } else { Ok(()) }
    }

    /// The open pull request from `head` to `base` when there already is one, so a retry doesn't
    /// open a second.
    async fn open_change(&self, repo: &RepoPath, new: &NewChange) -> Result<ChangeDraft> {
        let at = self.locate(repo).await?;
        if let Some(pr) = self.open_between(&at, &new.head, &new.base).await? {
            return Ok(pr.draft());
        }
        let side = |branch: &str| json!({ "id": format!("refs/heads/{branch}"), "repository": { "slug": at.1, "project": { "key": at.0 } } });
        let body = json!({
            "title": new.title,
            "description": new.body.render(HostKind::BitbucketDc),
            "draft": new.draft,
            "fromRef": side(&new.head),
            "toRef": side(&new.base),
        });
        match self.send(Method::POST, self.repo_url("api", &at, &["pull-requests"], &[]), Some(&body)).await {
            Ok(a) => Ok(a.json::<PullRequest>()?.draft()),
            // One opened in between: that one.
            Err(e @ ForgeError::Refused { status: 409, .. }) => match self.open_between(&at, &new.head, &new.base).await? {
                Some(pr) => Ok(pr.draft()),
                None => Err(e),
            },
            Err(e) => Err(e),
        }
    }

    /// A comment on one line of the pull request's effective diff, as the diff has it (added,
    /// removed or context). Data Center 8.19 anchors on one line: `start_line` isn't sent.
    async fn start_thread(&self, repo: &RepoPath, number: u64, head: &str, at: &Position, body: &crate::body::Body) -> Result<String> {
        let place = self.locate(repo).await?;
        let mut segments = vec!["diff"];
        segments.extend(at.path.split('/').filter(|s| !s.is_empty()));
        // A git tree never names `.` or `..`, and a URL would climb out of the diff with them.
        if segments.iter().any(|s| matches!(*s, "." | "..")) {
            return Err(ForgeError::Invalid(format!("not a file in the pull request: {}", at.path)));
        }
        let mut url = self.pr_url(&place, number, &segments);
        url.query_pairs_mut().append_pair("withComments", "false");
        let diff: model::Diff = self.get(url).await?;
        if let Some(to) = diff.to_hash.as_deref().filter(|h| h.len() == 40 && head.len() == 40)
            && to != head
        {
            return Err(ForgeError::Refused { status: 409, message: "the pull request's head moved".into() });
        }
        let Some(line_type) = diff.line_type(at.side, at.line) else {
            return Err(ForgeError::Refused { status: 422, message: format!("line {} of {} isn't in the pull request's diff", at.line, at.path) });
        };
        let mut anchor = json!({
            "diffType": "EFFECTIVE",
            "path": at.path,
            "line": at.line,
            "lineType": line_type,
            "fileType": if at.side == Side::Old { "FROM" } else { "TO" },
        });
        if let (Some(from), Some(to)) = (&diff.from_hash, &diff.to_hash) {
            anchor["fromHash"] = json!(from);
            anchor["toHash"] = json!(to);
        }
        let made: Comment = self
            .send(Method::POST, self.pr_url(&place, number, &["comments"]), Some(&json!({ "text": body.render(HostKind::BitbucketDc), "anchor": anchor })))
            .await?
            .json()?;
        Ok(made.id.to_string())
    }

    async fn reply(&self, repo: &RepoPath, number: u64, thread: &str, body: &crate::body::Body) -> Result<String> {
        let parent = comment_id(thread)?;
        let at = self.locate(repo).await?;
        let made: Comment = self
            .send(Method::POST, self.pr_url(&at, number, &["comments"]), Some(&json!({ "text": body.render(HostKind::BitbucketDc), "parent": { "id": parent } })))
            .await?
            .json()?;
        Ok(made.id.to_string())
    }

    /// A thread is resolved on its first comment (`threadResolved`).
    async fn resolve_thread(&self, repo: &RepoPath, number: u64, thread: &str, resolved: bool) -> Result<()> {
        let id = comment_id(thread)?;
        let at = self.locate(repo).await?;
        let url = self.pr_url(&at, number, &["comments", &id.to_string()]);
        let now: Comment = self.get(url.clone()).await?;
        if now.thread_resolved == Some(resolved) {
            return Ok(());
        }
        self.put_versioned(url, json!({ "threadResolved": resolved })).await
    }

    /// roll's account's status on the pull request, at `head` (the server refuses it if the head
    /// moved). Its text isn't kept with it: the caller says it in a comment.
    async fn set_verdict(&self, repo: &RepoPath, number: u64, head: &str, verdict: Verdict, _body: &crate::body::Body, _given: &[String]) -> Result<crate::forge::Placed> {
        let at = self.locate(repo).await?;
        let (_, slug) = self.me().await?;
        let Some(slug) = slug else {
            return Err(ForgeError::Unsupported { what: "verdicts by a project's or a repository's token", host: HostKind::BitbucketDc });
        };
        let mut body = json!({ "status": match verdict {
            Verdict::Approve => "APPROVED",
            Verdict::RequestChanges => "NEEDS_WORK",
            Verdict::Comment => "UNAPPROVED",
        } });
        // Taking a verdict back holds whatever the head is now.
        if verdict != Verdict::Comment && head.len() == 40 {
            body["lastReviewedCommit"] = json!(head);
        }
        self.send(Method::PUT, self.pr_url(&at, number, &["participants", &slug]), Some(&body)).await?;
        Ok(crate::forge::Placed::default())
    }

    /// Everyone's status now: each person has one, so one review each, for anyone who decided
    /// (a status other than unapproved, or a commit they reviewed).
    async fn reviews(&self, repo: &RepoPath, number: u64) -> Result<Vec<ReviewDraft>> {
        let at = self.locate(repo).await?;
        let pr = self.pull_request(&at, number).await?;
        Ok(pr
            .deciders()
            .into_iter()
            .filter(|p| p.status != "UNAPPROVED" || p.last_reviewed_commit.as_deref().is_some_and(|c| !c.is_empty()))
            .filter_map(|p| p.review(pr.id, pr.url(), p.verdict()?))
            .collect())
    }

    /// A build status keyed by the check's name, so a later state replaces it.
    async fn set_status(&self, repo: &RepoPath, sha: &str, status: &CommitStatus) -> Result<()> {
        let at = self.locate(repo).await?;
        let state = match status.state {
            CommitState::Pending => "INPROGRESS",
            CommitState::Success => "SUCCESSFUL",
            // CANCELLED reads as stopped; an error has to block a merge that needs passing builds.
            CommitState::Failure | CommitState::Error => "FAILED",
        };
        // The URL is required (at most 450 characters): the commit's own page when roll has none.
        let url = status
            .target_url
            .clone()
            .filter(|u| !u.is_empty() && u.len() <= 450)
            .unwrap_or_else(|| format!("{}/projects/{}/repos/{}/commits/{sha}", self.base.as_str().trim_end_matches('/'), at.0, at.1));
        let body = json!({
            "key": capped(&status.context, 255),
            "name": status.context.chars().take(255).collect::<String>(),
            "state": state,
            "description": status.description,
            "url": url,
        });
        self.send(Method::POST, self.repo_url("api", &at, &["commits", sha, "builds"], &[]), Some(&body)).await?;
        Ok(())
    }
}

/// A page cursor: where the next page starts.
fn cursor(c: Option<&str>) -> Result<u64> {
    match c {
        None => Ok(0),
        Some(c) => c.parse().map_err(|_| ForgeError::Invalid("not a Bitbucket Data Center page cursor".into())),
    }
}

fn comment_id(s: &str) -> Result<u64> {
    s.parse().map_err(|_| ForgeError::Invalid(format!("{s:?} isn't a Bitbucket Data Center comment id")))
}

/// A key of at most `max` characters: a longer one keeps its start and a hash of the whole, so two
/// long ones never share a key.
fn capped(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let head: String = s.chars().take(max - 9).collect();
    format!("{head}-{}", &hex::encode(Sha256::digest(s.as_bytes()))[..8])
}

/// A branch permission pattern against a full ref name, as Data Center matches them ("Branch
/// permission patterns"): Ant-style (`?` one character and `*` any run within a path segment,
/// `**` any run of segments), a pattern ending in `/` gets `**`, and it need only match a suffix
/// of the segments. Iterative over segments, so a hostile pattern costs patterns × segments.
fn ant_suffix(pattern: &str, full: &str) -> bool {
    let pattern = if pattern.ends_with('/') { format!("{pattern}**") } else { pattern.to_owned() };
    let p: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let n: Vec<&str> = full.split('/').collect();
    if p.is_empty() {
        return false;
    }
    // reach[j]: the pattern's first i segments can match some suffix-start up to segment j.
    // Starting anywhere is allowed (a suffix), so every start is reachable before the pattern.
    let mut reach = vec![true; n.len() + 1];
    for seg in &p {
        let mut next = vec![false; n.len() + 1];
        if *seg == "**" {
            let mut any = false;
            for j in 0..=n.len() {
                any |= reach[j];
                next[j] = any;
            }
        } else {
            for j in 0..n.len() {
                if reach[j] && segment(seg, n[j]) {
                    next[j + 1] = true;
                }
            }
        }
        reach = next;
    }
    reach[n.len()]
}

/// One path segment against `?` and `*`.
fn segment(pattern: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pattern.chars().collect(), name.chars().collect());
    let (mut i, mut j) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while j < n.len() {
        if i < p.len() && (p[i] == '?' || (p[i] == n[j] && p[i] != '*')) {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == '*' {
            star = Some((i, j));
            i += 1;
        } else if let Some((si, sj)) = star {
            i = si + 1;
            j = sj + 1;
            star = Some((si, sj + 1));
        } else {
            return false;
        }
    }
    p[i..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The examples on Atlassian's "Branch permission patterns" page.
    #[test]
    fn patterns_match_as_data_center_documents_them() {
        let b = |name: &str| format!("refs/heads/{name}");
        assert!(ant_suffix("*", &b("anything")));
        assert!(ant_suffix("PROJECT-*", &b("PROJECT-1234")));
        assert!(ant_suffix("PROJECT-*", &b("stable/PROJECT-new")));
        assert!(ant_suffix("?.?", &b("1.1")) && ant_suffix("?.?", &b("stable/2.X")) && !ant_suffix("?.?", &b("1.10")));
        assert!(ant_suffix("tags/", &b("stable/tags/some_branch")) && ant_suffix("tags/**", "refs/tags/project-1.1.0"));
        assert!(ant_suffix("heads/**/master", &b("master")) && ant_suffix("heads/**/master", &b("stable/master")));
        assert!(!ant_suffix("heads/**/master", &b("master2")));
        assert!(ant_suffix("main", &b("main")) && !ant_suffix("main", &b("mainline")));
        assert!(ant_suffix("release/*", &b("release/1.2")) && !ant_suffix("release/*", &b("release/1/hotfix")));
        // A hostile pattern costs its length times the ref's segments.
        assert!(ant_suffix(&"**/".repeat(5000), &b(&"a/".repeat(200))));
    }

    #[test]
    fn long_keys_stay_distinct_and_within_the_limit() {
        let a = capped(&"roll/test/".repeat(30), 255);
        let b = capped(&format!("{}x", "roll/test/".repeat(30)), 255);
        assert_eq!(a.chars().count(), 255);
        assert_ne!(a, b);
        assert_eq!(capped("roll/test", 255), "roll/test");
    }
}
