//! The REST calls roll makes. Each call runs as the App (JWT) or as one installation (token),
//! follows `Link: rel="next"` pagination, and respects rate limits: it records
//! `x-ratelimit-*`, waits out `retry-after` and secondary limits when the wait is short, and
//! fails with [`Error::RateLimited`] when it isn't.

use crate::auth::{AppAuth, InstallationToken, parse_timestamp, unix_now};
use crate::config::percent_encode;
use crate::model::{
    Branch, CheckRun, CheckRunRequest, CheckRunWrite, Comment, Environment, HookDelivery, Installation, Issue,
    Label, Milestone, Person, PullRequest, RepoLabel, Repository, Team, Workflow, WorkflowRun,
};
use crate::{AppConfig, Error, Result};
use parking_lot::Mutex;
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderMap, LINK, RETRY_AFTER, USER_AGENT};
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::Duration;
use tracing::{debug, warn};

pub(crate) const API_VERSION: &str = "2022-11-28";

tokio::task_local! {
    static IMPATIENT: bool;
}

/// Run `f` with every request in it impatient: a rate limit (`retry-after`, `x-ratelimit-reset`,
/// a secondary limit) is [`Error::RateLimited`] with its reset at once instead of a wait, so a
/// durable queue can schedule the retry for then rather than hold a worker.
pub async fn impatiently<F: std::future::Future>(f: F) -> F::Output {
    IMPATIENT.scope(true, f).await
}

#[derive(Clone, Debug)]
pub struct ClientOptions {
    /// Retries after a rate limit, a 5xx or a revoked token.
    pub max_retries: u32,
    /// The longest wait for a rate limit to reset before giving up with `RateLimited`.
    pub max_backoff: Duration,
    /// First retry delay after a 5xx; doubles each time.
    pub server_error_backoff: Duration,
    /// What a secondary limit without `retry-after` waits (GitHub asks for at least a minute).
    pub secondary_backoff: Duration,
    /// Safety cap on pages fetched per list call.
    pub max_pages: u32,
    pub user_agent: String,
    pub timeout: Duration,
}

impl Default for ClientOptions {
    fn default() -> Self {
        ClientOptions {
            max_retries: 3,
            max_backoff: Duration::from_secs(60),
            server_error_backoff: Duration::from_millis(500),
            secondary_backoff: Duration::from_secs(60),
            max_pages: 100,
            user_agent: "roll-code".into(),
            timeout: Duration::from_secs(30),
        }
    }
}

/// The latest `x-ratelimit-*` values seen for one identity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RateLimit {
    pub limit: Option<u64>,
    pub remaining: Option<u64>,
    /// Unix seconds when the window resets.
    pub reset: Option<u64>,
}

/// Credentials for `git fetch` / `git push` over HTTPS as an installation. Its `Debug` never
/// shows the password (an installation token).
#[derive(Clone)]
pub struct GitCredentials {
    /// `https://github.com/<owner>/<repo>.git` (no credentials in it).
    pub url: String,
    /// Always `x-access-token`.
    pub username: String,
    pub password: String,
    /// Unix seconds; fetch fresh credentials after this.
    pub expires_at: u64,
}

impl std::fmt::Debug for GitCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitCredentials")
            .field("url", &self.url)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

impl std::fmt::Debug for GitHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHub")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

/// What a branch's protection means for roll pushing to it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BranchProtection {
    pub protected: bool,
    /// The protection details were readable (needs `administration: read`).
    pub details: bool,
    /// Pushes are restricted to listed users, teams and apps.
    pub restricts_pushes: bool,
    /// Only this App may push: the recommended setup, since roll is the landing authority.
    pub only_roll_pushes: bool,
    /// This App is in the push allow-list (or pushes aren't restricted).
    pub roll_can_push: bool,
    pub allows_force_pushes: bool,
}

/// Which credential a request runs with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Who {
    App,
    Installation(u64),
}

struct Raw {
    body: bytes::Bytes,
    next: Option<String>,
}

/// How one request behaves beyond the defaults.
#[derive(Clone, Copy, Debug, Default)]
struct How {
    /// Fail with [`Error::RateLimited`] at once instead of waiting out a limit (a person waits).
    impatient: bool,
    /// Refuse a response body longer than this.
    max_body: Option<usize>,
}

/// One page of a list, for a picker: its rows and the next page's number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListPage<T> {
    pub items: Vec<T>,
    pub next: Option<u32>,
}

/// The most one picker page reads from GitHub.
pub const PAGE_BYTES: usize = 2 << 20;
/// The furthest page a picker asks for.
pub const MAX_PAGE: u32 = 1000;

pub struct GitHub {
    pub(crate) config: AppConfig,
    auth: AppAuth,
    pub(crate) http: reqwest::Client,
    pub(crate) opts: ClientOptions,
    rates: Mutex<HashMap<Who, RateLimit>>,
}

impl GitHub {
    pub fn new(config: AppConfig) -> Result<Self> {
        Self::with_options(config, ClientOptions::default())
    }

    pub fn with_options(config: AppConfig, opts: ClientOptions) -> Result<Self> {
        let auth = AppAuth::new(&config)?;
        let http = reqwest::Client::builder().timeout(opts.timeout).build()?;
        Ok(GitHub {
            config,
            auth,
            http,
            opts,
            rates: Mutex::new(HashMap::new()),
        })
    }

    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    pub fn auth(&self) -> &AppAuth {
        &self.auth
    }

    /// The last rate-limit headers seen for an installation (`None`: the App's own JWT budget).
    pub fn rate_limit(&self, installation: Option<u64>) -> Option<RateLimit> {
        let who = installation.map_or(Who::App, Who::Installation);
        self.rates.lock().get(&who).copied()
    }

    // ── App ──

    pub async fn list_installations(&self) -> Result<Vec<Installation>> {
        self.list(Who::App, "/app/installations?per_page=100", None)
            .await
    }

    /// One installation of the App (`GET /app/installations/{id}`): its account and whether it's
    /// suspended. 404 once it's uninstalled.
    pub async fn installation(&self, installation: u64) -> Result<Installation> {
        self.get(Who::App, &format!("/app/installations/{installation}")).await
    }

    /// A token for `installation`, from the cache when it has more than 5 minutes left.
    pub async fn installation_token(&self, installation: u64) -> Result<InstallationToken> {
        if let Some(t) = self.auth.cached_token(installation, unix_now()) {
            return Ok(t);
        }
        #[derive(serde::Deserialize)]
        struct Minted {
            token: String,
            expires_at: String,
        }
        let path = format!("/app/installations/{installation}/access_tokens");
        // Boxed: minting is a request, and requests mint tokens.
        let raw = Box::pin(self.execute(Who::App, Method::POST, &path, None)).await?;
        let minted: Minted = decode(&raw.body)?;
        let expires_at = parse_timestamp(&minted.expires_at)
            .ok_or_else(|| Error::Decode(format!("token expires_at {:?}", minted.expires_at)))?;
        let token = InstallationToken {
            token: minted.token,
            expires_at,
        };
        self.auth.store_token(installation, token.clone());
        Ok(token)
    }

    /// The App's webhook delivery log, newest first, back to `since` (unix seconds): GitHub keeps
    /// three days of it. Follows the log's cursor (`Link: rel="next"`) up to `max_pages`.
    pub async fn hook_deliveries(&self, since: u64) -> Result<Vec<HookDelivery>> {
        let mut out = Vec::new();
        let mut next = Some("/app/hook/deliveries?per_page=100".to_string());
        let mut pages = 0;
        while let Some(url) = next.take() {
            pages += 1;
            if pages > self.opts.max_pages {
                warn!(pages = self.opts.max_pages, "github delivery log truncated at max_pages");
                break;
            }
            let raw = self.execute(Who::App, Method::GET, &url, None).await?;
            let page: Vec<HookDelivery> = decode(&raw.body)?;
            let older = page.iter().any(|d| {
                d.delivered_at.as_deref().and_then(parse_timestamp).is_some_and(|t| t < since)
            });
            out.extend(page);
            next = if older { None } else { raw.next };
        }
        Ok(out)
    }

    /// Ask GitHub to send delivery `id` again (`POST /app/hook/deliveries/{id}/attempts`).
    pub async fn redeliver(&self, id: u64) -> Result<()> {
        let path = format!("/app/hook/deliveries/{id}/attempts");
        self.execute(Who::App, Method::POST, &path, None).await?;
        Ok(())
    }

    // ── repositories ──

    /// Repositories an installation can access: what a user picks from to connect.
    pub async fn installation_repositories(&self, installation: u64) -> Result<Vec<Repository>> {
        self.list(
            Who::Installation(installation),
            "/installation/repositories?per_page=100",
            Some("repositories"),
        )
        .await
    }

    pub async fn repository(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
    ) -> Result<Repository> {
        self.get(Who::Installation(installation), &repo_path(owner, repo, ""))
            .await
    }

    pub async fn branch(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        branch: &str,
    ) -> Result<Branch> {
        self.get(
            Who::Installation(installation),
            &repo_path(owner, repo, &format!("/branches/{}", encode_ref(branch))),
        )
        .await
    }

    /// Whether roll can push to `branch`, and whether only roll can.
    pub async fn branch_protection(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        branch: &str,
    ) -> Result<BranchProtection> {
        let b = self.branch(installation, owner, repo, branch).await?;
        if !b.protected {
            return Ok(BranchProtection {
                roll_can_push: true,
                allows_force_pushes: true,
                ..Default::default()
            });
        }
        let path = repo_path(
            owner,
            repo,
            &format!("/branches/{}/protection", encode_ref(branch)),
        );
        let p: Value = match self.get(Who::Installation(installation), &path).await {
            Ok(p) => p,
            // Without `administration: read` all we know is that it's protected.
            Err(e) if matches!(e.status(), Some(403 | 404)) => {
                return Ok(BranchProtection {
                    protected: true,
                    ..Default::default()
                });
            }
            Err(e) => return Err(e),
        };
        let allows_force_pushes = p["allow_force_pushes"]["enabled"]
            .as_bool()
            .unwrap_or(false);
        let r = &p["restrictions"];
        if r.is_null() {
            return Ok(BranchProtection {
                protected: true,
                details: true,
                roll_can_push: true,
                allows_force_pushes,
                ..Default::default()
            });
        }
        let names = |key: &str, field: &str| -> Vec<String> {
            r[key]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x[field].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default()
        };
        let apps = names("apps", "slug");
        let others = names("users", "login").len() + names("teams", "slug").len();
        let roll_can_push = apps.contains(&self.config.slug);
        Ok(BranchProtection {
            protected: true,
            details: true,
            restricts_pushes: true,
            only_roll_pushes: roll_can_push && apps.len() == 1 && others == 0,
            roll_can_push,
            allows_force_pushes,
        })
    }

    /// HTTPS git credentials for fetching (import) and pushing (mirror).
    pub async fn git_credentials(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
    ) -> Result<GitCredentials> {
        let token = self.installation_token(installation).await?;
        Ok(GitCredentials {
            url: format!(
                "{}/{}/{}.git",
                self.config.web_base,
                percent_encode(owner),
                percent_encode(repo)
            ),
            username: "x-access-token".into(),
            password: token.token,
            expires_at: token.expires_at,
        })
    }

    // ── issues ──

    /// Every issue (not pull requests), open and closed. `since` (RFC 3339) limits it to issues
    /// updated since then, for incremental sync.
    pub async fn list_issues(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        since: Option<&str>,
    ) -> Result<Vec<Issue>> {
        let mut path = repo_path(
            owner,
            repo,
            "/issues?state=all&per_page=100&sort=updated&direction=asc",
        );
        if let Some(since) = since {
            path.push_str("&since=");
            path.push_str(&percent_encode(since));
        }
        let all: Vec<Issue> = self
            .list(Who::Installation(installation), &path, None)
            .await?;
        Ok(all.into_iter().filter(|i| !i.is_pull_request()).collect())
    }

    pub async fn issue(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        number: u64,
    ) -> Result<Issue> {
        self.get(
            Who::Installation(installation),
            &repo_path(owner, repo, &format!("/issues/{number}")),
        )
        .await
    }

    /// Open an issue with `labels` (GitHub makes a label it hasn't yet).
    pub async fn create_issue(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        title: &str,
        body: &str,
        labels: &[String],
    ) -> Result<Issue> {
        let path = repo_path(owner, repo, "/issues");
        self.send_json(
            Who::Installation(installation),
            Method::POST,
            &path,
            &json!({ "title": title, "body": body, "labels": labels }),
        )
        .await
    }

    /// Comment on an issue or a pull request.
    pub async fn create_comment(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        number: u64,
        body: &str,
    ) -> Result<Comment> {
        let path = repo_path(owner, repo, &format!("/issues/{number}/comments"));
        self.send_json(
            Who::Installation(installation),
            Method::POST,
            &path,
            &json!({ "body": body }),
        )
        .await
    }

    /// Close an issue; `reason` is `completed` or `not_planned`.
    pub async fn close_issue(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        number: u64,
        reason: Option<&str>,
    ) -> Result<Issue> {
        let mut body = json!({ "state": "closed" });
        if let Some(reason) = reason {
            body["state_reason"] = reason.into();
        }
        let path = repo_path(owner, repo, &format!("/issues/{number}"));
        self.send_json(Who::Installation(installation), Method::PATCH, &path, &body)
            .await
    }

    /// Replace an issue's labels.
    pub async fn set_labels(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        number: u64,
        labels: &[String],
    ) -> Result<Vec<Label>> {
        let path = repo_path(owner, repo, &format!("/issues/{number}/labels"));
        self.send_json(
            Who::Installation(installation),
            Method::PUT,
            &path,
            &json!({ "labels": labels }),
        )
        .await
    }

    /// Add labels to an issue or pull request (the ones it has stay).
    pub async fn add_labels(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        number: u64,
        labels: &[String],
    ) -> Result<Vec<Label>> {
        let path = repo_path(owner, repo, &format!("/issues/{number}/labels"));
        self.send_json(
            Who::Installation(installation),
            Method::POST,
            &path,
            &json!({ "labels": labels }),
        )
        .await
    }

    /// Take a label off an issue or pull request; one it doesn't have is fine.
    pub async fn remove_label(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        number: u64,
        label: &str,
    ) -> Result<()> {
        let path = repo_path(
            owner,
            repo,
            &format!("/issues/{number}/labels/{}", percent_encode(label)),
        );
        match self
            .execute(Who::Installation(installation), Method::DELETE, &path, None)
            .await
        {
            Ok(_) => Ok(()),
            Err(e) if e.status() == Some(404) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// The comments on an issue or a pull request, oldest first.
    pub async fn issue_comments(&self, installation: u64, owner: &str, repo: &str, number: u64) -> Result<Vec<Comment>> {
        self.list(Who::Installation(installation), &repo_path(owner, repo, &format!("/issues/{number}/comments?per_page=100")), None).await
    }

    /// Replace an issue or pull request comment's body.
    pub async fn update_comment(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        comment_id: u64,
        body: &str,
    ) -> Result<Comment> {
        let path = repo_path(owner, repo, &format!("/issues/comments/{comment_id}"));
        self.send_json(
            Who::Installation(installation),
            Method::PATCH,
            &path,
            &json!({ "body": body }),
        )
        .await
    }

    /// Create a deployment of `sha` to `environment` (a preview: transient, not production,
    /// no auto-merge or required contexts). Returns its id.
    pub async fn create_deployment(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        sha: &str,
        environment: &str,
        description: &str,
    ) -> Result<u64> {
        self.create_deployment_in(installation, owner, repo, sha, environment, description, true, false)
            .await
    }

    /// A deployment of `sha` to `environment`, saying whether that environment is transient (a
    /// preview) or production.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_deployment_in(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        sha: &str,
        environment: &str,
        description: &str,
        transient: bool,
        production: bool,
    ) -> Result<u64> {
        let path = repo_path(owner, repo, "/deployments");
        let body = json!({
            "ref": sha,
            "environment": environment,
            "description": description,
            "auto_merge": false,
            "required_contexts": [],
            "transient_environment": transient,
            "production_environment": production,
        });
        let v: Value = self
            .send_json(Who::Installation(installation), Method::POST, &path, &body)
            .await?;
        v["id"].as_u64().ok_or_else(|| Error::Decode("a deployment without an id".into()))
    }

    /// Set a deployment's status: `in_progress`, `success`, `failure`, `error` or `inactive`.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_deployment_status(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        deployment: u64,
        state: &str,
        environment_url: Option<&str>,
        log_url: Option<&str>,
        description: &str,
    ) -> Result<Value> {
        let path = repo_path(owner, repo, &format!("/deployments/{deployment}/statuses"));
        let mut body = json!({ "state": state, "description": description, "auto_inactive": true });
        if let Some(u) = environment_url {
            body["environment_url"] = json!(u);
        }
        if let Some(u) = log_url {
            body["log_url"] = json!(u);
        }
        self.send_json(Who::Installation(installation), Method::POST, &path, &body)
            .await
    }

    /// Set a commit status; `state` is `pending`, `success`, `failure` or `error`.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_status(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        sha: &str,
        state: &str,
        context: &str,
        description: Option<&str>,
        target_url: Option<&str>,
    ) -> Result<Value> {
        let path = repo_path(owner, repo, &format!("/statuses/{}", percent_encode(sha)));
        let mut body = json!({ "state": state, "context": context });
        if let Some(d) = description {
            body["description"] = json!(d);
        }
        if let Some(u) = target_url {
            body["target_url"] = json!(u);
        }
        self.send_json(Who::Installation(installation), Method::POST, &path, &body)
            .await
    }

    /// A commit's check runs (`GET …/commits/{sha}/check-runs`, the first 100).
    pub async fn commit_check_runs(&self, installation: u64, owner: &str, repo: &str, sha: &str) -> Result<Value> {
        let path = repo_path(owner, repo, &format!("/commits/{}/check-runs?per_page=100", percent_encode(sha)));
        self.get(Who::Installation(installation), &path).await
    }

    /// A commit's combined status (`GET …/commits/{sha}/status`: the latest of each context).
    pub async fn commit_status(&self, installation: u64, owner: &str, repo: &str, sha: &str) -> Result<Value> {
        let path = repo_path(owner, repo, &format!("/commits/{}/status?per_page=100", percent_encode(sha)));
        self.get(Who::Installation(installation), &path).await
    }

    // ── pull requests ──

    pub async fn pull_request(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        number: u64,
    ) -> Result<PullRequest> {
        self.get(
            Who::Installation(installation),
            &repo_path(owner, repo, &format!("/pulls/{number}")),
        )
        .await
    }

    /// A user's permission on a repository: `admin`, `maintain`, `write`, `triage`, `read` or
    /// `none` (GitHub's collaborator permission API; needs the Metadata permission).
    pub async fn collaborator_permission(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        user: &str,
    ) -> Result<String> {
        let v: Value = self
            .get(
                Who::Installation(installation),
                &repo_path(owner, repo, &format!("/collaborators/{}/permission", percent_encode(user))),
            )
            .await?;
        Ok(v.get("permission").and_then(Value::as_str).unwrap_or("none").to_string())
    }

    /// `state`: `open`, `closed` or `all`.
    pub async fn list_pull_requests(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        state: &str,
    ) -> Result<Vec<PullRequest>> {
        let path = repo_path(
            owner,
            repo,
            &format!("/pulls?state={}&per_page=100", percent_encode(state)),
        );
        self.list(Who::Installation(installation), &path, None)
            .await
    }

    /// Pull requests in any state, most recently updated first, back to `since` (unix seconds;
    /// a pull request without `updated_at` counts as recent).
    pub async fn pull_requests_updated_since(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        since: u64,
    ) -> Result<Vec<PullRequest>> {
        let mut out = Vec::new();
        let mut next = Some(repo_path(owner, repo, "/pulls?state=all&sort=updated&direction=desc&per_page=100"));
        let mut pages = 0;
        while let Some(url) = next.take() {
            pages += 1;
            if pages > self.opts.max_pages {
                break;
            }
            let raw = self.execute(Who::Installation(installation), Method::GET, &url, None).await?;
            let page: Vec<PullRequest> = decode(&raw.body)?;
            let recent = |p: &PullRequest| {
                p.updated_at.as_deref().and_then(parse_timestamp).is_none_or(|t| t >= since)
            };
            let older = page.iter().any(|p| !recent(p));
            out.extend(page.into_iter().filter(recent));
            next = if older { None } else { raw.next };
        }
        Ok(out)
    }

    /// Open a pull request from `head` (a branch of the same repository) into `base`.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_pull_request(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        title: &str,
        head: &str,
        base: &str,
        body: &str,
        draft: bool,
    ) -> Result<PullRequest> {
        let path = repo_path(owner, repo, "/pulls");
        self.send_json(
            Who::Installation(installation),
            Method::POST,
            &path,
            &json!({ "title": title, "head": head, "base": base, "body": body, "draft": draft }),
        )
        .await
    }

    /// The open pull request from branch `head` of this repository, if there is one.
    pub async fn open_pull_request_from(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        head: &str,
    ) -> Result<Option<PullRequest>> {
        let path = repo_path(
            owner,
            repo,
            &format!(
                "/pulls?state=open&head={}&per_page=1",
                percent_encode(&format!("{owner}:{head}"))
            ),
        );
        let prs: Vec<PullRequest> = self.get(Who::Installation(installation), &path).await?;
        Ok(prs.into_iter().next())
    }

    pub async fn close_pull_request(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        number: u64,
    ) -> Result<PullRequest> {
        let path = repo_path(owner, repo, &format!("/pulls/{number}"));
        self.send_json(
            Who::Installation(installation),
            Method::PATCH,
            &path,
            &json!({ "state": "closed" }),
        )
        .await
    }

    // ── checks ──

    pub async fn create_check_run(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        run: &CheckRunRequest,
    ) -> Result<CheckRun> {
        let body = serde_json::to_value(run).map_err(|e| Error::Decode(e.to_string()))?;
        self.send_json(
            Who::Installation(installation),
            Method::POST,
            &repo_path(owner, repo, "/check-runs"),
            &body,
        )
        .await
    }

    pub async fn update_check_run(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        id: u64,
        run: &CheckRunRequest,
    ) -> Result<CheckRun> {
        let body = serde_json::to_value(run).map_err(|e| Error::Decode(e.to_string()))?;
        let path = repo_path(owner, repo, &format!("/check-runs/{id}"));
        self.send_json(Who::Installation(installation), Method::PATCH, &path, &body)
            .await
    }

    /// Submit a review (with inline comments) on a pull request.
    pub async fn create_review(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        number: u64,
        review: &crate::model::CreateReview,
    ) -> Result<crate::model::Review> {
        let path = repo_path(owner, repo, &format!("/pulls/{number}/reviews"));
        let body = serde_json::to_value(review).map_err(|e| Error::Decode(e.to_string()))?;
        self.send_json(Who::Installation(installation), Method::POST, &path, &body).await
    }

    /// The inline comments of one review.
    pub async fn review_comments(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        number: u64,
        review_id: u64,
    ) -> Result<Vec<crate::model::ReviewComment>> {
        let path = repo_path(owner, repo, &format!("/pulls/{number}/reviews/{review_id}/comments?per_page=100"));
        self.list(Who::Installation(installation), &path, None).await
    }

    /// Start a review thread: one inline comment on `commit_id`'s version of the diff.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_review_comment(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        number: u64,
        commit_id: &str,
        comment: &crate::model::DraftReviewComment,
    ) -> Result<crate::model::ReviewComment> {
        let path = repo_path(owner, repo, &format!("/pulls/{number}/comments"));
        let mut body = serde_json::to_value(comment).map_err(|e| Error::Decode(e.to_string()))?;
        body["commit_id"] = json!(commit_id);
        self.send_json(Who::Installation(installation), Method::POST, &path, &body).await
    }

    /// Reply in the thread that `comment_id` started.
    pub async fn reply_review_comment(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        number: u64,
        comment_id: u64,
        body: &str,
    ) -> Result<crate::model::ReviewComment> {
        let path = repo_path(owner, repo, &format!("/pulls/{number}/comments/{comment_id}/replies"));
        self.send_json(Who::Installation(installation), Method::POST, &path, &json!({ "body": body })).await
    }

    // ── pickers ──
    //
    // One page at a time (`page` from 1, `per_page` at most 100), each body read up to
    // [`PAGE_BYTES`], and a rate limit is an error at once: a person is waiting.

    pub async fn branches_page(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        page: u32,
        per_page: u8,
    ) -> Result<ListPage<Branch>> {
        let path = repo_path(owner, repo, "/branches?");
        self.page(installation, &path, None, page, per_page).await
    }

    pub async fn labels_page(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        page: u32,
        per_page: u8,
    ) -> Result<ListPage<RepoLabel>> {
        let path = repo_path(owner, repo, "/labels?");
        self.page(installation, &path, None, page, per_page).await
    }

    /// Make a label; `color` is `rrggbb` (GitHub picks one when `None`).
    pub async fn create_label(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        name: &str,
        color: Option<&str>,
    ) -> Result<RepoLabel> {
        let mut body = json!({ "name": name });
        if let Some(c) = color {
            body["color"] = json!(c.trim_start_matches('#'));
        }
        let path = repo_path(owner, repo, "/labels");
        let how = How {
            impatient: true,
            max_body: Some(PAGE_BYTES),
        };
        let raw = self
            .execute_with(Who::Installation(installation), Method::POST, &path, Some(&body), how)
            .await?;
        decode(&raw.body)
    }

    /// Who issues and pull requests can be assigned to.
    pub async fn assignees_page(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        page: u32,
        per_page: u8,
    ) -> Result<ListPage<Person>> {
        let path = repo_path(owner, repo, "/assignees?");
        self.page(installation, &path, None, page, per_page).await
    }

    /// The repo's collaborators (who can be asked for a review).
    pub async fn collaborators_page(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        page: u32,
        per_page: u8,
    ) -> Result<ListPage<Person>> {
        let path = repo_path(owner, repo, "/collaborators?");
        self.page(installation, &path, None, page, per_page).await
    }

    /// An organization's teams (needs the organization's Members permission).
    pub async fn org_teams_page(
        &self,
        installation: u64,
        org: &str,
        page: u32,
        per_page: u8,
    ) -> Result<ListPage<Team>> {
        let path = format!("/orgs/{}/teams?", percent_encode(org));
        self.page(installation, &path, None, page, per_page).await
    }

    /// Open milestones, the next due first.
    pub async fn milestones_page(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        page: u32,
        per_page: u8,
    ) -> Result<ListPage<Milestone>> {
        let path = repo_path(owner, repo, "/milestones?state=open&sort=due_on&direction=asc&");
        self.page(installation, &path, None, page, per_page).await
    }

    pub async fn workflows_page(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        page: u32,
        per_page: u8,
    ) -> Result<ListPage<Workflow>> {
        let path = repo_path(owner, repo, "/actions/workflows?");
        self.page(installation, &path, Some("workflows"), page, per_page)
            .await
    }

    /// One run of a workflow (the App's Actions: read).
    pub async fn workflow_run(&self, installation: u64, owner: &str, repo: &str, run: u64) -> Result<WorkflowRun> {
        self.get(Who::Installation(installation), &repo_path(owner, repo, &format!("/actions/runs/{run}"))).await
    }

    pub async fn environments_page(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        page: u32,
        per_page: u8,
    ) -> Result<ListPage<Environment>> {
        let path = repo_path(owner, repo, "/environments?");
        self.page(installation, &path, Some("environments"), page, per_page)
            .await
    }

    /// Open issues and pull requests, the latest updated first.
    pub async fn open_issues_page(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        page: u32,
        per_page: u8,
    ) -> Result<ListPage<Issue>> {
        let path = repo_path(owner, repo, "/issues?state=open&sort=updated&direction=desc&");
        self.page(installation, &path, None, page, per_page).await
    }

    /// One issue or pull request by number, as a picker reads it (bounded, impatient).
    pub async fn issue_for_picker(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        number: u64,
    ) -> Result<Issue> {
        let path = repo_path(owner, repo, &format!("/issues/{number}"));
        let how = How {
            impatient: true,
            max_body: Some(PAGE_BYTES),
        };
        let raw = self
            .execute_with(Who::Installation(installation), Method::GET, &path, None, how)
            .await?;
        decode(&raw.body)
    }

    /// Page `page` of a list whose `path` ends in `?` or `&`. `key`: the array's field when the
    /// page is an object (`{"total_count": n, "workflows": [...]}`; the count is never used).
    async fn page<T: DeserializeOwned>(
        &self,
        installation: u64,
        path: &str,
        key: Option<&str>,
        page: u32,
        per_page: u8,
    ) -> Result<ListPage<T>> {
        let page = page.clamp(1, MAX_PAGE);
        let url = format!("{path}per_page={}&page={page}", per_page.clamp(1, 100));
        let how = How {
            impatient: true,
            max_body: Some(PAGE_BYTES),
        };
        let raw = self
            .execute_with(Who::Installation(installation), Method::GET, &url, None, how)
            .await?;
        let items: Vec<T> = match key {
            None => decode(&raw.body)?,
            Some(key) => {
                let mut v: Value = decode(&raw.body)?;
                serde_json::from_value(v[key].take())
                    .map_err(|e| Error::Decode(format!("{key}: {e}")))?
            }
        };
        // Only GitHub's own next page of this list, never past the cap.
        let next = raw
            .next
            .as_deref()
            .and_then(page_number)
            .filter(|n| *n > page && *n <= MAX_PAGE);
        Ok(ListPage { items, next })
    }

    // ── GraphQL ──

    /// A GraphQL request as the installation: its `data`, or the errors GitHub reported.
    pub async fn graphql(&self, installation: u64, query: &str, variables: Value) -> Result<Value> {
        let url = graphql_url(&self.config.api_base);
        let body = json!({ "query": query, "variables": variables });
        let raw = self.execute(Who::Installation(installation), Method::POST, &url, Some(&body)).await?;
        let mut v: Value = decode(&raw.body)?;
        if let Some(errors) = v.get("errors").and_then(Value::as_array).filter(|e| !e.is_empty()) {
            if errors.iter().any(|e| e["type"] == "RATE_LIMITED") {
                return Err(Error::RateLimited { reset: unix_now() + 60 });
            }
            let message = errors.iter().filter_map(|e| e.get("message").and_then(Value::as_str)).collect::<Vec<_>>().join("; ");
            return Err(Error::Status { status: 422, message: format!("graphql: {message}") });
        }
        Ok(v["data"].take())
    }

    /// A repository's GraphQL node id.
    pub async fn repository_node(&self, installation: u64, owner: &str, repo: &str) -> Result<String> {
        const Q: &str = "query($owner: String!, $repo: String!) { repository(owner: $owner, name: $repo) { id } }";
        let v = self.graphql(installation, Q, json!({ "owner": owner, "repo": repo })).await?;
        v["repository"]["id"].as_str().map(str::to_string).ok_or_else(|| Error::Decode("a repository without an id".into()))
    }

    /// Make or bring up to date many check runs of a repository in one request (GitHub counts
    /// requests, and allows few writes a minute): each one's node id, or why GitHub refused it.
    pub async fn check_runs(&self, installation: u64, repository: &str, runs: &[CheckRunWrite]) -> Result<Vec<std::result::Result<String, String>>> {
        if runs.is_empty() {
            return Ok(Vec::new());
        }
        let (mut types, mut fields, mut variables) = (Vec::new(), Vec::new(), serde_json::Map::new());
        for (i, w) in runs.iter().enumerate() {
            let (kind, call) = if w.id.is_some() { ("UpdateCheckRunInput", "updateCheckRun") } else { ("CreateCheckRunInput", "createCheckRun") };
            types.push(format!("$r{i}: {kind}!"));
            fields.push(format!("r{i}: {call}(input: $r{i}) {{ checkRun {{ id }} }}"));
            variables.insert(format!("r{i}"), check_run_input(repository, w)?);
        }
        let query = format!("mutation({}) {{ {} }}", types.join(", "), fields.join(" "));
        let url = graphql_url(&self.config.api_base);
        let raw = self.execute(Who::Installation(installation), Method::POST, &url, Some(&json!({ "query": query, "variables": variables }))).await?;
        let v: Value = decode(&raw.body)?;
        let errors = v["errors"].as_array().cloned().unwrap_or_default();
        let said = |e: &Value| e["message"].as_str().unwrap_or("refused").to_string();
        // Nothing of it ran: its budget is used up, or the request itself is wrong.
        if let Some(e) = errors.iter().find(|e| e["type"] == "RATE_LIMITED") {
            debug!(message = said(e), "GitHub's GraphQL budget is used up");
            return Err(Error::RateLimited { reset: unix_now() + 60 });
        }
        if let Some(e) = errors.iter().find(|e| e["path"].as_array().is_none_or(Vec::is_empty)) {
            return Err(Error::Status { status: 422, message: format!("graphql: {}", said(e)) });
        }
        Ok((0..runs.len())
            .map(|i| {
                let at = format!("r{i}");
                match v["data"][&at]["checkRun"]["id"].as_str() {
                    Some(id) => Ok(id.to_string()),
                    None => Err(errors.iter().find(|e| e["path"][0] == at.as_str()).map_or_else(|| "GitHub said nothing about it".into(), said)),
                }
            })
            .collect())
    }

    /// The GraphQL node id of the review thread whose first comment is `root_comment` (a REST
    /// comment id) on pull request `number`, if there is one. Pages through the PR's threads.
    pub async fn review_thread_node(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        number: u64,
        root_comment: u64,
    ) -> Result<Option<String>> {
        const Q: &str = "query($owner: String!, $repo: String!, $number: Int!, $after: String) { \
            repository(owner: $owner, name: $repo) { pullRequest(number: $number) { \
            reviewThreads(first: 100, after: $after) { pageInfo { hasNextPage endCursor } \
            nodes { id comments(first: 1) { nodes { databaseId } } } } } } }";
        let mut after: Option<String> = None;
        for _ in 0..self.opts.max_pages {
            let data = self
                .graphql(installation, Q, json!({ "owner": owner, "repo": repo, "number": number, "after": after }))
                .await?;
            let threads = &data["repository"]["pullRequest"]["reviewThreads"];
            for t in threads["nodes"].as_array().into_iter().flatten() {
                if t["comments"]["nodes"][0]["databaseId"].as_u64() == Some(root_comment) {
                    return Ok(t["id"].as_str().map(str::to_string));
                }
            }
            if threads["pageInfo"]["hasNextPage"].as_bool() != Some(true) {
                return Ok(None);
            }
            after = threads["pageInfo"]["endCursor"].as_str().map(str::to_string);
        }
        Ok(None)
    }

    /// Resolve (or unresolve) a review thread by its node id; whether it's resolved now.
    pub async fn set_review_thread_resolved(&self, installation: u64, thread: &str, resolved: bool) -> Result<bool> {
        let (q, field) = if resolved {
            ("mutation($id: ID!) { resolveReviewThread(input: { threadId: $id }) { thread { id isResolved } } }", "resolveReviewThread")
        } else {
            ("mutation($id: ID!) { unresolveReviewThread(input: { threadId: $id }) { thread { id isResolved } } }", "unresolveReviewThread")
        };
        let data = self.graphql(installation, q, json!({ "id": thread })).await?;
        data[field]["thread"]["isResolved"]
            .as_bool()
            .ok_or_else(|| Error::Decode(format!("{field}: no thread in the response")))
    }

    // ── Actions and Dependabot secrets (roll secrets' syncs, docs/secrets.md "Syncs") ──

    /// The key a repo's Actions secrets (or one of its environments' secrets) are sealed to.
    pub async fn actions_public_key(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        environment: Option<&str>,
    ) -> Result<ActionsKey> {
        let at = SecretsAt::Repo { owner, repo, environment };
        self.secrets_public_key(installation, &at).await
    }

    /// Create or update an Actions secret, sealed to `key` ([`seal_secret`]).
    #[allow(clippy::too_many_arguments)]
    pub async fn put_actions_secret(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        environment: Option<&str>,
        key: &ActionsKey,
        name: &str,
        value: &str,
    ) -> Result<()> {
        let at = SecretsAt::Repo { owner, repo, environment };
        self.put_secret(installation, &at, key, name, value, None).await
    }

    /// Delete an Actions secret; one that doesn't exist is already deleted.
    pub async fn delete_actions_secret(
        &self,
        installation: u64,
        owner: &str,
        repo: &str,
        environment: Option<&str>,
        name: &str,
    ) -> Result<()> {
        let at = SecretsAt::Repo { owner, repo, environment };
        self.delete_secret(installation, &at, name).await
    }

    /// The key secrets `at` are sealed to: a repo's, an environment's or an organization's own.
    pub async fn secrets_public_key(&self, installation: u64, at: &SecretsAt<'_>) -> Result<ActionsKey> {
        self.get(Who::Installation(installation), &at.path("/public-key")).await
    }

    /// Create or update a secret `at`, sealed to `key` ([`seal_secret`]). An organization's takes
    /// which of its repositories may use it (`visibility`).
    pub async fn put_secret(
        &self,
        installation: u64,
        at: &SecretsAt<'_>,
        key: &ActionsKey,
        name: &str,
        value: &str,
        visibility: Option<OrgVisibility<'_>>,
    ) -> Result<()> {
        let mut body = json!({"encrypted_value": seal_secret(&key.key, value)?, "key_id": key.key_id});
        if let Some(v) = visibility {
            body["visibility"] = json!(v.visibility);
            if v.visibility == "selected" {
                body["selected_repository_ids"] = json!(v.repository_ids);
            }
        }
        let path = at.path(&format!("/{}", percent_encode(name)));
        self.execute(Who::Installation(installation), Method::PUT, &path, Some(&body))
            .await?;
        Ok(())
    }

    /// Set which repositories may use an organization's secret `name` (`at` an organization's),
    /// without sending its value again: `PUT …/secrets/{name}/repositories`.
    pub async fn set_secret_repositories(&self, installation: u64, at: &SecretsAt<'_>, name: &str, repository_ids: &[u64]) -> Result<()> {
        let path = at.path(&format!("/{}/repositories", percent_encode(name)));
        let body = json!({"selected_repository_ids": repository_ids});
        self.execute(Who::Installation(installation), Method::PUT, &path, Some(&body)).await?;
        Ok(())
    }

    /// Whether a secret `name` exists `at` (its metadata only: GitHub never returns a value).
    pub async fn secret_exists(&self, installation: u64, at: &SecretsAt<'_>, name: &str) -> Result<bool> {
        let path = at.path(&format!("/{}", percent_encode(name)));
        match self.execute(Who::Installation(installation), Method::GET, &path, None).await {
            Ok(_) => Ok(true),
            Err(e) if e.is_not_found() => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Delete a secret `at`; one that doesn't exist is already deleted.
    pub async fn delete_secret(&self, installation: u64, at: &SecretsAt<'_>, name: &str) -> Result<()> {
        let path = at.path(&format!("/{}", percent_encode(name)));
        match self
            .execute(Who::Installation(installation), Method::DELETE, &path, None)
            .await
        {
            Err(e) if e.is_not_found() => Ok(()),
            r => r.map(|_| ()),
        }
    }

    // ── transport ──

    async fn get<T: DeserializeOwned>(&self, who: Who, path: &str) -> Result<T> {
        let raw = self.execute(who, Method::GET, path, None).await?;
        decode(&raw.body)
    }

    async fn send_json<T: DeserializeOwned>(
        &self,
        who: Who,
        method: Method,
        path: &str,
        body: &Value,
    ) -> Result<T> {
        let raw = self.execute(who, method, path, Some(body)).await?;
        decode(&raw.body)
    }

    /// Every page of a list. `key`: the array's field when pages are objects
    /// (`{"total_count": n, "repositories": [...]}`).
    async fn list<T: DeserializeOwned>(
        &self,
        who: Who,
        path: &str,
        key: Option<&str>,
    ) -> Result<Vec<T>> {
        let mut out = Vec::new();
        let mut next = Some(path.to_owned());
        let mut pages = 0;
        while let Some(url) = next.take() {
            pages += 1;
            if pages > self.opts.max_pages {
                warn!(
                    path,
                    pages = self.opts.max_pages,
                    "github list truncated at max_pages"
                );
                break;
            }
            let raw = self.execute(who, Method::GET, &url, None).await?;
            let page: Vec<T> = match key {
                None => decode(&raw.body)?,
                Some(key) => {
                    let mut v: Value = decode(&raw.body)?;
                    serde_json::from_value(v[key].take())
                        .map_err(|e| Error::Decode(format!("{key}: {e}")))?
                }
            };
            out.extend(page);
            next = raw.next;
        }
        Ok(out)
    }

    async fn execute(
        &self,
        who: Who,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Raw> {
        self.execute_with(who, method, path, body, How::default())
            .await
    }

    async fn execute_with(
        &self,
        who: Who,
        method: Method,
        path: &str,
        body: Option<&Value>,
        how: How,
    ) -> Result<Raw> {
        let url = if path.starts_with("http://") || path.starts_with("https://") {
            path.to_owned()
        } else {
            format!("{}{}", self.config.api_base, path)
        };
        let mut how = how;
        how.impatient |= IMPATIENT.try_with(|i| *i).unwrap_or(false);
        let mut attempt = 0;
        loop {
            self.wait_for_budget(who, how.impatient).await?;
            let token = match who {
                Who::App => self.auth.jwt()?,
                Who::Installation(id) => self.installation_token(id).await?.token,
            };
            let mut req = self
                .http
                .request(method.clone(), &url)
                .header(ACCEPT, "application/vnd.github+json")
                .header("x-github-api-version", API_VERSION)
                .header(USER_AGENT, &self.opts.user_agent)
                .header(AUTHORIZATION, format!("Bearer {token}"));
            if let Some(body) = body {
                req = req.json(body);
            }
            let res = req.send().await?;
            let status = res.status();
            let headers = res.headers().clone();
            self.record(who, &headers);
            let bytes = match how.max_body {
                None => res.bytes().await?,
                Some(cap) => read_capped(res, cap).await?,
            };
            if status.is_success() {
                return Ok(Raw {
                    next: next_link(&headers),
                    body: bytes,
                });
            }
            let message = error_message(&bytes);
            let retry = attempt < self.opts.max_retries;
            attempt += 1;
            match status {
                StatusCode::UNAUTHORIZED if retry => {
                    if let Who::Installation(id) = who {
                        // Revoked or expired early: mint a new one.
                        self.auth.forget_token(id);
                        continue;
                    }
                }
                StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS => {
                    if let Some(wait) = self.rate_limit_wait(&headers, &message, status) {
                        let reset = unix_now() + wait.as_secs();
                        if !retry || how.impatient || wait > self.opts.max_backoff {
                            return Err(Error::RateLimited { reset: reset.max(unix_now() + 1) });
                        }
                        debug!(?wait, %status, "github rate limited; waiting");
                        tokio::time::sleep(wait).await;
                        continue;
                    }
                }
                s if s.is_server_error() && retry => {
                    let wait = self
                        .opts
                        .server_error_backoff
                        .saturating_mul(1 << (attempt - 1))
                        .min(self.opts.max_backoff);
                    debug!(?wait, %status, "github server error; retrying");
                    tokio::time::sleep(wait).await;
                    continue;
                }
                _ => {}
            }
            return Err(Error::Status {
                status: status.as_u16(),
                message,
            });
        }
    }

    /// How long a 403/429 asks us to wait, or `None` if it isn't a rate limit.
    fn rate_limit_wait(
        &self,
        headers: &HeaderMap,
        message: &str,
        status: StatusCode,
    ) -> Option<Duration> {
        if let Some(s) = header_u64(headers, RETRY_AFTER.as_str()) {
            return Some(Duration::from_secs(s));
        }
        if header_u64(headers, "x-ratelimit-remaining") == Some(0) {
            let reset = header_u64(headers, "x-ratelimit-reset").unwrap_or(0);
            return Some(Duration::from_secs(reset.saturating_sub(unix_now()).max(1)));
        }
        let lower = message.to_ascii_lowercase();
        if status == StatusCode::TOO_MANY_REQUESTS
            || lower.contains("secondary rate limit")
            || lower.contains("abuse")
        {
            return Some(self.opts.secondary_backoff);
        }
        None
    }

    /// Don't spend a request we know will be refused: wait out a short reset (unless
    /// `impatient`), or fail fast.
    async fn wait_for_budget(&self, who: Who, impatient: bool) -> Result<()> {
        let Some(rate) = self.rates.lock().get(&who).copied() else {
            return Ok(());
        };
        let (Some(0), Some(reset)) = (rate.remaining, rate.reset) else {
            return Ok(());
        };
        let now = unix_now();
        if reset <= now {
            return Ok(());
        }
        let wait = Duration::from_secs(reset - now);
        if impatient || wait > self.opts.max_backoff {
            return Err(Error::RateLimited { reset });
        }
        tokio::time::sleep(wait).await;
        Ok(())
    }

    fn record(&self, who: Who, headers: &HeaderMap) {
        let remaining = header_u64(headers, "x-ratelimit-remaining");
        if remaining.is_none() {
            return;
        }
        let rate = RateLimit {
            limit: header_u64(headers, "x-ratelimit-limit"),
            remaining,
            reset: header_u64(headers, "x-ratelimit-reset"),
        };
        self.rates.lock().insert(who, rate);
    }
}

pub(crate) fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T> {
    serde_json::from_slice(body).map_err(|e| Error::Decode(e.to_string()))
}

pub(crate) fn error_message(body: &[u8]) -> String {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v["message"].as_str().map(str::to_owned))
        .unwrap_or_else(|| String::from_utf8_lossy(&body[..body.len().min(500)]).into_owned())
}

fn header_u64(headers: &HeaderMap, name: &str) -> Option<u64> {
    headers.get(name)?.to_str().ok()?.trim().parse().ok()
}

/// A repo's (or an environment's) Actions secrets key: `key` is a base64 X25519 public key.
#[derive(Clone, Debug, serde::Deserialize)]
pub struct ActionsKey {
    pub key_id: String,
    pub key: String,
}

/// `value` as GitHub takes an Actions secret: a libsodium sealed box (`crypto_box_seal`: a fresh
/// X25519 key pair, XSalsa20-Poly1305, nonce BLAKE2b-24(epk ‖ pk)) to the base64 public `key`,
/// in base64. A FIPS build refuses: aws-lc's FIPS module has neither X25519 nor XSalsa20-Poly1305,
/// and GitHub takes no other box (docs/secrets.md, "A FIPS build").
pub fn seal_secret(key: &str, value: &str) -> Result<String> {
    if roll_crypto::FIPS {
        return Err(Error::Config("a FIPS build can't seal GitHub secrets: GitHub takes only libsodium's sealed box (X25519, XSalsa20-Poly1305), which aws-lc's FIPS module doesn't have".into()));
    }
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    let raw: [u8; 32] = STANDARD
        .decode(key.trim())
        .ok()
        .and_then(|k| k.try_into().ok())
        .ok_or_else(|| Error::Decode("the Actions secrets key isn't a base64 X25519 key".into()))?;
    let sealed = crypto_box::PublicKey::from(raw)
        .seal(&mut crypto_box::aead::OsRng, value.as_bytes())
        .map_err(|_| Error::Decode("sealing an Actions secret failed".into()))?;
    Ok(STANDARD.encode(sealed))
}

/// Where a set of secrets lives: a repo's Actions secrets (or one of its environments'), its
/// Dependabot secrets, or an organization's Actions or Dependabot secrets.
#[derive(Clone, Copy, Debug)]
pub enum SecretsAt<'a> {
    Repo { owner: &'a str, repo: &'a str, environment: Option<&'a str> },
    RepoDependabot { owner: &'a str, repo: &'a str },
    Org { org: &'a str, dependabot: bool },
}

impl SecretsAt<'_> {
    fn path(&self, rest: &str) -> String {
        match *self {
            SecretsAt::Repo { owner, repo, environment: None } => repo_path(owner, repo, &format!("/actions/secrets{rest}")),
            SecretsAt::Repo { owner, repo, environment: Some(env) } => {
                repo_path(owner, repo, &format!("/environments/{}/secrets{rest}", percent_encode(env)))
            }
            SecretsAt::RepoDependabot { owner, repo } => repo_path(owner, repo, &format!("/dependabot/secrets{rest}")),
            SecretsAt::Org { org, dependabot } => {
                format!("/orgs/{}/{}/secrets{rest}", percent_encode(org), if dependabot { "dependabot" } else { "actions" })
            }
        }
    }
}

/// Which of an organization's repositories may use one of its secrets: `all`, `private`, or
/// `selected` with the repositories' ids.
#[derive(Clone, Copy, Debug)]
pub struct OrgVisibility<'a> {
    pub visibility: &'a str,
    pub repository_ids: &'a [u64],
}

fn repo_path(owner: &str, repo: &str, rest: &str) -> String {
    format!(
        "/repos/{}/{}{rest}",
        percent_encode(owner),
        percent_encode(repo)
    )
}

/// Encode a branch name for a URL path, keeping its `/`s.
fn encode_ref(name: &str) -> String {
    name.split('/')
        .map(percent_encode)
        .collect::<Vec<_>>()
        .join("/")
}

/// A response's body, refused past `cap` bytes (whatever its `content-length` says: the buffer
/// grows with the bytes that arrived).
pub(crate) async fn read_capped(mut res: reqwest::Response, cap: usize) -> Result<bytes::Bytes> {
    if res.content_length().is_some_and(|n| n > cap as u64) {
        return Err(Error::Decode(format!("response over {cap} bytes")));
    }
    let mut out = Vec::new();
    while let Some(chunk) = res.chunk().await? {
        if out.len() + chunk.len() > cap {
            return Err(Error::Decode(format!("response over {cap} bytes")));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out.into())
}

/// The `page` parameter of a list URL (a `Link` header's next).
pub fn page_number(url: &str) -> Option<u32> {
    let (_, query) = url.split_once('?')?;
    query
        .split('&')
        .find_map(|kv| kv.strip_prefix("page="))
        .and_then(|n| n.parse().ok())
}

/// The `rel="next"` URL of a `Link` header.
pub fn next_link(headers: &HeaderMap) -> Option<String> {
    let link = headers.get(LINK)?.to_str().ok()?;
    link.split(',').find_map(|part| {
        let (url, params) = part.split_once(';')?;
        params
            .split(';')
            .any(|p| p.trim() == r#"rel="next""#)
            .then(|| {
                url.trim()
                    .trim_start_matches('<')
                    .trim_end_matches('>')
                    .to_owned()
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::HeaderValue;

    #[test]
    fn link_header() {
        let mut h = HeaderMap::new();
        h.insert(
            LINK,
            HeaderValue::from_static(
                r#"<https://api.github.com/repositories/1/issues?page=2>; rel="next", <https://api.github.com/repositories/1/issues?page=5>; rel="last""#,
            ),
        );
        assert_eq!(
            next_link(&h).as_deref(),
            Some("https://api.github.com/repositories/1/issues?page=2")
        );
        h.insert(
            LINK,
            HeaderValue::from_static(r#"<https://x/?page=1>; rel="prev""#),
        );
        assert_eq!(next_link(&h), None);
    }

    #[test]
    fn ref_encoding() {
        assert_eq!(encode_ref("feature/a b"), "feature/a%20b");
    }

    #[test]
    fn page_numbers_come_from_the_page_parameter_only() {
        assert_eq!(page_number("https://x/repos/a/b/labels?per_page=100&page=3"), Some(3));
        assert_eq!(page_number("https://x/repos/a/b/labels?page=2&per_page=100"), Some(2));
        assert_eq!(page_number("https://x/repos/a/b/labels?per_page=100"), None);
        assert_eq!(page_number("https://x/labels"), None);
        assert_eq!(page_number("https://x/labels?page=x"), None);
    }
}

/// A check run as GraphQL takes it: REST's fields in its spelling.
fn check_run_input(repository: &str, w: &CheckRunWrite) -> Result<Value> {
    let r = &w.run;
    let shouted = |v: Value| v.as_str().map(str::to_uppercase);
    let word = |v: serde_json::Result<Value>| v.map(shouted).map_err(|e| Error::Decode(e.to_string()));
    let all = json!({
        "repositoryId": repository,
        "checkRunId": w.id,
        "name": r.name,
        "headSha": r.head_sha,
        "status": r.status.map(|s| word(serde_json::to_value(s))).transpose()?.flatten(),
        "conclusion": r.conclusion.map(|c| word(serde_json::to_value(c))).transpose()?.flatten(),
        "detailsUrl": r.details_url,
        "externalId": r.external_id,
        "startedAt": r.started_at,
        "completedAt": r.completed_at,
        "output": r.output,
    });
    let Value::Object(all) = all else { return Ok(Value::Null) };
    Ok(Value::Object(all.into_iter().filter(|(_, v)| !v.is_null()).collect()))
}

/// GitHub's GraphQL endpoint for a REST base: `https://api.github.com` → `…/graphql`; GitHub
/// Enterprise Server's `https://host/api/v3` → `https://host/api/graphql`.
pub fn graphql_url(api_base: &str) -> String {
    let base = api_base.trim_end_matches('/');
    match base.strip_suffix("/v3") {
        Some(api) if api.ends_with("/api") => format!("{api}/graphql"),
        _ => format!("{base}/graphql"),
    }
}

#[cfg(test)]
mod graphql_tests {
    use super::graphql_url;

    #[test]
    fn graphql_endpoints() {
        assert_eq!(graphql_url("https://api.github.com"), "https://api.github.com/graphql");
        assert_eq!(graphql_url("https://api.github.com/"), "https://api.github.com/graphql");
        assert_eq!(graphql_url("https://ghe.example.com/api/v3"), "https://ghe.example.com/api/graphql");
        assert_eq!(graphql_url("http://127.0.0.1:9/api"), "http://127.0.0.1:9/api/graphql");
    }
}
