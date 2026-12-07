//! The REST calls (docs.gitlab.com/api/rest/). No retries here: every failure is sorted into a
//! [`ForgeError`] at once and the caller's durable queue retries what's retryable, waiting out a
//! rate limit for as long as GitLab asked.

use super::model::{Branch, Capped, DEVELOPER, Discussion, Hook, Issue, Member, MergeRequest, Note, Project, Source, User};
use super::webhook::signing_token;
use crate::draft::{ChangeDraft, DraftState, WorkItemDraft};
use crate::error::ForgeError;
use crate::forge::{
    CommitState, CommitStatus, Features, Forge, GitCredentials, HookSpec, HostKind, NewChange, Page, PageRequest, Position, RemoteRepo, RepoPath,
    Secret, Side, Thread, Verdict,
};
use crate::{MAX_BODY, MAX_PAGE, Result};
use async_trait::async_trait;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, HeaderName, HeaderValue, LINK, RETRY_AFTER, USER_AGENT};
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::Duration;
use url::Url;

/// What roll authenticates to GitLab with.
#[derive(Clone, Debug)]
pub enum Token {
    /// A personal, project or group access token, sent as `PRIVATE-TOKEN`.
    Access(Secret),
    /// An OAuth access token, sent as `Authorization: Bearer`.
    OAuth(Secret),
}

impl Token {
    fn secret(&self) -> &Secret {
        match self {
            Token::Access(s) | Token::OAuth(s) => s,
        }
    }

    fn header(&self) -> Result<(HeaderName, HeaderValue)> {
        let (name, value) = match self {
            Token::Access(s) => (HeaderName::from_static("private-token"), s.expose().to_owned()),
            Token::OAuth(s) => (AUTHORIZATION, format!("Bearer {}", s.expose())),
        };
        let mut value = HeaderValue::from_str(&value).map_err(|_| ForgeError::Invalid("the token isn't a valid header value".into()))?;
        value.set_sensitive(true);
        Ok((name, value))
    }
}

/// One GitLab connection: an instance (gitlab.com or self-managed) and a token for it.
pub struct Client {
    http: reqwest::Client,
    /// `<base>/api/v4`, no trailing slash.
    api: Url,
    token: Token,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("gitlab::Client").field("api", &self.api.as_str()).finish_non_exhaustive()
    }
}

/// The longest one request may take; the caller's client may set a shorter one.
const TIMEOUT: Duration = Duration::from_secs(30);
/// What an error answer is read up to, for its message.
const ERROR_BODY: usize = 16 << 10;
/// Pages of a project's hooks read looking for roll's (GitLab allows 100 hooks per project).
const HOOK_PAGES: usize = 3;

impl Client {
    /// `base_url` is the instance as people open it (`https://gitlab.com`,
    /// `https://git.example.com/gitlab` under a relative URL root). `http` is the caller's
    /// guarded client: public addresses only, no redirects.
    pub fn new(http: reqwest::Client, base_url: &str, token: Token) -> Result<Client> {
        let bad = |why: &str| ForgeError::Invalid(format!("GitLab base URL: {why}"));
        let mut api = Url::parse(base_url.trim()).map_err(|e| bad(&e.to_string()))?;
        if !matches!(api.scheme(), "https" | "http") || api.host_str().is_none() {
            return Err(bad("must be an http(s) URL with a host"));
        }
        if !api.username().is_empty() || api.password().is_some() || api.query().is_some() || api.fragment().is_some() {
            return Err(bad("must not carry credentials, a query or a fragment"));
        }
        api.path_segments_mut().map_err(|_| bad("can't hold a path"))?.pop_if_empty().extend(["api", "v4"]);
        Ok(Client { http, api, token })
    }

    /// `<base>/api/v4/<segments…>`, each segment percent-encoded (a project path's `/` too).
    fn endpoint(&self, segments: &[&str]) -> Result<Url> {
        if let Some(s) = segments.iter().find(|s| s.is_empty() || **s == "." || **s == "..") {
            return Err(ForgeError::Invalid(format!("{s:?} isn't a path segment")));
        }
        let mut url = self.api.clone();
        url.path_segments_mut().expect("checked in new").extend(segments);
        Ok(url)
    }

    /// A pagination link or a cursor is followed only when it stays on this connection's
    /// instance and API.
    fn ours(&self, link: &str) -> Option<Url> {
        let url = Url::parse(link).ok()?;
        let same = url.scheme() == self.api.scheme()
            && url.host_str() == self.api.host_str()
            && url.port_or_known_default() == self.api.port_or_known_default()
            && url.username().is_empty()
            && url.password().is_none()
            && url.path().starts_with(&format!("{}/", self.api.path()));
        same.then_some(url)
    }

    async fn call(&self, method: Method, url: Url, body: Option<&Value>) -> Result<(bytes::Bytes, Option<String>)> {
        let (name, value) = self.token.header()?;
        let mut req = self
            .http
            .request(method, url)
            .timeout(TIMEOUT)
            .header(USER_AGENT, "roll-code")
            .header(ACCEPT, "application/json")
            .header(name, value);
        if let Some(body) = body {
            req = req.json(body);
        }
        let res = req.send().await.map_err(transient)?;
        let status = res.status();
        let headers = res.headers().clone();
        if !status.is_success() {
            let body = read(res, ERROR_BODY, false).await?;
            return Err(refusal(status, &headers, &body));
        }
        let body = read(res, MAX_BODY, true).await?;
        let next = next_link(&headers).and_then(|link| match self.ours(&link) {
            Some(url) => Some(url.into()),
            None => {
                tracing::warn!(api = %self.api, "gitlab pagination link leaves the instance; not followed");
                None
            }
        });
        Ok((body, next))
    }

    async fn get<T: DeserializeOwned>(&self, url: Url) -> Result<T> {
        let (body, _) = self.call(Method::GET, url, None).await?;
        decode(&body)
    }

    async fn send<T: DeserializeOwned>(&self, method: Method, url: Url, body: &Value) -> Result<T> {
        let (body, _) = self.call(method, url, Some(body)).await?;
        decode(&body)
    }

    /// One page: `first` with `per_page`, or the cursor a previous page gave.
    async fn page<T: DeserializeOwned>(&self, mut first: Url, page: &PageRequest) -> Result<Page<T>> {
        let url = match &page.cursor {
            Some(cursor) => self.ours(cursor).ok_or_else(|| ForgeError::Invalid("the cursor isn't on this GitLab".into()))?,
            None => {
                let limit = if page.limit == 0 { MAX_PAGE } else { page.limit.min(MAX_PAGE) };
                first.query_pairs_mut().append_pair("per_page", &limit.to_string());
                first
            }
        };
        let (body, next) = self.call(Method::GET, url, None).await?;
        let Capped(items) = decode(&body)?;
        Ok(Page { items, next })
    }

    /// Issues and merge requests: every state, oldest update first, from `since` on.
    fn updated_list(&self, repo: &RepoPath, what: &str, since: Option<&str>) -> Result<Url> {
        let mut url = self.endpoint(&["projects", project(repo)?, what])?;
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("state", "all").append_pair("order_by", "updated_at").append_pair("sort", "asc");
            if what == "issues" {
                q.append_pair("confidential", "false");
            }
            if let Some(since) = since {
                q.append_pair("updated_after", since);
            }
        }
        Ok(url)
    }

    fn thread(&self, repo: &RepoPath, on: Thread, rest: &[&str]) -> Result<Url> {
        let (kind, iid) = match on {
            Thread::Issue(n) => ("issues", n),
            Thread::Change(n) => ("merge_requests", n),
        };
        let iid = iid.to_string();
        let mut segments = vec!["projects", project(repo)?, kind, &iid];
        segments.extend(rest);
        self.endpoint(&segments)
    }

    /// One merge request by its `iid`, in full: the single-MR answer also carries the target's
    /// sha (`diff_refs`, once GitLab has prepared it), and a fork's path and clone URL are
    /// looked up.
    pub async fn change(&self, repo: &RepoPath, number: u64) -> Result<ChangeDraft> {
        let mr: MergeRequest = self.get(self.thread(repo, Thread::Change(number), &[])?).await?;
        let source = if mr.is_fork() { self.source(mr.source_project_id).await? } else { None };
        Ok(mr.draft(source))
    }

    /// A fork's path and clone URL; `None` when the token can't see it.
    async fn source(&self, id: u64) -> Result<Option<Source>> {
        match self.get::<Project>(self.endpoint(&["projects", &id.to_string()])?).await {
            Ok(p) => Ok(Some(Source {
                path: p.path_with_namespace,
                clone_url: Some(p.http_url_to_repo).filter(|u| !u.is_empty()),
            })),
            Err(ForgeError::NotFound) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn hook_body(hook: &HookSpec) -> Value {
        json!({
            "url": hook.url,
            "name": "roll",
            "description": "roll code: pushes, merge requests, issues and comments",
            "token": hook.secret.expose(),
            "signing_token": signing_token(&hook.secret).expose(),
            "push_events": true,
            "branch_filter_strategy": "all_branches",
            "push_events_branch_filter": "",
            "merge_requests_events": true,
            "issues_events": true,
            "note_events": true,
            "tag_push_events": false,
            "confidential_issues_events": false,
            "confidential_note_events": false,
            "pipeline_events": false,
            "job_events": false,
            "wiki_page_events": false,
            "deployment_events": false,
            "releases_events": false,
            "milestone_events": false,
            "feature_flag_events": false,
            "emoji_events": false,
            "resource_access_token_events": false,
            "enable_ssl_verification": true,
        })
    }
}

#[async_trait]
impl Forge for Client {
    fn kind(&self) -> HostKind {
        HostKind::GitLab
    }

    fn features(&self) -> Features {
        Features { issues: true, changes: true, hooks: true, statuses: true, listing: true }
    }

    async fn repository(&self, repo: &RepoPath) -> Result<RemoteRepo> {
        let p: Project = self.get(self.endpoint(&["projects", project(repo)?])?).await?;
        Ok(p.remote())
    }

    /// The projects the token is a member of (directly or through a group), by id.
    async fn repositories(&self, page: PageRequest) -> Result<Page<RemoteRepo>> {
        let mut url = self.endpoint(&["projects"])?;
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("membership", "true").append_pair("pagination", "keyset").append_pair("order_by", "id").append_pair("sort", "asc");
            if let Some(search) = page.search.as_deref().filter(|s| !s.is_empty()) {
                q.append_pair("search", search);
            }
        }
        let p: Page<Project> = self.page(url, &page).await?;
        Ok(Page { items: p.items.iter().map(Project::remote).collect(), next: p.next })
    }

    /// GitLab takes any username with an access token over HTTPS; `oauth2` is the one its
    /// docs name for OAuth tokens, and works for both.
    async fn git_credentials(&self, _repo: &RepoPath) -> Result<Option<GitCredentials>> {
        Ok(Some(GitCredentials { username: "oauth2".into(), password: self.token.secret().clone() }))
    }

    async fn change(&self, repo: &RepoPath, number: u64) -> Result<ChangeDraft> {
        Client::change(self, repo, number).await
    }

    /// The branch's own `protected`, which counts wildcard rules too. A branch that isn't there
    /// yet: `None`.
    async fn branch_protected(&self, repo: &RepoPath, branch: &str) -> Result<Option<bool>> {
        match self.get::<Branch>(self.endpoint(&["projects", project(repo)?, "repository", "branches", branch])?).await {
            Ok(b) => Ok(Some(b.protected)),
            Err(ForgeError::NotFound) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// An active member, directly or through a group, with the Developer role or above.
    async fn can_push(&self, repo: &RepoPath, user: &str) -> Result<bool> {
        let mut url = self.endpoint(&["users"])?;
        url.query_pairs_mut().append_pair("username", user);
        let Capped(users): Capped<User> = self.get(url).await?;
        let Some(id) = users.into_iter().find_map(|u| u.id) else {
            return Ok(false);
        };
        match self.get::<Member>(self.endpoint(&["projects", project(repo)?, "members", "all", &id.to_string()])?).await {
            Ok(m) => Ok(m.access_level >= DEVELOPER && m.state.as_deref().is_none_or(|s| s == "active")),
            Err(ForgeError::NotFound) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// A project or group access token's bot user (`bot`: GitLab makes one for every such token,
    /// and keeps it when the token is rotated), or the person's.
    async fn whoami(&self) -> Result<crate::forge::Me> {
        let me: User = self.get(self.endpoint(&["user"])?).await?;
        let name = me.username.filter(|u| !u.is_empty()).ok_or_else(|| ForgeError::Invalid("GitLab's /user has no username".into()))?;
        Ok(crate::forge::Me { name, id: me.id.map(|id| id.to_string()), product: None, bot: me.bot })
    }

    /// Finds roll's hook by its URL; GitLab never returns a hook's tokens, so both are sent on
    /// every call (changing a hook's URL clears its token).
    async fn ensure_hook(&self, repo: &RepoPath, hook: &HookSpec) -> Result<String> {
        let first = self.endpoint(&["projects", project(repo)?, "hooks"])?;
        let mut request = PageRequest { limit: MAX_PAGE, ..Default::default() };
        let mut existing = None;
        for _ in 0..HOOK_PAGES {
            let page: Page<Hook> = self.page(first.clone(), &request).await?;
            existing = page.items.into_iter().find(|h| h.url == hook.url);
            match page.next {
                Some(next) if existing.is_none() => request.cursor = Some(next),
                _ => break,
            }
        }
        let body = Self::hook_body(hook);
        let saved: Hook = match existing {
            Some(h) => self.send(Method::PUT, self.endpoint(&["projects", project(repo)?, "hooks", &h.id.to_string()])?, &body).await?,
            None => self.send(Method::POST, first, &body).await?,
        };
        Ok(saved.id.to_string())
    }

    async fn remove_hook(&self, repo: &RepoPath, id: &str) -> Result<()> {
        let id = number(id, "hook id")?;
        match self.call(Method::DELETE, self.endpoint(&["projects", project(repo)?, "hooks", &id.to_string()])?, None).await {
            Ok(_) | Err(ForgeError::NotFound) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Issues and incidents that aren't confidential.
    async fn issues(&self, repo: &RepoPath, since: Option<&str>, page: PageRequest) -> Result<Page<WorkItemDraft>> {
        let p: Page<Issue> = self.page(self.updated_list(repo, "issues", since)?, &page).await?;
        Ok(Page { items: p.items.iter().filter(|i| i.is_issue()).map(Issue::draft).collect(), next: p.next })
    }

    /// A fork's merge request names only its source project's id: its path comes from one
    /// lookup per fork on the page.
    async fn changes(&self, repo: &RepoPath, since: Option<&str>, page: PageRequest) -> Result<Page<ChangeDraft>> {
        let p: Page<MergeRequest> = self.page(self.updated_list(repo, "merge_requests", since)?, &page).await?;
        let mut forks: HashMap<u64, Option<Source>> = HashMap::new();
        let mut items = Vec::with_capacity(p.items.len());
        for mr in &p.items {
            let source = if mr.is_fork() {
                match forks.get(&mr.source_project_id) {
                    Some(known) => known.clone(),
                    None => {
                        let found = self.source(mr.source_project_id).await?;
                        forks.insert(mr.source_project_id, found.clone());
                        found
                    }
                }
            } else {
                None
            };
            items.push(mr.draft(source));
        }
        Ok(Page { items, next: p.next })
    }

    async fn comment(&self, repo: &RepoPath, on: Thread, body: &crate::body::Body) -> Result<String> {
        let note: Note = self.send(Method::POST, self.thread(repo, on, &["notes"])?, &json!({ "body": body.render(HostKind::GitLab) })).await?;
        Ok(note.id.to_string())
    }

    async fn edit_comment(&self, repo: &RepoPath, on: Thread, id: &str, body: &crate::body::Body) -> Result<()> {
        let id = number(id, "comment id")?.to_string();
        self.call(Method::PUT, self.thread(repo, on, &["notes", &id])?, Some(&json!({ "body": body.render(HostKind::GitLab) }))).await?;
        Ok(())
    }

    /// GitLab has no "not planned": both close.
    async fn set_issue_state(&self, repo: &RepoPath, number: u64, state: DraftState) -> Result<()> {
        let event = if state == DraftState::Open { "reopen" } else { "close" };
        self.call(Method::PUT, self.thread(repo, Thread::Issue(number), &[])?, Some(&json!({ "state_event": event }))).await?;
        Ok(())
    }

    async fn close_change(&self, repo: &RepoPath, number: u64) -> Result<()> {
        self.call(Method::PUT, self.thread(repo, Thread::Change(number), &[])?, Some(&json!({ "state_event": "close" }))).await?;
        Ok(())
    }

    /// A draft is a title starting `Draft:`. Opening it again finds the one already open for
    /// the same branches (GitLab answers 409) instead of failing.
    async fn open_change(&self, repo: &RepoPath, new: &NewChange) -> Result<ChangeDraft> {
        let title = if new.draft && !new.title.starts_with("Draft:") { format!("Draft: {}", new.title) } else { new.title.clone() };
        let url = self.endpoint(&["projects", project(repo)?, "merge_requests"])?;
        let body = json!({
            "source_branch": new.head,
            "target_branch": new.base,
            "title": title,
            "description": new.body.render(HostKind::GitLab),
        });
        match self.send::<MergeRequest>(Method::POST, url.clone(), &body).await {
            Ok(mr) => Ok(mr.draft(None)),
            Err(ForgeError::Refused { status: 409, message }) => {
                let mut find = url;
                find.query_pairs_mut().append_pair("state", "opened").append_pair("source_branch", &new.head).append_pair("target_branch", &new.base);
                let Capped(open): Capped<MergeRequest> = self.get(find).await?;
                open.into_iter().find(|mr| !mr.is_fork()).map(|mr| mr.draft(None)).ok_or(ForgeError::Refused { status: 409, message })
            }
            Err(e) => Err(e),
        }
    }

    /// A diff discussion, positioned against the merge request's diff as GitLab has it now (its
    /// `diff_refs`); refused when `head` isn't that diff's head any more, or the line isn't in it.
    async fn start_thread(&self, repo: &RepoPath, number: u64, head: &str, at: &Position, body: &crate::body::Body) -> Result<String> {
        let mr: MergeRequest = self.get(self.thread(repo, Thread::Change(number), &[])?).await?;
        let refs = mr.diff_refs.ok_or_else(|| ForgeError::Transient("GitLab hasn't prepared the merge request's diff yet".into()))?;
        let (Some(base), Some(start), Some(tip)) = (refs.base_sha, refs.start_sha, refs.head_sha) else {
            return Err(ForgeError::Transient("GitLab hasn't prepared the merge request's diff yet".into()));
        };
        if !tip.eq_ignore_ascii_case(head) {
            return Err(ForgeError::Refused { status: 409, message: "the merge request's head moved on GitLab".into() });
        }
        let mut position = json!({
            "position_type": "text",
            "base_sha": base,
            "start_sha": start,
            "head_sha": tip,
            "old_path": at.path,
            "new_path": at.path,
        });
        match at.side {
            Side::New => position["new_line"] = at.line.into(),
            Side::Old => position["old_line"] = at.line.into(),
        }
        let d: Discussion = self.send(Method::POST, self.thread(repo, Thread::Change(number), &["discussions"])?, &json!({ "body": body.render(HostKind::GitLab), "position": position })).await?;
        Ok(d.id)
    }

    async fn reply(&self, repo: &RepoPath, number: u64, thread: &str, body: &crate::body::Body) -> Result<String> {
        let note: Note = self.send(Method::POST, self.thread(repo, Thread::Change(number), &["discussions", discussion(thread)?, "notes"])?, &json!({ "body": body.render(HostKind::GitLab) })).await?;
        Ok(note.id.to_string())
    }

    async fn resolve_thread(&self, repo: &RepoPath, number: u64, thread: &str, resolved: bool) -> Result<()> {
        let mut url = self.thread(repo, Thread::Change(number), &["discussions", discussion(thread)?])?;
        url.query_pairs_mut().append_pair("resolved", if resolved { "true" } else { "false" });
        self.call(Method::PUT, url, None).await?;
        Ok(())
    }

    /// Who approves merge request `number` now: GitLab keeps one approval per person, listed whole
    /// in one answer (`GET …/merge_requests/:iid/approvals`, `approved_by`). It names no head: an
    /// approval is of the head it was given on, which only its event says (the caller's to know).
    async fn reviews(&self, repo: &RepoPath, number: u64) -> Result<Vec<crate::event::ReviewDraft>> {
        #[derive(serde::Deserialize)]
        struct Approvals {
            #[serde(default)]
            approved_by: Vec<Approver>,
        }
        #[derive(serde::Deserialize)]
        struct Approver {
            user: User,
        }
        let a: Approvals = self.get(self.thread(repo, Thread::Change(number), &["approvals"])?).await?;
        Ok(a.approved_by
            .into_iter()
            .filter_map(|x| {
                let who = x.user.username.filter(|u| !u.is_empty())?;
                Some(crate::event::ReviewDraft {
                    change: number,
                    id: format!("approval:{who}"),
                    author: Some(who),
                    author_id: x.user.id.map(|id| id.to_string()),
                    verdict: Verdict::Approve,
                    body: String::new(),
                    outside: true,
                    head: None,
                    url: None,
                })
            })
            .collect())
    }

    /// GitLab's verdict is an approval, of `head` only. It has no request for changes over REST, so
    /// that takes the approval back. Taking back one that isn't there is fine.
    async fn set_verdict(&self, repo: &RepoPath, number: u64, head: &str, verdict: Verdict, _body: &crate::body::Body, _given: &[String]) -> Result<crate::forge::Placed> {
        match verdict {
            Verdict::Approve => {
                self.call(Method::POST, self.thread(repo, Thread::Change(number), &["approve"])?, Some(&json!({ "sha": head }))).await?;
                Ok(crate::forge::Placed::default())
            }
            Verdict::Comment => match self.call(Method::POST, self.thread(repo, Thread::Change(number), &["unapprove"])?, None).await {
                Ok(_) | Err(ForgeError::NotFound) => Ok(crate::forge::Placed::default()),
                Err(e) => Err(e),
            },
            // No request for changes over REST: the approval is taken back, and the caller's text
            // says it.
            Verdict::RequestChanges => match self.call(Method::POST, self.thread(repo, Thread::Change(number), &["unapprove"])?, None).await {
                Ok(_) | Err(ForgeError::NotFound) => Ok(crate::forge::Placed::default()),
                Err(e) => Err(e),
            },
        }
    }

    /// GitLab keeps an external status as a job in a pipeline on the commit. Sending `pending`
    /// to a job that's already pending or running is refused as a transition: it's there.
    async fn set_status(&self, repo: &RepoPath, sha: &str, status: &CommitStatus) -> Result<()> {
        let state = match status.state {
            CommitState::Pending => "pending",
            CommitState::Success => "success",
            // GitLab has no "error"; the description says which it was.
            CommitState::Failure | CommitState::Error => "failed",
        };
        let mut body = json!({
            "state": state,
            "name": status.context,
            "description": clip(&status.description, 255),
        });
        // GitLab caps it at 255 characters; a cut URL would lead somewhere wrong.
        if let Some(url) = status.target_url.as_deref().filter(|u| u.chars().count() <= 255) {
            body["target_url"] = url.into();
        }
        match self.call(Method::POST, self.endpoint(&["projects", project(repo)?, "statuses", sha])?, Some(&body)).await {
            Ok(_) => Ok(()),
            Err(ForgeError::Refused { status: 400, message }) if status.state == CommitState::Pending && message.contains("Cannot transition status") => Ok(()),
            // Another update to the same status is in progress: GitLab asks for a retry.
            Err(ForgeError::Refused { status: 409, .. }) => Err(ForgeError::Transient("GitLab is updating this status; retry".into())),
            Err(e) => Err(e),
        }
    }
}

/// A project as GitLab's API addresses it: its numeric id (which survives renames and moves)
/// or its full path, `group/subgroup/project`.
fn project(repo: &RepoPath) -> Result<&str> {
    let path = repo.as_str();
    if path.split('/').any(|s| s.is_empty() || s == "." || s == "..") {
        return Err(ForgeError::Invalid(format!("{path:?} isn't a GitLab project path")));
    }
    Ok(path)
}

/// A discussion's id: hex, as GitLab makes them.
fn discussion(id: &str) -> Result<&str> {
    if id.is_empty() || id.len() > 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ForgeError::Invalid(format!("{id:?} isn't a GitLab discussion id")));
    }
    Ok(id)
}

fn number(id: &str, what: &str) -> Result<u64> {
    id.parse().map_err(|_| ForgeError::Invalid(format!("{what} {id:?} isn't a GitLab id")))
}

fn clip(s: &str, max: usize) -> &str {
    s.char_indices().nth(max).map_or(s, |(i, _)| &s[..i])
}

fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T> {
    serde_json::from_slice(body).map_err(|e| ForgeError::Invalid(format!("GitLab answered unreadable JSON: {e}")))
}

fn transient(e: reqwest::Error) -> ForgeError {
    ForgeError::Transient(format!("GitLab unreachable: {e}"))
}

/// Read up to `cap` bytes: past it, refused (`strict`) or cut short (an error's message).
async fn read(mut res: reqwest::Response, cap: usize, strict: bool) -> Result<bytes::Bytes> {
    let too_big = || ForgeError::Invalid(format!("GitLab's answer is over {cap} bytes"));
    if strict && res.content_length().is_some_and(|n| n > cap as u64) {
        return Err(too_big());
    }
    let mut out = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(transient)? {
        if out.len() + chunk.len() > cap {
            if strict {
                return Err(too_big());
            }
            out.extend_from_slice(&chunk[..cap - out.len()]);
            break;
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out.into())
}

/// Sort an error answer by what the caller does next.
fn refusal(status: StatusCode, headers: &HeaderMap, body: &[u8]) -> ForgeError {
    match status {
        StatusCode::UNAUTHORIZED => ForgeError::Unauthorized,
        StatusCode::NOT_FOUND => ForgeError::NotFound,
        StatusCode::TOO_MANY_REQUESTS => ForgeError::RateLimited { retry_after: retry_after(headers) },
        s if s.is_server_error() => ForgeError::Transient(format!("GitLab answered {s}")),
        s => ForgeError::Refused { status: s.as_u16(), message: message(body) },
    }
}

/// GitLab sends `Retry-After` in seconds with a 429, and `RateLimit-Reset` (unix seconds).
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let number = |name: &str| headers.get(name)?.to_str().ok()?.trim().parse::<u64>().ok();
    if let Some(s) = number(RETRY_AFTER.as_str()) {
        return Some(Duration::from_secs(s));
    }
    let reset = number("ratelimit-reset")?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    Some(Duration::from_secs(reset.saturating_sub(now).max(1)))
}

/// GitLab's `{"message": …}` (a string, or validation errors by field) or `{"error": …}`.
fn message(body: &[u8]) -> String {
    let text = match serde_json::from_slice::<Value>(body) {
        Ok(v) => match v.get("message").or_else(|| v.get("error")) {
            Some(Value::String(s)) => s.clone(),
            Some(other) => other.to_string(),
            None => v.to_string(),
        },
        Err(_) => String::from_utf8_lossy(body).into_owned(),
    };
    clip(text.trim(), 300).to_owned()
}

/// The `rel="next"` URL of a `Link` header.
fn next_link(headers: &HeaderMap) -> Option<String> {
    let link = headers.get(LINK)?.to_str().ok()?;
    link.split(',').find_map(|part| {
        let (url, params) = part.split_once(';')?;
        params.split(';').any(|p| p.trim() == r#"rel="next""#).then(|| url.trim().trim_start_matches('<').trim_end_matches('>').to_owned())
    })
}
