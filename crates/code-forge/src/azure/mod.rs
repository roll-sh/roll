//! Azure DevOps Services (Azure Repos), REST 7.1 (docs/code/hosts/azure.md).
//!
//! One [`Client`] is one organization: its base URL (`https://dev.azure.com/<organization>`, or
//! the older `https://<organization>.visualstudio.com`) and a credential, a personal access token
//! or a Microsoft Entra access token. A repository's [`RepoPath`] is
//! `<organization>/<project>/<repository>`, the organization being the connection's own: a path
//! naming another organization is [`ForgeError::NotFound`] here.
//!
//! What Azure can't answer stays unanswered rather than guessed: who can push (permissions are
//! ACLs on security namespaces, evaluated only for the caller), so every author is outside; and
//! issues, which live in Azure Boards per project rather than per repository (the doc says what
//! turning them on would take). Webhooks are service hook subscriptions (`hooks.rs`).

mod hooks;
mod wire;

pub use hooks::{delivery, delivery_id, parse, parse_all, repository_id, verify, Delivery, HOOK_USER, PARSE_HEADERS};

use crate::draft::ChangeDraft;
use crate::error::ForgeError;
use crate::forge::{
    CommitState, CommitStatus, Features, Forge, GitCredentials, HookSpec, HostKind, NewChange, Page, PageRequest, Position, RemoteRepo, RepoPath,
    Secret, Side, Thread, Verdict,
};
use crate::{MAX_BODY, MAX_PAGE, Result};
use async_trait::async_trait;
use base64::Engine as _;
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::time::Duration;
use url::Url;
use wire::{List, PullRequest, Repo};

const API_VERSION: &str = "7.1";
/// The most pages one call follows on its own (branch policies, the open pull requests a status
/// goes to): past it the answer is "unknown" rather than a long walk.
const MAX_WALK: usize = 10;
/// Azure refuses longer pull request descriptions and titles.
const MAX_DESCRIPTION: usize = 4000;
const MAX_TITLE: usize = 400;
/// What Azure's pull request list cuts descriptions to: a description this long is read whole.
const LISTED_DESCRIPTION: usize = 400;
/// The genre roll's statuses carry: Azure shows them as `roll/<name>`.
const GENRE: &str = "roll";

/// How roll signs in to the organization.
#[derive(Clone, Debug)]
pub enum Credential {
    /// A personal access token, sent as HTTP Basic with an empty username.
    Pat(Secret),
    /// A Microsoft Entra access token for Azure DevOps (resource
    /// `499b84ac-1321-427f-aa17-267ca6975798`), sent as a bearer token. It lasts about an hour:
    /// the caller mints a fresh one and makes a new client.
    Entra(Secret),
}

pub struct Client {
    http: reqwest::Client,
    /// The organization's base URL, without a trailing slash.
    base: Url,
    organization: String,
    credential: Credential,
}

impl std::fmt::Debug for Client {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("azure::Client").field("base", &self.base.as_str()).field("credential", &self.credential).finish()
    }
}

/// A connection's repository: its project and name, as Azure takes them in paths (the name works
/// wherever the API asks for a repository id).
struct At<'a> {
    project: &'a str,
    repo: &'a str,
}

impl Client {
    /// `http` is the caller's (public addresses only, no redirects). `base` is the organization's
    /// URL: `https://dev.azure.com/<organization>` or `https://<organization>.visualstudio.com`.
    pub fn new(http: reqwest::Client, base: &str, credential: Credential) -> Result<Client> {
        let bad = |why: &str| ForgeError::Invalid(format!("an Azure DevOps base URL {why}"));
        let mut base = Url::parse(base.trim()).map_err(|_| bad("must be a URL"))?;
        if !matches!(base.scheme(), "https" | "http") || base.cannot_be_a_base() {
            return Err(bad("must be an http(s) URL"));
        }
        if !base.username().is_empty() || base.password().is_some() || base.query().is_some() || base.fragment().is_some() {
            return Err(bad("carries no credentials, query or fragment"));
        }
        if let Ok(mut p) = base.path_segments_mut() {
            p.pop_if_empty();
        }
        let organization = wire::organization_of(&base).ok_or_else(|| bad("names the organization (https://dev.azure.com/<organization>)"))?;
        Ok(Client { http, base, organization, credential })
    }

    pub fn organization(&self) -> &str {
        &self.organization
    }

    fn at<'a>(&self, repo: &'a RepoPath) -> Result<At<'a>> {
        let mut parts = repo.as_str().split('/');
        let (Some(org), Some(project), Some(name), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
            return Err(ForgeError::Invalid(format!("an Azure DevOps repository is organization/project/repository, not {:?}", repo.as_str())));
        };
        if org.is_empty() || project.is_empty() || name.is_empty() {
            return Err(ForgeError::Invalid("an Azure DevOps repository path has an empty part".into()));
        }
        // Organization names are case-insensitive. Another organization is another connection's.
        if !org.eq_ignore_ascii_case(&self.organization) {
            return Err(ForgeError::NotFound);
        }
        Ok(At { project, repo: name })
    }

    /// `<base>/<segments…>?<query>&api-version=7.1`. Segments are percent-encoded one by one, so
    /// a name can't step into another path.
    fn url(&self, segments: &[&str], query: &[(&str, &str)]) -> Url {
        let mut u = self.base.clone();
        if let Ok(mut p) = u.path_segments_mut() {
            p.extend(segments);
        }
        {
            let mut q = u.query_pairs_mut();
            for (k, v) in query {
                q.append_pair(k, v);
            }
            q.append_pair("api-version", API_VERSION);
        }
        u
    }

    fn repo_url(&self, at: &At<'_>, rest: &[&str], query: &[(&str, &str)]) -> Url {
        let mut segs = vec![at.project, "_apis", "git", "repositories", at.repo];
        segs.extend_from_slice(rest);
        self.url(&segs, query)
    }

    fn web(&self, project: &str, repo: &str) -> String {
        wire::repo_url(&self.base, project, repo)
    }

    fn auth(&self) -> String {
        match &self.credential {
            Credential::Pat(t) => format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!(":{}", t.expose()))),
            Credential::Entra(t) => format!("Bearer {}", t.expose()),
        }
    }

    /// One request, its answer sorted by what the caller does next. Returns the body and the
    /// `x-ms-continuationtoken` header.
    async fn send(&self, method: Method, url: Url, body: Option<&Value>) -> Result<(bytes::Bytes, Option<String>)> {
        // Only ever this organization's host: every URL here is built from the base.
        debug_assert_eq!(url.host_str(), self.base.host_str());
        let mut req = self.http.request(method, url).header(reqwest::header::ACCEPT, "application/json").header(reqwest::header::AUTHORIZATION, self.auth());
        if let Some(body) = body {
            req = req.json(body);
        }
        // reqwest's errors name the URL, never a header: the token stays out of them.
        let res = req.send().await.map_err(|e| ForgeError::Transient(format!("Azure DevOps: {}", e.without_url())))?;
        let status = res.status();
        // A refused or expired credential can get a sign-in page instead of a 401: a 203, or a
        // redirect (which the caller's client doesn't follow).
        if status == StatusCode::NON_AUTHORITATIVE_INFORMATION || status.is_redirection() {
            return Err(ForgeError::Unauthorized);
        }
        let retry_after = res.headers().get(reqwest::header::RETRY_AFTER).and_then(|v| v.to_str().ok()).and_then(|s| s.trim().parse().ok()).map(Duration::from_secs);
        let continuation = res.headers().get("x-ms-continuationtoken").and_then(|v| v.to_str().ok()).map(str::to_owned);
        let html = res.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).is_some_and(|c| c.starts_with("text/html"));
        let bytes = read_capped(res).await?;
        match status {
            s if s.is_success() => {
                if html {
                    return Err(ForgeError::Unauthorized);
                }
                Ok((bytes, continuation))
            }
            StatusCode::UNAUTHORIZED => Err(ForgeError::Unauthorized),
            StatusCode::NOT_FOUND => Err(ForgeError::NotFound),
            StatusCode::TOO_MANY_REQUESTS => Err(ForgeError::RateLimited { retry_after }),
            s if s.is_server_error() => Err(ForgeError::Transient(format!("Azure DevOps answered {}", s.as_u16()))),
            s => Err(ForgeError::Refused { status: s.as_u16(), message: error_message(&bytes) }),
        }
    }

    async fn get<T: DeserializeOwned>(&self, url: Url) -> Result<T> {
        let (body, _) = self.send(Method::GET, url, None).await?;
        decode(&body)
    }

    async fn send_json<T: DeserializeOwned>(&self, method: Method, url: Url, body: &Value) -> Result<T> {
        let (body, _) = self.send(method, url, Some(body)).await?;
        decode(&body)
    }

    /// Who the credentials are, from the organization's connection data (a preview resource, so
    /// no `api-version`).
    async fn connection_data(&self) -> Result<Value> {
        let mut url = self.base.clone();
        if let Ok(mut p) = url.path_segments_mut() {
            p.pop_if_empty().extend(["_apis", "connectionData"]);
        }
        self.get(url).await
    }

    async fn pull_request(&self, at: &At<'_>, number: u64) -> Result<PullRequest> {
        self.get(self.repo_url(at, &["pullrequests", &number.to_string()], &[])).await
    }

    /// One pull request read in full: its whole description (lists cut it to 400 characters),
    /// both commit ids, and its fork.
    pub async fn change(&self, repo: &RepoPath, number: u64) -> Result<ChangeDraft> {
        let at = self.at(repo)?;
        Ok(self.draft(&self.pull_request(&at, number).await?))
    }

    fn draft(&self, pr: &PullRequest) -> ChangeDraft {
        let repo = pr.repository.as_ref();
        let web = repo.map(|r| self.web(r.project_name(), &r.name));
        // Forks stay inside the organization: built from the connection's base, never from a URL
        // in the answer, since the caller fetches it with the connection's credentials.
        let fork = |f: &Repo| (format!("{}/{}/{}", self.organization, f.project_name(), f.name), Some(self.web(f.project_name(), &f.name)));
        wire::change_draft(pr, &wire::Place { web: web.as_deref(), fork: &fork })
    }

    fn remote(&self, r: &Repo) -> RemoteRepo {
        let web = self.web(r.project_name(), &r.name);
        RemoteRepo {
            id: r.id.clone(),
            path: RepoPath(format!("{}/{}/{}", self.organization, r.project_name(), r.name)),
            description: None,
            default_branch: r.default_branch.as_deref().map(|b| wire::branch_name(b).to_owned()),
            private: r.private(),
            clone_url: web.clone(),
            web_url: web,
            can_push: None,
            archived: r.is_disabled,
        }
    }

    /// The subscriptions on this repository that deliver `event` to `url`.
    async fn subscriptions(&self, event: &str, repo_id: &str, url: &str) -> Result<Vec<String>> {
        let list: List<Value> = self
            .get(self.url(
                &["_apis", "hooks", "subscriptions"],
                &[("publisherId", "tfs"), ("eventType", event), ("consumerId", "webHooks"), ("consumerActionId", "httpRequest")],
            ))
            .await?;
        Ok(list
            .value
            .iter()
            .filter(|s| s["publisherInputs"]["repository"].as_str().is_some_and(|r| r.eq_ignore_ascii_case(repo_id)) && s["consumerInputs"]["url"] == url)
            .filter_map(|s| s["id"].as_str().map(str::to_owned))
            .collect())
    }

    /// Post a pull request status to every open pull request whose head is `sha`, on the
    /// iteration that pushed it (an iteration-less status would outlive the next push).
    async fn pull_request_statuses(&self, at: &At<'_>, sha: &str, body: &Value) -> Result<()> {
        let mut skip = 0;
        for _ in 0..MAX_WALK {
            let (top, skip_s) = (MAX_PAGE.to_string(), skip.to_string());
            let list: List<PullRequest> =
                self.get(self.repo_url(at, &["pullrequests"], &[("searchCriteria.status", "active"), ("$top", &top), ("$skip", &skip_s)])).await?;
            let n = list.value.len();
            for pr in list.value.into_iter().take(MAX_PAGE) {
                if pr.last_merge_source_commit.as_ref().is_none_or(|c| !c.commit_id.eq_ignore_ascii_case(sha)) {
                    continue;
                }
                let number = pr.pull_request_id.to_string();
                let iterations: List<Value> = self.get(self.repo_url(at, &["pullRequests", &number, "iterations"], &[])).await?;
                let iteration = iterations
                    .value
                    .iter()
                    .filter(|i| i["sourceRefCommit"]["commitId"].as_str().is_some_and(|c| c.eq_ignore_ascii_case(sha)))
                    .filter_map(|i| i["id"].as_u64())
                    .max();
                let Some(iteration) = iteration else { continue };
                let mut body = body.clone();
                body["iterationId"] = json!(iteration);
                self.send(Method::POST, self.repo_url(at, &["pullRequests", &number, "statuses"], &[]), Some(&body)).await?;
            }
            if n < MAX_PAGE {
                break;
            }
            skip += MAX_PAGE;
        }
        Ok(())
    }
}

/// A comment's id as roll keeps it: Azure's comments are numbered within a thread, so the thread
/// comes too (`<thread>.<comment>`).
/// The id of the identity the credentials are, from the organization's connection data: a GUID,
/// what votes go by and what a token's account is told by.
fn identity_id(data: &Value) -> Option<String> {
    let id = data["authenticatedUser"]["id"].as_str()?;
    (!id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')).then(|| id.to_ascii_lowercase())
}

fn comment_id(thread: u64, comment: u64) -> String {
    format!("{thread}.{comment}")
}

fn parse_comment_id(id: &str) -> Result<(u64, u64)> {
    id.split_once('.')
        .and_then(|(t, c)| Some((t.parse().ok()?, c.parse().ok()?)))
        .ok_or_else(|| ForgeError::Invalid(format!("an Azure DevOps comment id is <thread>.<comment>, not {id:?}")))
}

fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T> {
    serde_json::from_slice(body).map_err(|e| {
        // A sign-in page answered with a 200 is still a sign-in page.
        if body.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'<') {
            ForgeError::Unauthorized
        } else {
            ForgeError::Invalid(format!("Azure DevOps answer: {e}"))
        }
    })
}

/// Azure's error answers carry `message` (`TF401019: …`).
fn error_message(body: &[u8]) -> String {
    let message = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v["message"].as_str().map(str::to_owned))
        .unwrap_or_else(|| String::from_utf8_lossy(&body[..body.len().min(300)]).into_owned());
    message.chars().take(300).collect()
}

async fn read_capped(mut res: reqwest::Response) -> Result<bytes::Bytes> {
    let too_big = || ForgeError::Invalid(format!("an Azure DevOps answer over {MAX_BODY} bytes"));
    if res.content_length().is_some_and(|n| n > MAX_BODY as u64) {
        return Err(too_big());
    }
    let mut out = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|e| ForgeError::Transient(format!("Azure DevOps: {}", e.without_url())))? {
        if out.len() + chunk.len() > MAX_BODY {
            return Err(too_big());
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out.into())
}

fn limit(page: &PageRequest) -> usize {
    match page.limit {
        0 => MAX_PAGE,
        n => n.min(MAX_PAGE),
    }
}

/// `<phase>:<skip>`, the cursor [`Forge::changes`] hands out.
fn parse_cursor(cursor: &str) -> Result<(&str, usize)> {
    cursor
        .split_once(':')
        .and_then(|(phase, skip)| Some((phase, skip.parse().ok().filter(|n: &usize| *n <= 1_000_000)?)))
        .filter(|(phase, _)| matches!(*phase, "all" | "active" | "closed"))
        .ok_or_else(|| ForgeError::Invalid("not a cursor this connection gave".into()))
}

fn truncate(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        None => s.to_owned(),
        Some((i, _)) => {
            let cut = s[..i].char_indices().nth_back(0).map_or(0, |(j, _)| j);
            format!("{}…", &s[..cut])
        }
    }
}

#[async_trait]
impl Forge for Client {
    fn kind(&self) -> HostKind {
        HostKind::Azure
    }

    fn features(&self) -> Features {
        Features { issues: false, changes: true, hooks: true, statuses: true, listing: true }
    }

    async fn repository(&self, repo: &RepoPath) -> Result<RemoteRepo> {
        let at = self.at(repo)?;
        let r: Repo = self.get(self.repo_url(&at, &[], &[])).await?;
        Ok(self.remote(&r))
    }

    /// Every repository in the organization, across its projects, in one answer (Azure doesn't
    /// page it): sorted by path and cut into pages here.
    async fn repositories(&self, page: PageRequest) -> Result<Page<RemoteRepo>> {
        let skip = match page.cursor.as_deref() {
            None => 0,
            Some(c) => c.parse::<usize>().map_err(|_| ForgeError::Invalid("not a cursor this connection gave".into()))?,
        };
        let list: List<Repo> = self.get(self.url(&["_apis", "git", "repositories"], &[])).await?;
        let needle = page.search.as_deref().map(str::to_lowercase);
        let mut all: Vec<RemoteRepo> =
            list.value.iter().map(|r| self.remote(r)).filter(|r| needle.as_deref().is_none_or(|n| r.path.as_str().to_lowercase().contains(n))).collect();
        all.sort_by_cached_key(|r| r.path.as_str().to_lowercase());
        let n = limit(&page);
        let next = (all.len() > skip + n).then(|| (skip + n).to_string());
        Ok(Page { items: all.into_iter().skip(skip).take(n).collect(), next })
    }

    /// HTTP Basic for git over HTTPS. A PAT goes as the password with any username; so does an
    /// Entra token (Azure Repos takes one as the Basic password, as Git Credential Manager sends
    /// it), so it never needs a header of its own.
    async fn git_credentials(&self, repo: &RepoPath) -> Result<Option<GitCredentials>> {
        self.at(repo)?;
        let password = match &self.credential {
            Credential::Pat(t) | Credential::Entra(t) => t.clone(),
        };
        Ok(Some(GitCredentials { username: HOOK_USER.into(), password }))
    }

    async fn change(&self, repo: &RepoPath, number: u64) -> Result<ChangeDraft> {
        Client::change(self, repo, number).await
    }

    /// The unique name (`someone@contoso.com`) comments carry as their author, and the identity's
    /// id, which a tenant's admin can't hand to another account as they can the name. Comment
    /// events name authors by unique name only (no `author_id`), so roll's own comments are still
    /// told by the name; replacing the connection's token compares the id.
    async fn whoami(&self) -> Result<crate::forge::Me> {
        let data = self.connection_data().await?;
        let user = &data["authenticatedUser"];
        let name = user["properties"]["Account"]["$value"]
            .as_str()
            .or_else(|| user["providerDisplayName"].as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| ForgeError::Invalid("Azure DevOps' connection data has no user".into()))?;
        Ok(crate::forge::Me { name, id: identity_id(&data), product: None, bot: false })
    }

    /// Protected when a required (blocking) branch policy applies to it: Azure then takes changes
    /// to it only through pull requests. Repository-wide push policies (file size, path length)
    /// don't count: they name no branch.
    async fn branch_protected(&self, repo: &RepoPath, branch: &str) -> Result<Option<bool>> {
        let at = self.at(repo)?;
        let r: Repo = self.get(self.repo_url(&at, &[], &[])).await?;
        let ref_name = format!("refs/heads/{branch}");
        let mut continuation: Option<String> = None;
        for _ in 0..MAX_WALK {
            let mut query = vec![("repositoryId", r.id.as_str()), ("refName", ref_name.as_str())];
            if let Some(c) = continuation.as_deref() {
                query.push(("continuationToken", c));
            }
            let url = self.url(&[at.project, "_apis", "git", "policy", "configurations"], &query);
            let (body, next) = self.send(Method::GET, url, None).await?;
            let list: List<Value> = decode(&body)?;
            let required = list.value.iter().take(MAX_PAGE).any(|p| {
                p["isEnabled"] == true
                    && p["isDeleted"] != true
                    && p["isBlocking"] == true
                    && p["settings"]["scope"].as_array().is_some_and(|s| s.iter().any(|s| s["refName"].is_string()))
            });
            if required {
                return Ok(Some(true));
            }
            match next.filter(|c| !c.is_empty()) {
                Some(c) => continuation = Some(c),
                None => return Ok(Some(false)),
            }
        }
        Ok(None)
    }

    /// One subscription per event in [`hooks::EVENTS`], on this repository, each delivering to
    /// `hook.url` with Basic credentials `roll:<secret>`. The id is the subscriptions' ids joined
    /// with `,`, in that order. A second call finds them by event, repository and URL and puts
    /// the secret back (replacing duplicates it finds), so the same subscriptions stay.
    async fn ensure_hook(&self, repo: &RepoPath, hook: &HookSpec) -> Result<String> {
        let at = self.at(repo)?;
        let r: Repo = self.get(self.repo_url(&at, &[], &[])).await?;
        let project_id = r.project.as_ref().and_then(|p| p.id.clone()).ok_or_else(|| ForgeError::Invalid("the repository's answer has no project id".into()))?;
        let mut ids = Vec::new();
        for (event, version) in hooks::EVENTS {
            let mut publisher = json!({ "projectId": project_id, "repository": r.id });
            if event.starts_with("git.pullrequest") || event == "git.push" || event.starts_with("ms.vss-code") {
                publisher["branch"] = json!("");
            }
            let body = json!({
                "publisherId": "tfs",
                "eventType": event,
                "resourceVersion": version,
                "consumerId": "webHooks",
                "consumerActionId": "httpRequest",
                "publisherInputs": publisher,
                "consumerInputs": {
                    "url": hook.url,
                    "basicAuthUsername": HOOK_USER,
                    "basicAuthPassword": hook.secret.expose(),
                    "resourceDetailsToSend": "all",
                    "messagesToSend": "none",
                    "detailedMessagesToSend": "none",
                },
            });
            let existing = self.subscriptions(event, &r.id, &hook.url).await?;
            let id = match existing.split_first() {
                Some((keep, extra)) => {
                    let url = self.url(&["_apis", "hooks", "subscriptions", keep], &[]);
                    self.send(Method::PUT, url, Some(&body)).await?;
                    for id in extra {
                        self.remove_one(id).await?;
                    }
                    keep.clone()
                }
                None => {
                    let made: Value = self.send_json(Method::POST, self.url(&["_apis", "hooks", "subscriptions"], &[]), &body).await?;
                    made["id"].as_str().map(str::to_owned).ok_or_else(|| ForgeError::Invalid("a new subscription without an id".into()))?
                }
            };
            ids.push(id);
        }
        Ok(ids.join(","))
    }

    async fn remove_hook(&self, _repo: &RepoPath, id: &str) -> Result<()> {
        for one in id.split(',').filter(|s| !s.is_empty()) {
            self.remove_one(one).await?;
        }
        Ok(())
    }

    /// Pull requests, newest first (Azure's order; it can't sort by update). Without `since`:
    /// every one, any state. With it: every active one, then those closed since `since` (Azure
    /// filters by created or closed time, never by update). Paging by offset over newest-first
    /// lists can show one twice when new ones arrive, never skip one.
    async fn changes(&self, repo: &RepoPath, since: Option<&str>, page: PageRequest) -> Result<Page<ChangeDraft>> {
        let at = self.at(repo)?;
        let since = since
            .map(|s| chrono::DateTime::parse_from_rfc3339(s).map(|t| t.to_utc().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)))
            .transpose()
            .map_err(|_| ForgeError::Invalid("since is an RFC 3339 time".into()))?;
        let (phase, skip) = match page.cursor.as_deref() {
            Some(c) => parse_cursor(c)?,
            None if since.is_some() => ("active", 0),
            None => ("all", 0),
        };
        let n = limit(&page);
        let (top, skip_s) = (n.to_string(), skip.to_string());
        let mut query = vec![("$top", top.as_str()), ("$skip", skip_s.as_str())];
        match (phase, since.as_deref()) {
            ("closed", Some(t)) => query.extend([("searchCriteria.status", "all"), ("searchCriteria.queryTimeRangeType", "closed"), ("searchCriteria.minTime", t)]),
            ("closed", None) => return Err(ForgeError::Invalid("not a cursor this connection gave".into())),
            ("active", _) => query.push(("searchCriteria.status", "active")),
            _ => query.push(("searchCriteria.status", "all")),
        }
        let list: List<PullRequest> = self.get(self.repo_url(&at, &["pullrequests"], &query)).await?;
        let full = list.value.len() >= n;
        let mut items = Vec::new();
        for pr in list.value.into_iter().take(n) {
            // The list cuts descriptions to 400 characters: read a long one whole.
            let pr = if pr.description.as_deref().is_some_and(|d| d.chars().count() >= LISTED_DESCRIPTION) {
                self.pull_request(&at, pr.pull_request_id).await?
            } else {
                pr
            };
            items.push(self.draft(&pr));
        }
        let next = match phase {
            _ if full => Some(format!("{phase}:{}", skip + n)),
            "active" => Some("closed:0".to_owned()),
            _ => None,
        };
        Ok(Page { items, next })
    }

    /// A new thread holding one comment. Issues aren't connected (see the module doc).
    async fn comment(&self, repo: &RepoPath, on: Thread, body: &crate::body::Body) -> Result<String> {
        let Thread::Change(number) = on else {
            return Err(ForgeError::Unsupported { what: "issues", host: HostKind::Azure });
        };
        let at = self.at(repo)?;
        // No thread status: an active one would count against a "resolve all comments" policy.
        let made: Value = self
            .send_json(
                Method::POST,
                self.repo_url(&at, &["pullRequests", &number.to_string(), "threads"], &[]),
                &json!({ "comments": [{ "parentCommentId": 0, "content": body.render(HostKind::Azure), "commentType": "text" }] }),
            )
            .await?;
        let thread = made["id"].as_u64().ok_or_else(|| ForgeError::Invalid("a new thread without an id".into()))?;
        let comment = made["comments"][0]["id"].as_u64().unwrap_or(1);
        Ok(comment_id(thread, comment))
    }

    async fn edit_comment(&self, repo: &RepoPath, on: Thread, id: &str, body: &crate::body::Body) -> Result<()> {
        let Thread::Change(number) = on else {
            return Err(ForgeError::Unsupported { what: "issues", host: HostKind::Azure });
        };
        let at = self.at(repo)?;
        let (thread, comment) = parse_comment_id(id)?;
        let url = self.repo_url(&at, &["pullRequests", &number.to_string(), "threads", &thread.to_string(), "comments", &comment.to_string()], &[]);
        self.send(Method::PATCH, url, Some(&json!({ "content": body.render(HostKind::Azure) }))).await?;
        Ok(())
    }

    /// An active thread on lines of a file (`rightFile…` in the new version, `leftFile…` in the
    /// old): its id.
    async fn start_thread(&self, repo: &RepoPath, number: u64, _head: &str, at: &Position, body: &crate::body::Body) -> Result<String> {
        // Line 0 is a comment on the whole file: no lines to start at (the caller says it in the
        // conversation instead).
        if at.line == 0 {
            return Err(ForgeError::Unsupported { what: "comments on a whole file", host: HostKind::Azure });
        }
        let a = self.at(repo)?;
        let (start, end) = if at.side == Side::Old { ("leftFileStart", "leftFileEnd") } else { ("rightFileStart", "rightFileEnd") };
        let mut context = json!({ "filePath": format!("/{}", at.path.trim_start_matches('/')) });
        context[start] = json!({ "line": at.start_line.clamp(1, at.line), "offset": 1 });
        context[end] = json!({ "line": at.line, "offset": 1 });
        let made: Value = self
            .send_json(
                Method::POST,
                self.repo_url(&a, &["pullRequests", &number.to_string(), "threads"], &[]),
                &json!({ "comments": [{ "parentCommentId": 0, "content": body.render(HostKind::Azure), "commentType": "text" }], "status": "active", "threadContext": context }),
            )
            .await?;
        made["id"].as_u64().map(|id| id.to_string()).ok_or_else(|| ForgeError::Invalid("a new thread without an id".into()))
    }

    async fn reply(&self, repo: &RepoPath, number: u64, thread: &str, body: &crate::body::Body) -> Result<String> {
        let a = self.at(repo)?;
        let t: u64 = thread.parse().map_err(|_| ForgeError::Invalid(format!("{thread:?} isn't an Azure DevOps thread id")))?;
        let url = self.repo_url(&a, &["pullRequests", &number.to_string(), "threads", &t.to_string(), "comments"], &[]);
        let made: Value = self.send_json(Method::POST, url, &json!({ "parentCommentId": 1, "content": body.render(HostKind::Azure), "commentType": "text" })).await?;
        Ok(comment_id(t, made["id"].as_u64().unwrap_or(0)))
    }

    /// `fixed` when resolved, `active` again when not.
    async fn resolve_thread(&self, repo: &RepoPath, number: u64, thread: &str, resolved: bool) -> Result<()> {
        let a = self.at(repo)?;
        let t: u64 = thread.parse().map_err(|_| ForgeError::Invalid(format!("{thread:?} isn't an Azure DevOps thread id")))?;
        let url = self.repo_url(&a, &["pullRequests", &number.to_string(), "threads", &t.to_string()], &[]);
        self.send(Method::PATCH, url, Some(&json!({ "status": if resolved { "fixed" } else { "active" } }))).await?;
        Ok(())
    }

    /// The credentials' own vote: 10 approved, -5 waiting for the author (changes requested), 0
    /// none. Votes go by the identity's id, from the organization's connection data.
    /// Every reviewer's vote now, from the pull request itself.
    async fn reviews(&self, repo: &RepoPath, number: u64) -> Result<Vec<crate::event::ReviewDraft>> {
        let at = self.at(repo)?;
        Ok(hooks::votes(&self.pull_request(&at, number).await?))
    }

    async fn set_verdict(&self, repo: &RepoPath, number: u64, _head: &str, verdict: Verdict, _body: &crate::body::Body, _given: &[String]) -> Result<crate::forge::Placed> {
        let a = self.at(repo)?;
        let id = identity_id(&self.connection_data().await?).ok_or_else(|| ForgeError::Invalid("Azure DevOps' connection data has no user id".into()))?;
        let vote = match verdict {
            Verdict::Approve => 10,
            Verdict::RequestChanges => -5,
            Verdict::Comment => 0,
        };
        let url = self.repo_url(&a, &["pullRequests", &number.to_string(), "reviewers", &id], &[]);
        self.send(Method::PUT, url, Some(&json!({ "vote": vote }))).await?;
        Ok(crate::forge::Placed::default())
    }

    /// Abandon it. Abandoning an abandoned one is fine; a completed one stays completed.
    async fn close_change(&self, repo: &RepoPath, number: u64) -> Result<()> {
        let at = self.at(repo)?;
        let pr = self.pull_request(&at, number).await?;
        if pr.status.as_deref() != Some("active") {
            return Ok(());
        }
        let url = self.repo_url(&at, &["pullrequests", &number.to_string()], &[]);
        self.send(Method::PATCH, url, Some(&json!({ "status": "abandoned" }))).await?;
        Ok(())
    }

    /// Azure keeps a description to 4,000 characters and a title to 400: longer ones end in `…`.
    async fn open_change(&self, repo: &RepoPath, new: &NewChange) -> Result<ChangeDraft> {
        let at = self.at(repo)?;
        let body = json!({
            "sourceRefName": format!("refs/heads/{}", new.head),
            "targetRefName": format!("refs/heads/{}", new.base),
            "title": truncate(&new.title, MAX_TITLE),
            // roll's mark comes first, so a cut keeps it.
            "description": truncate(&new.body.render(HostKind::Azure), MAX_DESCRIPTION),
            "isDraft": new.draft,
        });
        let pr: PullRequest = self.send_json(Method::POST, self.repo_url(&at, &["pullrequests"], &[]), &body).await?;
        Ok(self.draft(&pr))
    }

    /// A commit status, and the same status on each open pull request whose head is `sha` (Azure
    /// shows and gates pull requests on their own statuses, not their commits'). The context's
    /// `roll/` prefix becomes the genre: `roll/test` is name `test`, genre `roll`.
    async fn set_status(&self, repo: &RepoPath, sha: &str, status: &CommitStatus) -> Result<()> {
        let at = self.at(repo)?;
        if sha.is_empty() || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(ForgeError::Invalid("a commit id is hex".into()));
        }
        let state = match status.state {
            CommitState::Pending => "pending",
            CommitState::Success => "succeeded",
            CommitState::Failure => "failed",
            CommitState::Error => "error",
        };
        let name = status.context.strip_prefix("roll/").unwrap_or(&status.context);
        let mut body = json!({
            "state": state,
            "description": truncate(&status.description, MAX_TITLE),
            "context": { "name": name, "genre": GENRE },
        });
        if let Some(u) = &status.target_url {
            body["targetUrl"] = json!(u);
        }
        self.send(Method::POST, self.repo_url(&at, &["commits", sha, "statuses"], &[]), Some(&body)).await?;
        self.pull_request_statuses(&at, sha, &body).await
    }
}

impl Client {
    async fn remove_one(&self, id: &str) -> Result<()> {
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            return Err(ForgeError::Invalid(format!("not a subscription id: {id:?}")));
        }
        match self.send(Method::DELETE, self.url(&["_apis", "hooks", "subscriptions", id], &[]), None).await {
            Ok(_) | Err(ForgeError::NotFound) => Ok(()),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_text_is_cut_on_a_character() {
        assert_eq!(truncate("abc", 3), "abc");
        assert_eq!(truncate("ééééé", 3), "éé…");
        assert_eq!(truncate("ééééé", 3).chars().count(), 3);
    }

    #[test]
    fn cursors_are_only_ours() {
        assert_eq!(parse_cursor("closed:200").unwrap(), ("closed", 200));
        assert!(parse_cursor("https://elsewhere/x").is_err());
        assert!(parse_cursor("all:99999999999").is_err());
    }
}
