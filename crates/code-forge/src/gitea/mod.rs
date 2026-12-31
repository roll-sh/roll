//! Gitea, Forgejo and Codeberg: one REST API under `<instance>/api/v1` (docs/code/hosts/gitea.md).
//!
//! A [`Client`] is one connection: an instance and an access token. The two products answer the
//! same calls with the same shapes for everything roll uses, so nothing here asks which one it
//! is; where they differ (issue ordering, rename deliveries) the difference is in the comments.
//! Webhooks: [`verify`], then [`parse`]; [`delivery_id`] de-duplicates.

mod api;
mod http;
mod webhook;

pub use webhook::{delivery_id, event_name, parse, parse_all, repository_id, signatures, verify, PARSE_HEADERS};

use crate::draft::{ChangeDraft, DraftState, WorkItemDraft};
use crate::error::ForgeError;
use crate::forge::{
    CommitState, CommitStatus, Features, Forge, GitCredentials, HookSpec, HostKind, NewChange, Page, PageRequest, Position, RemoteRepo, RepoPath, Secret,
    Side, Thread, Verdict,
};
use crate::Result;
use api::{Branch, Comment, Hook, Issue, Permission, PullRequest, Repository, SearchResults, User};
use async_trait::async_trait;
use http::{page_of, page_query};
use reqwest::Method;
use serde_json::json;
use url::Url;

/// What roll's hook subscribes to. A hook's `PATCH` replaces its event list (one without
/// `events` falls back to push only), so this whole list goes with every update.
const HOOK_EVENTS: [&str; 13] = [
    "push",
    "delete",
    "pull_request",
    "pull_request_sync",
    "pull_request_label",
    "pull_request_review_approved",
    "pull_request_review_rejected",
    "pull_request_review_comment",
    "pull_request_comment",
    "issues",
    "issue_label",
    "issue_comment",
    "repository",
];

/// The most pages of hooks read looking for roll's.
const MAX_HOOK_PAGES: u32 = 20;
/// The most pages of a pull request's reviews read (50 a page: roll adds one per line comment).
const MAX_REVIEW_PAGES: u32 = 40;

pub struct Client {
    /// The caller's: public addresses only, no redirects.
    http: reqwest::Client,
    /// `<instance>/api/v1`.
    api: Url,
    token: Secret,
    me: tokio::sync::OnceCell<User>,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("gitea::Client").field("api", &self.api.as_str()).finish_non_exhaustive()
    }
}

impl Client {
    /// A connection to the instance at `base` (`https://codeberg.org`, or a self-hosted one,
    /// with its sub-path if it has one) with an access token.
    pub fn new(http: reqwest::Client, base: &str, token: Secret) -> Result<Client> {
        let bad = |why: &str| ForgeError::Invalid(format!("not an instance address: {why}"));
        let mut url = Url::parse(base.trim()).map_err(|_| bad("unparseable"))?;
        if !matches!(url.scheme(), "https" | "http") || url.host().is_none() {
            return Err(bad("it needs to be an http(s) address"));
        }
        if !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() {
            return Err(bad("no credentials, query or fragment"));
        }
        // People paste the API's address as often as the instance's.
        let path = url.path().trim_end_matches('/');
        let path = path.strip_suffix("/api/v1").unwrap_or(path).to_owned();
        url.set_path(&format!("{path}/api/v1"));
        Ok(Client { http, api: url, token, me: tokio::sync::OnceCell::new() })
    }

    /// A repository by the host's id: how a connection finds its repository again after it was
    /// moved to another owner (a rename is followed on its own).
    async fn repository_by_id(&self, id: &str) -> Result<RemoteRepo> {
        let id: u64 = id.parse().map_err(|_| ForgeError::Invalid(format!("not a repository id: {id:?}")))?;
        let repo: Repository = self.get(self.url(&["repositories", &id.to_string()], &[])).await?;
        Ok(repo.remote())
    }

    /// One pull request in full, for a delivery or listing that names it without its head.
    pub async fn change(&self, repo: &RepoPath, number: u64) -> Result<ChangeDraft> {
        Ok(self.pull(repo, number).await?.draft())
    }

    /// The token's own account (`read:user`).
    async fn me(&self) -> Result<&User> {
        self.me.get_or_try_init(|| self.get(self.url(&["user"], &[]))).await
    }

    fn repo_url(&self, repo: &RepoPath, rest: &[&str], query: &[(&str, String)]) -> Result<Url> {
        let (owner, name) = split(repo)?;
        let mut segments = vec!["repos", owner, name];
        segments.extend_from_slice(rest);
        Ok(self.url(&segments, query))
    }

    /// The page size the instance serves: `limit` is clamped to its `[api] MAX_RESPONSE_ITEMS`
    /// (`ToCorrectPageSize`), which `/settings/api` says (Gitea and Forgejo alike). Not knowing it
    /// is an error: guessing it is how pages go unread.
    async fn page_size(&self) -> Result<u32> {
        #[derive(serde::Deserialize)]
        struct ApiSettings {
            max_response_items: Option<u32>,
        }
        let s: ApiSettings = self.get(self.url(&["settings", "api"], &[])).await?;
        match s.max_response_items {
            Some(n) if n > 0 => Ok(n.min(50)),
            _ => Err(ForgeError::Incomplete("the host doesn't say how many items it serves a page".into())),
        }
    }

    /// Every review of pull request `number`, oldest first, each once, as two whole reads in a
    /// row both found them, or an error: never a part of them taken for all of them.
    ///
    /// One read ([`Client::read_reviews`]): the count (`X-Total-Count`), every page last to first
    /// at the instance's page size, the count again. It's refused when the count is missing or
    /// changed, a page is longer than the page size, or a review is read twice, and more than
    /// [`MAX_REVIEW_PAGES`] pages is [`ForgeError::TooMany`]. Two reads are accepted only when they
    /// agree on every review's id, author (the account's id and login: both hosts load each row's
    /// author by its current name, so a rename mid-read shows), state, `dismissed`, `stale`, commit
    /// and `updated_at`, in order, with the same count at both ends of both. No clock is compared.
    ///
    /// The list is the `review` rows of the pull request's issue in (`created_unix`, `id`) order,
    /// paged by offset (`FindReviews`). On Forgejo other people's pending reviews aren't rows of
    /// it (`review_list.go`, `PendingVisibleByUser`); on Gitea they are, counted but left out of the
    /// page (`ToPullReviewList`). What writes it, on both (`models/issues/review.go`,
    /// `services/pull`, the API):
    ///
    /// - A review created or requested (`CreateReview`, `AddReviewRequest`,
    ///   `AddTeamReviewRequest`): a row at the end (`created_unix` is now). Creating an approval or
    ///   a request for changes deletes the reviewer's request row and dismisses their older ones,
    ///   in the same transaction.
    /// - A pending review submitted (`SubmitReview`): the row keeps its `created_unix` and changes
    ///   in place (`content, type, official, commit_id, stale`). For an approval or a request for
    ///   changes the same transaction deletes the reviewer's request row and, in an organization,
    ///   the requests of the reviewer's teams; a comment deletes nothing. On Gitea the row was
    ///   already in the list; on Forgejo it wasn't, so it appears mid-list: the one way a row
    ///   enters anywhere but the end.
    /// - A review dismissed or brought back, marked stale or not, the official flag recomputed:
    ///   changes in place, never a move.
    /// - A review deleted, a request withdrawn: rows deleted. Nothing else removes a row (nothing
    ///   turns a review back into a pending one), and ids are never used again.
    /// - A reviewer's account deleted: their reviews stay, as the ghost user's (renamed in place).
    ///
    /// Why two reads that agree are whole. Between two page fetches, the part of the list not yet
    /// read (the offsets below the lowest page read) holds the same number of rows. A row that
    /// enters it from the pages already read is read twice, and that read is refused. So in a read
    /// that isn't refused, each review pushed out of the unread part unread (a row appeared before
    /// it) or deleted from it was replaced by a row that became visible during this read; a read
    /// that misses k reviews present from its start to its end returns at least k reviews that
    /// weren't visible when it began. (Rows `[a, r, x, d]`, two a page: `d` deleted, page 2 is
    /// `[x]`; a pending `S` from before `a` submitted, page 1 is `[S, a]`; count 4 at both ends, `r`
    /// missed, and `S` returned.) A review that wasn't visible when the second read began was
    /// visible at no point of the first, since a review never goes back to pending and ids aren't
    /// reused, so the first read didn't return it: if the second read missed a review, the two
    /// differ; if only the first did, the second returned it. Two reads that agree have read
    /// every review that was in the list from the first count to the last, each review's state
    /// as both reads found it.
    ///
    /// This assumes `created_unix` only increases. A host clock stepping back, or reviews migrated
    /// in with future times, could place a new pending review mid-list on Gitea, where it's
    /// counted but not shown, and push a review out unread with nothing returned in its place.
    ///
    /// A state that changes in place after both reads passed its page (a dismissal, say) isn't in
    /// this answer and is in the next read's: the host sends no webhook for a dismissal, so
    /// reconcile reads the merge requests whose approvals decide first (docs/code/hosts/gitea.md,
    /// "A dismissal takes up to ten minutes to reach roll"). One pair is at most 85 requests: the
    /// page size, then twice the count, 40 pages and the count.
    ///
    /// Any failure of the read but a lost connection (`Unauthorized`, `NotFound`) or a host to
    /// try again later (`Transient`, `RateLimited`) is [`ForgeError::Incomplete`]: a page that
    /// couldn't be read is a read that isn't whole.
    async fn all_reviews(&self, repo: &RepoPath, number: u64) -> Result<Vec<api::Review>> {
        self.agreed_reviews(repo, number).await.map_err(|e| match e {
            ForgeError::Unauthorized | ForgeError::NotFound | ForgeError::Transient(_) | ForgeError::RateLimited { .. } | ForgeError::Incomplete(_) | ForgeError::TooMany(_) => e,
            other => ForgeError::Incomplete(format!("a page of pull request {number}'s reviews couldn't be read: {other}")),
        })
    }

    async fn agreed_reviews(&self, repo: &RepoPath, number: u64) -> Result<Vec<api::Review>> {
        let per = self.page_size().await?;
        let (count, first) = self.read_reviews(repo, number, per).await?;
        let (again, second) = self.read_reviews(repo, number, per).await?;
        let key = |r: &api::Review| {
            let author = r.user.as_ref().map(|u| (u.id, u.login.clone()));
            (r.id, author, r.state.clone(), r.dismissed, r.stale, r.commit_id.clone(), r.updated_at.clone())
        };
        if count != again || !first.iter().map(key).eq(second.iter().map(key)) {
            return Err(ForgeError::Incomplete(format!("pull request {number}'s reviews changed while roll read them (two reads in a row differ)")));
        }
        Ok(second)
    }

    /// One read of pull request `number`'s reviews at `per` a page: its count and its reviews,
    /// oldest first, or an error when it can't be whole (see [`Client::all_reviews`]).
    async fn read_reviews(&self, repo: &RepoPath, number: u64, per: u32) -> Result<(u64, Vec<api::Review>)> {
        let n = number.to_string();
        let moved = |why: &str| ForgeError::Incomplete(format!("pull request {number}'s reviews changed while roll read them ({why})"));
        let total = |a: &http::Answer| {
            a.headers
                .get("x-total-count")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<u64>().ok())
                .ok_or_else(|| ForgeError::Incomplete(format!("the host didn't say how many reviews pull request {number} has")))
        };
        let count = || async { self.send(Method::GET, self.repo_url(repo, &["pulls", &n, "reviews"], &page_query(1, 1))?, None).await };
        let before = total(&count().await?)?;
        let pages = before.div_ceil(per as u64).max(1);
        if pages > MAX_REVIEW_PAGES as u64 {
            return Err(ForgeError::TooMany(format!("pull request {number} has more reviews than roll reads ({before})")));
        }
        let mut read: Vec<Vec<api::Review>> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for page in (1..=pages as u32).rev() {
            let answer = self.send(Method::GET, self.repo_url(repo, &["pulls", &n, "reviews"], &page_query(page, per as usize))?, None).await?;
            let items: Vec<api::Review> = answer.json()?;
            if items.len() > per as usize {
                return Err(ForgeError::Incomplete(format!("the host served more than {per} reviews a page")));
            }
            if items.iter().any(|r| !seen.insert(r.id)) {
                return Err(moved("one was read twice"));
            }
            read.push(items);
        }
        if total(&count().await?)? != before {
            return Err(moved("the count changed"));
        }
        Ok((before, read.into_iter().rev().flatten().collect()))
    }

    /// A review that only comments, holding one comment on `line` of `path`: its id.
    #[allow(clippy::too_many_arguments)]
    async fn line_review(&self, repo: &RepoPath, number: u64, head: &str, side: Side, line: u64, path: &str, body: &crate::body::Body) -> Result<u64> {
        let mut comment = json!({ "path": path, "body": body.render(HostKind::Gitea) });
        comment[if side == Side::Old { "old_position" } else { "new_position" }] = line.into();
        let url = self.repo_url(repo, &["pulls", &number.to_string(), "reviews"], &[])?;
        let made: api::Review = self.send(Method::POST, url, Some(&json!({ "event": "COMMENT", "body": "", "commit_id": head, "comments": [comment] }))).await?.json()?;
        Ok(made.id)
    }

    async fn pull(&self, repo: &RepoPath, number: u64) -> Result<PullRequest> {
        self.get(self.repo_url(repo, &["pulls", &number.to_string()], &[])?).await
    }
}

/// `owner/name`, both non-empty: the only shape a Gitea repository path has.
fn split(repo: &RepoPath) -> Result<(&str, &str)> {
    match repo.as_str().split_once('/') {
        Some((owner, name)) if !owner.is_empty() && !name.is_empty() && !name.contains('/') => Ok((owner, name)),
        _ => Err(ForgeError::Invalid(format!("not an owner/name repository path: {:?}", repo.as_str()))),
    }
}

/// A branch name as path segments: Gitea's branch routes take its slashes as they are.
fn branch_segments(branch: &str) -> Vec<&str> {
    branch.split('/').collect()
}

/// `since` as given, once it's known to be a time: the host answers a malformed one with a 422.
fn rfc3339(since: &str) -> Result<String> {
    chrono::DateTime::parse_from_rfc3339(since).map_err(|_| ForgeError::Invalid(format!("not an RFC 3339 time: {since:?}")))?;
    Ok(since.to_owned())
}

fn number(id: &str) -> Result<u64> {
    id.parse().map_err(|_| ForgeError::Invalid(format!("not a comment id: {id:?}")))
}

#[async_trait]
impl Forge for Client {
    fn kind(&self) -> HostKind {
        HostKind::Gitea
    }

    fn features(&self) -> Features {
        Features { issues: true, changes: true, hooks: true, statuses: true, listing: true }
    }

    /// By its path, or by the host's id (all digits: no path is), which reconcile and reconnecting
    /// ask by so a move to another owner is found.
    async fn repository(&self, repo: &RepoPath) -> Result<RemoteRepo> {
        let id = repo.as_str();
        if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) {
            return self.repository_by_id(id).await;
        }
        let r: Repository = self.get(self.repo_url(repo, &[], &[])?).await?;
        Ok(r.remote())
    }

    /// The repositories the token's account owns, collaborates on or reaches through its
    /// organizations' teams, most recently updated first when searching.
    async fn repositories(&self, page: PageRequest) -> Result<Page<RemoteRepo>> {
        let (n, limit) = page_of(&page)?;
        let mut query = page_query(n, limit).to_vec();
        let search = page.search.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let (answer, repos) = match search {
            None => {
                let answer = self.send(Method::GET, self.url(&["user", "repos"], &query), None).await?;
                let repos: Vec<Repository> = answer.json()?;
                (answer, repos)
            }
            Some(q) => {
                // Without `uid` a search spans every public repository on the instance.
                let me = self.me().await?;
                query.extend([("q", q.to_owned()), ("uid", me.id.to_string()), ("sort", "updated".into()), ("order", "desc".into())]);
                let answer = self.send(Method::GET, self.url(&["repos", "search"], &query), None).await?;
                let results: SearchResults = answer.json()?;
                (answer, results.data)
            }
        };
        let got = repos.len();
        let items: Vec<RemoteRepo> = repos.into_iter().take(limit).map(Repository::remote).collect();
        let next = self.has_next(&answer.headers, got, limit).then(|| (n + 1).to_string());
        Ok(Page { items, next })
    }

    /// The token itself, as the password; the name is ignored by both products (checked against
    /// Gitea 28.4 and Forgejo 17), so no call is spent finding the account's.
    async fn git_credentials(&self, _repo: &RepoPath) -> Result<Option<GitCredentials>> {
        Ok(Some(GitCredentials { username: "roll".into(), password: self.token.clone() }))
    }

    async fn change(&self, repo: &RepoPath, number: u64) -> Result<ChangeDraft> {
        Client::change(self, repo, number).await
    }

    async fn branch_protected(&self, repo: &RepoPath, branch: &str) -> Result<Option<bool>> {
        let mut rest = vec!["branches"];
        rest.extend(branch_segments(branch));
        let b: Branch = self.get(self.repo_url(repo, &rest, &[])?).await?;
        Ok(Some(b.protected))
    }

    /// Needs the token's account to administer the repository: others may ask only about
    /// themselves (403). An account that doesn't exist can't push.
    async fn can_push(&self, repo: &RepoPath, user: &str) -> Result<bool> {
        match self.get::<Permission>(self.repo_url(repo, &["collaborators", user, "permission"], &[])?).await {
            Ok(p) => Ok(p.can_push()),
            Err(ForgeError::NotFound) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// The token's account, and which product the instance is: Forgejo answers its own
    /// `/api/forgejo/v1/version`, Gitea doesn't (any failure leaves it unsaid).
    async fn whoami(&self) -> Result<crate::forge::Me> {
        let me = self.me().await?;
        if me.login.is_empty() {
            return Err(ForgeError::Invalid("the host's /user has no login".into()));
        }
        let mut forgejo = self.api.clone();
        let built = forgejo.path_segments_mut().map(|mut p| {
            p.pop_if_empty().pop().pop().extend(["api", "forgejo", "v1", "version"]);
        });
        let product = match built {
            Ok(()) => match self.send(Method::GET, forgejo, None).await {
                Ok(_) => Some("forgejo"),
                Err(ForgeError::NotFound) => Some("gitea"),
                Err(_) => None,
            },
            Err(()) => None,
        };
        Ok(crate::forge::Me { name: me.login.clone(), id: (me.id > 0).then(|| me.id.to_string()), product: product.map(str::to_string), bot: false })
    }

    async fn ensure_hook(&self, repo: &RepoPath, hook: &HookSpec) -> Result<String> {
        let config = json!({"url": hook.url, "content_type": "json", "secret": hook.secret.expose()});
        let settings = json!({"config": config, "events": HOOK_EVENTS, "branch_filter": "*", "active": true});
        let mut page = 1;
        let existing = loop {
            let answer = self.send(Method::GET, self.repo_url(repo, &["hooks"], &page_query(page, 50))?, None).await?;
            let hooks: Vec<Hook> = answer.json()?;
            if let Some(h) = hooks.iter().find(|h| h.url() == Some(hook.url.as_str())) {
                break Some(h.id);
            }
            if page >= MAX_HOOK_PAGES || !self.has_next(&answer.headers, hooks.len(), 50) {
                break None;
            }
            page += 1;
        };
        let id = match existing {
            Some(id) => {
                self.send(Method::PATCH, self.repo_url(repo, &["hooks", &id.to_string()], &[])?, Some(&settings)).await?;
                id
            }
            None => {
                // `gitea`, not `forgejo`: Forgejo accepts both and sends its own headers either way.
                let mut create = settings;
                create["type"] = json!("gitea");
                let made: Hook = self.send(Method::POST, self.repo_url(repo, &["hooks"], &[])?, Some(&create)).await?.json()?;
                made.id
            }
        };
        Ok(id.to_string())
    }

    async fn remove_hook(&self, repo: &RepoPath, id: &str) -> Result<()> {
        let id = number(id)?;
        match self.send(Method::DELETE, self.repo_url(repo, &["hooks", &id.to_string()], &[])?, None).await {
            Ok(_) | Err(ForgeError::NotFound) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Forgejo lists oldest update first. Gitea ignores `sort` on this list and answers newest
    /// created first, so there a caller walks every page before moving `since` on.
    async fn issues(&self, repo: &RepoPath, since: Option<&str>, page: PageRequest) -> Result<Page<WorkItemDraft>> {
        let (n, limit) = page_of(&page)?;
        let answer = self.send(Method::GET, self.issues_url(repo, "issues", since, n, limit)?, None).await?;
        let issues: Vec<Issue> = answer.json()?;
        let got = issues.len();
        // `type=issues` already leaves pull requests out; an older instance might not.
        let items = issues.into_iter().take(limit).filter(|i| !i.is_pull()).map(Issue::draft).collect();
        let next = self.has_next(&answer.headers, got, limit).then(|| (n + 1).to_string());
        Ok(Page { items, next })
    }

    /// Without `since`: every pull request, oldest update first. With it: the pull list can't
    /// filter by update, so the issues list (which can) names the pull requests updated since,
    /// in the same order as [`Forge::issues`], and each is read on its own.
    async fn changes(&self, repo: &RepoPath, since: Option<&str>, page: PageRequest) -> Result<Page<ChangeDraft>> {
        let (n, limit) = page_of(&page)?;
        if since.is_none() {
            let query = [("state", "all".to_owned()), ("sort", "leastupdate".to_owned())];
            let mut query = query.to_vec();
            query.extend(page_query(n, limit));
            let answer = self.send(Method::GET, self.repo_url(repo, &["pulls"], &query)?, None).await?;
            // The list has `null` for a pull request it couldn't load.
            let pulls: Vec<Option<PullRequest>> = answer.json()?;
            let got = pulls.len();
            let items = pulls.into_iter().take(limit).flatten().map(PullRequest::draft).collect();
            let next = self.has_next(&answer.headers, got, limit).then(|| (n + 1).to_string());
            return Ok(Page { items, next });
        }
        let answer = self.send(Method::GET, self.issues_url(repo, "pulls", since, n, limit)?, None).await?;
        let listed: Vec<Issue> = answer.json()?;
        let got = listed.len();
        let mut items = Vec::new();
        for issue in listed.into_iter().take(limit).filter(Issue::is_pull) {
            match self.change(repo, issue.number).await {
                Ok(change) => items.push(change),
                // Deleted between the two calls.
                Err(ForgeError::NotFound) => {}
                Err(e) => return Err(e),
            }
        }
        let next = self.has_next(&answer.headers, got, limit).then(|| (n + 1).to_string());
        Ok(Page { items, next })
    }

    /// Pull requests are issues here too: one comments API for both.
    async fn comment(&self, repo: &RepoPath, on: Thread, body: &crate::body::Body) -> Result<String> {
        let (Thread::Issue(n) | Thread::Change(n)) = on;
        let c: Comment = self.send(Method::POST, self.repo_url(repo, &["issues", &n.to_string(), "comments"], &[])?, Some(&json!({"body": body.render(HostKind::Gitea)}))).await?.json()?;
        Ok(c.id.to_string())
    }

    async fn edit_comment(&self, repo: &RepoPath, _on: Thread, id: &str, body: &crate::body::Body) -> Result<()> {
        let id = number(id)?;
        self.send(Method::PATCH, self.repo_url(repo, &["issues", "comments", &id.to_string()], &[])?, Some(&json!({"body": body.render(HostKind::Gitea)}))).await?;
        Ok(())
    }

    /// A review holding one line comment. The host has no thread id or reply call: a later
    /// comment on the same lines joins the conversation there, so the thread is named by its lines
    /// (`<side>:<line>:<path>`).
    async fn start_thread(&self, repo: &RepoPath, number: u64, head: &str, at: &Position, body: &crate::body::Body) -> Result<String> {
        self.line_review(repo, number, head, at.side, at.line, &at.path, body).await?;
        Ok(format!("{}:{}:{}", if at.side == Side::Old { "old" } else { "new" }, at.line, at.path))
    }

    async fn reply(&self, repo: &RepoPath, number: u64, thread: &str, body: &crate::body::Body) -> Result<String> {
        let bad = || ForgeError::Invalid(format!("{thread:?} isn't a thread roll started here"));
        let mut parts = thread.splitn(3, ':');
        let (Some(side), Some(line), Some(path)) = (parts.next(), parts.next(), parts.next()) else { return Err(bad()) };
        let side = if side == "old" { Side::Old } else { Side::New };
        let line: u64 = line.parse().map_err(|_| bad())?;
        let pr = self.pull(repo, number).await?;
        let review = self.line_review(repo, number, &pr.head.sha, side, line, path, body).await?;
        Ok(review.to_string())
    }

    /// The host's review: approved or changes requested (the newest counts), a review of its own
    /// whose id is answered. Neither any more: each review `given` is dismissed by its id (the host
    /// has no other taking back, and it needs the token to administer the repository, as the hook
    /// does). Never by finding them in the list: past [`MAX_REVIEW_PAGES`] it can't be read, and
    /// roll's approval couldn't be taken back. With none `given` (verdicts from before roll kept
    /// the ids), a request for changes as roll takes them all back and is dismissed in turn, which
    /// leaves "roll requested changes", dismissed, on the pull request. One already dismissed is
    /// dismissed again (the host
    /// answers it as done) and one deleted is gone once the pull request answers for this token,
    /// so a retry after a partial failure is safe.
    async fn set_verdict(&self, repo: &RepoPath, number: u64, head: &str, verdict: Verdict, body: &crate::body::Body, given: &[String]) -> Result<crate::forge::Placed> {
        let n = number.to_string();
        let event = match verdict {
            Verdict::Approve => "APPROVED",
            Verdict::RequestChanges => "REQUEST_CHANGES",
            Verdict::Comment => {
                // Verdicts given before roll kept their ids (it calls this only when one stands):
                // a request for changes as roll dismisses every older approval and request for
                // changes of roll's account in its own transaction (`CreateReview`), then it's
                // dismissed by the id it was given. Never through the list, which may not read.
                let made: String;
                let given = if given.is_empty() {
                    let url = self.repo_url(repo, &["pulls", &n, "reviews"], &[])?;
                    let text = crate::body::Body::new().roll("roll took back its earlier verdict here.").render(HostKind::Gitea);
                    let rv: api::Review = self.send(Method::POST, url, Some(&json!({ "event": "REQUEST_CHANGES", "body": text, "commit_id": head }))).await?.json()?;
                    made = rv.id.to_string();
                    std::slice::from_ref(&made)
                } else {
                    given
                };
                for id in given {
                    let id = id.parse::<u64>().map_err(|_| ForgeError::Invalid(format!("not a review id: {id:?}")))?;
                    let url = self.repo_url(repo, &["pulls", &n, "reviews", &id.to_string(), "dismissals"], &[])?;
                    match self.send(Method::POST, url, Some(&json!({ "message": "taken back in roll" }))).await {
                        Ok(_) => {}
                        // Gone only if the pull request is there for this token: a 404 is also
                        // what a repository or pull request roll lost access to answers.
                        Err(ForgeError::NotFound) => {
                            self.pull(repo, number).await?;
                        }
                        Err(e) => return Err(e),
                    }
                }
                return Ok(crate::forge::Placed::default());
            }
        };
        let url = self.repo_url(repo, &["pulls", &n, "reviews"], &[])?;
        let made: api::Review = self.send(Method::POST, url, Some(&json!({ "event": event, "body": body.render(HostKind::Gitea), "commit_id": head }))).await?.json()?;
        Ok(crate::forge::Placed { kept_body: true, review: Some(made.id.to_string()) })
    }

    /// The newest deciding review of each person, from the pull request's reviews (dismissed ones
    /// decide nothing); the host sends no webhook for a dismissal. A person is their account's id,
    /// never their login: a rename splits nobody, and the login said is the one the read gave.
    /// The ghost user (deleted accounts, id -1) is nobody.
    async fn reviews(&self, repo: &RepoPath, number: u64) -> Result<Vec<crate::event::ReviewDraft>> {
        let all = self.all_reviews(repo, number).await?;
        let mut out: Vec<crate::event::ReviewDraft> = Vec::new();
        for rv in all {
            let verdict = match rv.state.as_str() {
                "APPROVED" if !rv.dismissed => Verdict::Approve,
                "REQUEST_CHANGES" if !rv.dismissed => Verdict::RequestChanges,
                "APPROVED" | "REQUEST_CHANGES" => Verdict::Comment,
                _ => continue,
            };
            let Some(user) = rv.user.filter(|u| u.id > 0 && !u.login.is_empty()) else { continue };
            let draft = crate::event::ReviewDraft {
                change: number,
                id: format!("verdict:{}", user.id),
                author: Some(user.login.clone()),
                author_id: Some(user.id.to_string()),
                verdict,
                body: rv.body,
                outside: true,
                head: rv.commit_id.filter(|s| !s.is_empty()),
                url: None,
            };
            // Oldest first: a person's later review replaces their earlier one.
            out.retain(|d| d.author_id != draft.author_id);
            out.push(draft);
        }
        Ok(out)
    }

    async fn set_issue_state(&self, repo: &RepoPath, number: u64, state: DraftState) -> Result<()> {
        let state = if state == DraftState::Open { "open" } else { "closed" };
        self.send(Method::PATCH, self.repo_url(repo, &["issues", &number.to_string()], &[])?, Some(&json!({"state": state}))).await?;
        Ok(())
    }

    async fn close_change(&self, repo: &RepoPath, number: u64) -> Result<()> {
        let url = self.repo_url(repo, &["pulls", &number.to_string()], &[])?;
        match self.send(Method::PATCH, url, Some(&json!({"state": "closed"}))).await {
            Ok(_) => Ok(()),
            // Already merged (or closed) on the host: nothing left to close.
            Err(e @ ForgeError::Refused { .. }) => match self.pull(repo, number).await {
                Ok(pr) if pr.merged || pr.state == "closed" => Ok(()),
                _ => Err(e),
            },
            Err(e) => Err(e),
        }
    }

    /// Drafts are a title prefix on these hosts. Asking twice returns the one already open.
    async fn open_change(&self, repo: &RepoPath, new: &NewChange) -> Result<ChangeDraft> {
        let title = if new.draft && !api::wip_title(&new.title) { format!("WIP: {}", new.title) } else { new.title.clone() };
        let body = json!({"title": title, "body": new.body.render(HostKind::Gitea), "head": new.head, "base": new.base});
        match self.send(Method::POST, self.repo_url(repo, &["pulls"], &[])?, Some(&body)).await {
            Ok(answer) => Ok(answer.json::<PullRequest>()?.draft()),
            // "pull request already exists for these targets"
            Err(ForgeError::Refused { status: 409, message }) => {
                let mut rest = vec!["pulls"];
                rest.extend(branch_segments(&new.base));
                rest.extend(branch_segments(&new.head));
                match self.get::<PullRequest>(self.repo_url(repo, &rest, &[])?).await {
                    Ok(pr) if pr.state == "open" => Ok(pr.draft()),
                    _ => Err(ForgeError::Refused { status: 409, message }),
                }
            }
            Err(e) => Err(e),
        }
    }

    async fn set_status(&self, repo: &RepoPath, sha: &str, status: &CommitStatus) -> Result<()> {
        let state = match status.state {
            CommitState::Pending => "pending",
            CommitState::Success => "success",
            CommitState::Failure => "failure",
            CommitState::Error => "error",
        };
        let body = json!({
            "context": status.context,
            "state": state,
            "description": status.description,
            "target_url": status.target_url.as_deref().unwrap_or(""),
        });
        self.send(Method::POST, self.repo_url(repo, &["statuses", sha], &[])?, Some(&body)).await?;
        Ok(())
    }
}

impl Client {
    /// The repository's issues list, of `kind` `issues` or `pulls`, open and closed, updated
    /// since `since`.
    fn issues_url(&self, repo: &RepoPath, kind: &str, since: Option<&str>, n: u32, limit: usize) -> Result<Url> {
        let mut query = vec![("state", "all".to_owned()), ("type", kind.to_owned()), ("sort", "leastupdate".to_owned())];
        if let Some(since) = since {
            query.push(("since", rfc3339(since)?));
        }
        query.extend(page_query(n, limit));
        self.repo_url(repo, &["issues"], &query)
    }
}
