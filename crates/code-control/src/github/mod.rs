//! GitHub-connected repositories (docs/code/architecture.md, "Connected repositories").
//!
//! - Connecting imports the history over git with the App's installation token (byte-exact,
//!   so commit ids match GitHub's), then open issues as work items and open PRs as changes.
//! - roll is the landing authority: [`mirror`] pushes the default branch to GitHub as one
//!   fast-forward per few seconds, however many changes landed in between.
//! - Webhooks ([`sync`]) bring GitHub's side in: branch pushes and PRs become changes, issues
//!   become work items, and a direct push to the default branch is ingested as landed history
//!   (merged with roll's newer landings when both moved).
//! - [`notify`] reports back: landed PRs are commented on and closed, finished issues closed,
//!   and checks become check runs, all from the durable delivery queue ([`outbox`]).
//! - Nothing is lost while either side is down: [`outbox`] retries until GitHub answers, and
//!   [`catchup`] asks GitHub to redeliver what roll missed, then [`reconcile`] compares branch
//!   heads and pull requests for anything older.

pub mod bindings;
mod catchup;
mod checks;
pub(crate) mod commands;
pub(crate) mod inbox;
pub(crate) mod mirror;
pub(crate) mod notify;
pub(crate) mod outbox;
pub mod people;
pub(crate) mod pulls;
pub(crate) mod push_scan;
mod reconcile;
pub(crate) mod reviews;
pub(crate) mod sync;
mod verdict;

pub(crate) use notify::readers_on_host;
pub use notify::{CommentReaders, preview_comment_for, preview_states};
pub use reconcile::Reconciled;
pub use sync::webhook;

use crate::hosts::MirrorView;
use crate::model::RepoRow;
use crate::{Code, Error, Result};
use code_forge::MirrorConfig;
use code_github::{AppConfig, ClientOptions, GitHub};
use parking_lot::Mutex;
use code_sql::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::mpsc;

/// Made at open whether or not the App is on: a change's preview teardown leaves its mark
/// (`pv-teardown:`) in `github_marks` in the same write, on every daemon.
pub(crate) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS github_deliveries (
    id TEXT PRIMARY KEY,
    at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS github_marks (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    at INTEGER NOT NULL
);
"#;

/// Tunables; the defaults suit production.
#[derive(Clone, Debug)]
pub struct Options {
    pub mirror: MirrorConfig,
    pub client: ClientOptions,
    /// How often one node asks GitHub to redeliver webhooks roll missed ([`catchup`]).
    pub catchup_every: std::time::Duration,
    /// How often a repo's owner compares GitHub's branches and pull requests with roll's
    /// ([`reconcile`]); it also does when it takes the repo.
    pub reconcile_every: std::time::Duration,
    /// How long one look of it may take ([`reconcile`]); the next one goes on from there.
    pub reconcile_limit: std::time::Duration,
    /// How long a webhook delivery is processed before GitHub gets a 202 and it finishes in the
    /// background, retried from the inbox if it fails. Short: GitHub's wait is a request's latency
    /// on roll's own alarms, and an import's push can take seconds.
    pub webhook_budget: std::time::Duration,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            mirror: MirrorConfig::default(),
            client: ClientOptions::default(),
            catchup_every: std::time::Duration::from_secs(5 * 60),
            reconcile_every: std::time::Duration::from_secs(10 * 60),
            reconcile_limit: std::time::Duration::from_secs(5 * 60),
            webhook_budget: std::time::Duration::from_secs(1),
        }
    }
}

/// The configured App: REST client, git client and the running mirrors.
pub struct Hub {
    pub client: GitHub,
    pub config: AppConfig,
    opts: Options,
    git: code_git::Client,
    mirrors: Mutex<HashMap<String, mpsc::UnboundedSender<mirror::Cmd>>>,
    imports: Mutex<HashSet<String>>,
    /// Repos whose reconcile loop runs here ([`reconcile`]).
    reconcilers: Mutex<HashSet<String>>,
    /// Tests: repos looked at now.
    looking: Mutex<HashSet<String>>,
    /// One send to GitHub per repo at a time ([`outbox`]).
    outbox_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// One handler of a repo's GitHub delivery parts at a time ([`inbox`]); reconciling holds it
    /// too.
    inbox_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Tests: parts wait while set; parts started; the claim of an attempt (ms).
    inbox_hang: std::sync::atomic::AtomicBool,
    inbox_started: std::sync::atomic::AtomicUsize,
    inbox_claim_ms: std::sync::atomic::AtomicU64,
    /// One renewal of an owner's GitHub authorization at a time here ([`people`]).
    people_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl Hub {
    pub(crate) fn people_lock(&self, owner_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.people_locks.lock().entry(owner_id.to_string()).or_default().clone()
    }
}

/// A repo's link to GitHub, stored as `repos.github` and returned as `Repo.github`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Link {
    pub installation_id: u64,
    pub owner: String,
    pub repo: String,
    pub url: String,
    pub default_branch_protected: Option<bool>,
    pub mirror: MirrorView,
    /// GitHub's commit on the default branch that roll's last contained (resumes the mirror after
    /// a restart). GitHub may be past it, and an older rolld kept whatever a delivery named.
    #[serde(default)]
    pub remote_head: Option<String>,
    /// `false` once the App lost access (uninstalled, suspended, repo removed).
    #[serde(default = "yes")]
    pub connected: bool,
    /// Whether the GitHub repository is private, as last seen (connecting, then each delivery
    /// about it). `None` on links from before it was kept: nothing tells.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private: Option<bool>,
    /// GitHub's own ids for the repository and its owner (its Actions' OIDC tokens'
    /// `repository_id` and `repository_owner_id`), which a rename never hands to someone else:
    /// kept when it's connected, and from a delivery of the link's installation when missing.
    /// `None` on links from before they were kept, until then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_owner_id: Option<u64>,
}

fn yes() -> bool {
    true
}

impl Link {
    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }

    /// GitHub's ids for the repository and its owner, when both are known.
    pub fn github_ids(&self) -> Option<(u64, u64)> {
        self.repository_id.zip(self.repository_owner_id)
    }

    pub(crate) fn matches(&self, full_name: &str) -> bool {
        self.full_name().eq_ignore_ascii_case(full_name)
    }
}

impl Code {
    pub(crate) fn github_hub(&self) -> Option<&Arc<Hub>> {
        self.github.get()
    }

    /// Hear the App's verified `push` and `pull_request` deliveries (roll apps' Git URL services
    /// connected to the App), for repositories roll code has or not. Set once; it must only queue
    /// work (the webhook's answer waits on it).
    pub fn on_github_event(&self, listener: crate::GitHubListener) {
        let _ = self.github_listener.set(listener);
    }

    /// The App's GitHub host (`github.com`, or a GitHub Enterprise Server's), lowercase; None
    /// without the App. Other products (roll apps' Git URL services) connect through it.
    pub fn github_host(&self) -> Option<String> {
        let hub = self.github_hub()?;
        let u = url::Url::parse(&hub.config.web_base).ok()?;
        let host = u.host_str()?.to_ascii_lowercase();
        Some(match u.port() {
            Some(p) => format!("{host}:{p}"),
            None => host,
        })
    }

    /// The App's installation (not suspended) that can see `owner/repo`, if any. Unbound
    /// installations span tenants: only an operator's call may connect one (as connecting a repo is
    /// here); an owner's own are `bindings::of_owner`.
    pub async fn github_installation_for(&self, owner: &str, repo: &str) -> Result<Option<u64>> {
        let Some(hub) = self.github_hub() else { return Ok(None) };
        let gh = |e: code_github::Error| Error::Internal(e.into());
        let full = format!("{owner}/{repo}");
        for inst in hub.client.list_installations().await.map_err(gh)? {
            if inst.suspended_at.is_some() {
                continue;
            }
            if hub.client.installation_repositories(inst.id).await.map_err(gh)?.iter().any(|r| r.full_name.eq_ignore_ascii_case(&full)) {
                return Ok(Some(inst.id));
            }
        }
        Ok(None)
    }

    /// HTTPS git credentials for `owner/repo` through `installation` (a short-lived installation
    /// token as the password): never stored by the caller.
    pub async fn github_git_login(&self, installation: u64, owner: &str, repo: &str) -> Result<(String, String)> {
        let hub = self.github_hub().ok_or_else(|| Error::Invalid("roll's GitHub App isn't configured".into()))?;
        let c = hub.client.git_credentials(installation, owner, repo).await.map_err(|e| Error::Internal(e.into()))?;
        Ok((c.username, c.password))
    }

    /// A pull request's comment through `installation`, edited in place: `existing` is patched,
    /// or, when it's gone (404) or none was given, a new one is made. Its id. A body over
    /// GitHub's 65,536 characters is cut (at a character boundary) with a note.
    pub async fn github_comment(&self, installation: u64, owner: &str, repo: &str, number: u64, body: &str, existing: Option<u64>) -> Result<u64> {
        let hub = self.github_hub().ok_or_else(|| Error::Invalid("roll's GitHub App isn't configured".into()))?;
        const MAX: usize = 65_536;
        let body = if body.chars().count() > MAX {
            let note = "\n\n…(cut: longer than GitHub takes)";
            format!("{}{note}", body.chars().take(MAX - note.chars().count()).collect::<String>())
        } else {
            body.to_string()
        };
        if let Some(id) = existing {
            match hub.client.update_comment(installation, owner, repo, id, &body).await {
                Ok(c) => return Ok(c.id),
                Err(code_github::Error::Status { status: 404, .. }) => {}
                Err(e) => return Err(Error::Internal(e.into())),
            }
        }
        let c = hub.client.create_comment(installation, owner, repo, number, &body).await.map_err(|e| Error::Internal(e.into()))?;
        Ok(c.id)
    }

    /// A GitHub Deployment of `sha` to `environment` through `installation` (production or not;
    /// transient for a preview's, which GitHub lets go). Its id.
    #[allow(clippy::too_many_arguments)]
    pub async fn github_deployment(&self, installation: u64, owner: &str, repo: &str, sha: &str, environment: &str, description: &str, production: bool, transient: bool) -> Result<u64> {
        let hub = self.github_hub().ok_or_else(|| Error::Invalid("roll's GitHub App isn't configured".into()))?;
        hub.client.create_deployment_in(installation, owner, repo, sha, environment, description, transient, production).await.map_err(|e| Error::Internal(e.into()))
    }

    /// A GitHub Deployment's state (`in_progress`, `success`, `failure`), with where it answers.
    #[allow(clippy::too_many_arguments)]
    pub async fn github_deployment_status(&self, installation: u64, owner: &str, repo: &str, deployment: u64, state: &str, environment_url: Option<&str>, description: &str) -> Result<()> {
        let hub = self.github_hub().ok_or_else(|| Error::Invalid("roll's GitHub App isn't configured".into()))?;
        hub.client.create_deployment_status(installation, owner, repo, deployment, state, environment_url, None, description).await.map_err(|e| Error::Internal(e.into()))?;
        Ok(())
    }

    /// A commit status on `owner/repo` at `sha` through `installation`.
    /// What a commit's checks say on GitHub (its check runs and commit statuses, roll's own left
    /// out: roll waits on others' checks, never on itself): `Ok(None)` when there are none,
    /// `Some(Err(name))` when one failed, `Some(Ok(false))` while any is running, `Some(Ok(true))`
    /// when all passed.
    pub async fn github_ci(&self, installation: u64, owner: &str, repo: &str, sha: &str) -> Result<Option<std::result::Result<bool, String>>> {
        let hub = self.github_hub().ok_or_else(|| Error::Invalid("roll's GitHub App isn't configured".into()))?;
        let runs = hub.client.commit_check_runs(installation, owner, repo, sha).await.map_err(|e| Error::Internal(e.into()))?;
        let status = hub.client.commit_status(installation, owner, repo, sha).await.map_err(|e| Error::Internal(e.into()))?;
        let ours = hub.config.slug.clone();
        let (mut any, mut running) = (false, false);
        for r in runs["check_runs"].as_array().into_iter().flatten() {
            if r["app"]["slug"].as_str().is_some_and(|s| !ours.is_empty() && s == ours) {
                continue;
            }
            any = true;
            let name = r["name"].as_str().unwrap_or("a check").to_string();
            match (r["status"].as_str(), r["conclusion"].as_str()) {
                (Some("completed"), Some("success" | "neutral" | "skipped")) => {}
                (Some("completed"), _) => return Ok(Some(Err(name))),
                _ => running = true,
            }
        }
        for s in status["statuses"].as_array().into_iter().flatten() {
            let context = s["context"].as_str().unwrap_or("a status");
            if context.starts_with("roll/") {
                continue;
            }
            any = true;
            match s["state"].as_str() {
                Some("success") => {}
                Some("pending") => running = true,
                _ => return Ok(Some(Err(context.to_string()))),
            }
        }
        Ok(any.then_some(Ok(!running)))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn github_commit_status(&self, installation: u64, owner: &str, repo: &str, sha: &str, state: &str, context: &str, description: &str, target_url: Option<&str>) -> Result<()> {
        let hub = self.github_hub().ok_or_else(|| Error::Invalid("roll's GitHub App isn't configured".into()))?;
        hub.client.create_status(installation, owner, repo, sha, state, context, Some(description), target_url).await.map_err(|e| Error::Internal(e.into()))?;
        Ok(())
    }
}

/// Turn the GitHub App on: webhooks, connecting repos, mirrors and notifications.
pub fn enable(code: &Arc<Code>, config: AppConfig, opts: Options) -> anyhow::Result<()> {
    code.db.sql().ensure_schema(SCHEMA)?;
    code.db.sql().ensure_schema(inbox::SCHEMA)?;
    code.db.sql().add_column("github_inbox", "failures", "INTEGER NOT NULL DEFAULT 0")?;
    code.db.sql().ensure_schema(people::SCHEMA)?;
    code.db.sql().ensure_schema(bindings::SCHEMA)?;
    // A bind trip (bindings.rs): newer than the table.
    code.db.sql().add_column("github_oauth_states", "purpose", "TEXT")?;
    code.db.sql().add_column("github_oauth_states", "installation_id", "INTEGER")?;
    code.db.sql().add_column("github_oauth_states", "started_by", "TEXT")?;
    // What was connected before bindings: an installation whose repos are one owner's is its.
    let migrated = bindings::migrate(code)?;
    if migrated > 0 {
        tracing::info!(bound = migrated, "GitHub: bound installations to the owners of their connected repos");
    }
    let client = GitHub::with_options(config.clone(), opts.client.clone())?;
    let hub = Arc::new(Hub {
        client,
        config,
        opts,
        git: code_git::Client::with_http(
            reqwest::Client::builder()
                .connect_timeout(crate::hosts::GIT_CONNECT_TIMEOUT)
                .read_timeout(crate::hosts::GIT_IDLE_TIMEOUT)
                .build()
                .map_err(|e| Error::Internal(e.into()))?,
            code_git::Limits::default(),
        ),
        mirrors: Mutex::new(HashMap::new()),
        imports: Mutex::new(HashSet::new()),
        reconcilers: Mutex::new(HashSet::new()),
        looking: Mutex::new(HashSet::new()),
        outbox_locks: Mutex::new(HashMap::new()),
        inbox_locks: Mutex::new(HashMap::new()),
        inbox_hang: Default::default(),
        inbox_started: Default::default(),
        inbox_claim_ms: std::sync::atomic::AtomicU64::new(inbox::CLAIM.as_millis() as u64),
        people_locks: Mutex::new(HashMap::new()),
    });
    code.github.set(hub).map_err(|_| anyhow::anyhow!("GitHub is already enabled"))?;
    inbox::start_poll(code);
    catchup::start(code);
    // GitHub deliveries a previous process queued go out without waiting for a new one.
    code.kick_deliveries();
    // Pick up where a restart left off (in a cluster: the repos this node owns; the others
    // start on whichever node takes them).
    for r in linked_repos(code)? {
        if code.owns_repo(&r.id) {
            resume(code, &r);
        }
    }
    Ok(())
}

/// Start what a connected repo needs on its owner: its import if unfinished, else its mirror;
/// a disconnected repo's mirror stops. Idempotent.
pub(crate) fn resume(code: &Arc<Code>, r: &RepoRow) {
    if code.github_hub().is_none() {
        return;
    }
    // Delivery parts left for this repo (its last owner died, or GitHub was answered 202).
    if tokio::runtime::Handle::try_current().is_ok() {
        let (code2, id) = (code.clone(), r.id.clone());
        let t = tokio::spawn(async move { inbox::process_due(&code2, &id).await });
        code.track(&r.id, t.abort_handle());
    }
    let Some(link) = link_of(r) else { return };
    if !link.connected {
        forget(code, &r.id);
        return;
    }
    // Its GitHub deliveries go out from here now.
    code.kick_deliveries();
    match r.import.as_ref().and_then(|i| i.get("state")).and_then(Value::as_str) {
        Some("done") => {
            crate::hosts::missed::start(code, &r.id);
            mirror::start(code, &r.id);
            // Whatever happened on GitHub while nobody here was listening.
            reconcile::start(code, &r.id, true);
        }
        _ => sync::start_import(code, &r.id),
    }
}

/// The repo moved to another node: its mirror and import stop here (their tasks are aborted by
/// the caller).
pub(crate) fn stop(code: &Code, repo_id: &str) {
    if let Some(h) = code.github_hub() {
        h.mirrors.lock().remove(repo_id);
        h.imports.lock().remove(repo_id);
        h.reconcilers.lock().remove(repo_id);
    }
}

/// [`enable`] from `ROLL_GITHUB_*` (see `code_github::AppConfig::from_env`). `Ok(false)` when
/// no App is configured.
pub fn enable_from_env(code: &Arc<Code>) -> anyhow::Result<bool> {
    match AppConfig::from_env()? {
        Some(config) => {
            enable(code, config, Options::default())?;
            Ok(true)
        }
        None => Ok(false),
    }
}

pub(crate) fn link_of(r: &RepoRow) -> Option<Link> {
    serde_json::from_value(r.github.clone()?).ok()
}

/// Where anyone may read repo `r`, from what roll code already knows (no call to GitHub): roll
/// code itself when it's public, else the GitHub repository it mirrors when GitHub last said that
/// one is public and the mirror still pushes there. `None`: private everywhere, or nothing tells.
pub fn public_at(r: &RepoRow) -> Option<String> {
    if r.visibility == crate::model::Visibility::Public {
        return Some("roll code".into());
    }
    link_of(r).filter(|l| l.connected && l.private == Some(false)).map(|l| format!("GitHub ({})", l.full_name()))
}

pub(crate) fn linked_repos(code: &Code) -> Result<Vec<RepoRow>> {
    Ok(code.db.repos(None)?.into_iter().filter(|r| r.source == "github" && r.github.is_some()).collect())
}

/// Read-modify-write a repo's link in one database write, so the mirror's status updates and
/// webhook updates (from any node) don't overwrite each other. `f` may run more than once.
pub(crate) fn update_link(code: &Code, repo_id: &str, mut f: impl FnMut(&mut Link)) -> Result<Option<Link>> {
    Ok(code.db.write(|db| {
        let raw: Option<Option<String>> = db.query_row("SELECT github FROM repos WHERE id = ?", [repo_id], |r| r.get(0)).optional()?;
        let Some(mut link) = raw.flatten().and_then(|s| serde_json::from_str::<Link>(&s).ok()) else { return Ok(None) };
        let before = serde_json::to_value(&link).unwrap_or_default();
        f(&mut link);
        let after = serde_json::to_value(&link).unwrap_or_default();
        if before != after {
            db.execute("UPDATE repos SET github = ? WHERE id = ?", params![after.to_string(), repo_id])?;
        }
        Ok(Some(link))
    })?)
}

pub(crate) fn set_import(code: &Code, repo_id: &str, state: &str, commits: usize, total: Option<usize>, error: Option<&str>) {
    let v = json!({ "state": state, "commits": commits, "total": total, "error": error });
    if let Err(e) = code.db.set_import(repo_id, Some(&v)) {
        tracing::warn!(repo = repo_id, error = %e, "recording import progress");
    }
    // A flip, not each batch's progress: the start (nothing read yet), the end, a failure. A bot's
    // import (docs/code/bots.md §4.6): its card and receipt follow it live too.
    if state != "importing" || commits == 0 {
        code.import_state(repo_id, state, error);
        crate::bots::github::import_moved(code, repo_id);
    }
}

// ── marks: idempotency for notifications, deliveries and check-run ids ──

/// An `issue-closed:` mark's value for a close on GitHub by someone GitHub says can push (an
/// issue roll's App opened); `github` is anyone else's.
pub(crate) const CLOSED_BY_WRITER: &str = "github-writer";

pub(crate) fn mark(code: &Code, key: &str) -> Result<Option<String>> {
    Ok(code.db.sql().query_row("SELECT value FROM github_marks WHERE key = ?", [key], |r| r.get(0)).optional()?)
}

/// [`mark`] of several keys, by key.
pub(crate) fn marks(code: &Code, keys: &[String]) -> Result<std::collections::HashMap<String, String>> {
    let mut out = std::collections::HashMap::new();
    for (list, args) in crate::change_reads::in_lists(keys) {
        out.extend(code.db.sql().query(&format!("SELECT key, value FROM github_marks WHERE key IN ({list})"), args, |r| Ok((r.get(0)?, r.get(1)?)))?);
    }
    Ok(out)
}

/// The mark that keeps what the teardown of a change's preview said when it failed.
pub(crate) fn teardown_key(change: &str) -> String {
    format!("pv-teardown:{change}")
}

/// What the teardown of a change's preview said when it failed, while the change has no preview
/// (`Code::report_environment_gone`).
pub(crate) fn failed_teardown(code: &Code, c: &crate::model::Change, reads: &crate::change_reads::Reads) -> Result<Option<String>> {
    if c.preview.is_some() {
        return Ok(None);
    }
    Ok(reads.mark(code, &teardown_key(&c.id))?.filter(|said| !said.is_empty()))
}

pub(crate) fn set_mark(code: &Code, key: &str, value: &str) -> Result<()> {
    Ok(code.db.write(|c| set_mark_in(c, key, value))?)
}

/// [`set_mark`] inside a write (with whatever else must change with it).
pub(crate) fn set_mark_in(c: &code_sql::Conn<'_>, key: &str, value: &str) -> code_sql::Result<()> {
    c.execute(
        "INSERT INTO github_marks (key, value, at) VALUES (?, ?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value, at = excluded.at",
        params![key, value, crate::db::now()],
    )?;
    Ok(())
}

pub(crate) fn clear_mark(code: &Code, key: &str) -> Result<()> {
    code.db.sql().execute("DELETE FROM github_marks WHERE key = ?", [key])?;
    Ok(())
}

// ── connecting ──

/// `source: {github: {installation_id, owner, repo}}` of a new repo.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Spec {
    pub installation_id: u64,
    pub owner: String,
    pub repo: String,
}

pub(crate) fn spec(v: &Value) -> Result<Spec> {
    let s: Spec = serde_json::from_value(v.clone())
        .map_err(|_| Error::Invalid("source.github needs installation_id, owner and repo".into()))?;
    if s.owner.trim().is_empty() || s.repo.trim().is_empty() {
        return Err(Error::Invalid("source.github needs installation_id, owner and repo".into()));
    }
    Ok(s)
}

/// What a connected repo starts with: GitHub's default branch, privacy and the link.
pub(crate) struct Prepared {
    pub default_branch: String,
    pub private: bool,
    pub link: Link,
}

pub(crate) async fn prepare(code: &Code, s: &Spec) -> Result<Prepared> {
    let hub = code
        .github_hub()
        .ok_or_else(|| Error::Unprocessable("connecting GitHub repositories needs the GitHub App, which isn't configured".into()))?;
    if let Some(r) = linked_repos(code)?.into_iter().find(|r| {
        link_of(r).is_some_and(|l| l.connected && l.matches(&format!("{}/{}", s.owner, s.repo)))
    }) {
        return Err(Error::Conflict(format!("{}/{} is already connected as {}", s.owner, s.repo, r.full_name())));
    }
    let gh = hub.client.repository(s.installation_id, &s.owner, &s.repo).await.map_err(|e| match e.status() {
        Some(404 | 403) => Error::NotFound(format!("GitHub repository {}/{} (is the App installed on it?)", s.owner, s.repo)),
        _ => Error::Internal(e.into()),
    })?;
    let (owner, repo) = gh.owner_and_name();
    let default_branch = gh.default_branch.clone().unwrap_or_else(|| "main".into());
    let protected = match hub.client.branch_protection(s.installation_id, owner, repo, &default_branch).await {
        Ok(p) => Some(p.protected),
        Err(e) => {
            tracing::debug!(error = %e, "reading branch protection");
            None
        }
    };
    let url = gh.html_url.clone().unwrap_or_else(|| format!("{}/{}", hub.config.web_base, gh.full_name));
    Ok(Prepared {
        default_branch,
        private: gh.private,
        link: Link {
            installation_id: s.installation_id,
            owner: owner.into(),
            repo: repo.into(),
            url,
            default_branch_protected: protected,
            mirror: MirrorView { state: "pending".into(), ..Default::default() },
            remote_head: None,
            connected: true,
            private: Some(gh.private),
            repository_id: Some(gh.id).filter(|id| *id != 0),
            repository_owner_id: gh.owner.as_ref().map(|o| o.id).filter(|id| *id != 0),
        },
    })
}

/// Start importing a freshly connected repo (on its owner).
pub(crate) fn connected(code: &Arc<Code>, repo_id: &str) {
    if code.cluster().is_some() && !code.owns_repo(repo_id) {
        code.kick_owner(repo_id);
        return;
    }
    sync::start_import(code, repo_id);
}

/// A repo's mirror stops (it was deleted or disconnected).
pub(crate) fn forget(code: &Code, repo_id: &str) {
    if let Some(h) = code.github_hub() {
        h.mirrors.lock().remove(repo_id);
        h.reconcilers.lock().remove(repo_id);
    }
}

// ── API ──

pub fn info(code: &Code) -> Value {
    match code.github_hub() {
        Some(h) => json!({ "configured": true, "app_slug": h.config.slug, "install_url": h.config.install_url(None), "user_auth": people::enabled(code) }),
        None => json!({ "configured": false, "app_slug": null, "install_url": null, "user_auth": false }),
    }
}

/// Installations the App can see, with each repository and the roll repo it's connected to.
pub async fn installations(code: &Code) -> Result<Vec<Value>> {
    let Some(hub) = code.github_hub() else { return Ok(Vec::new()) };
    let connected: Vec<(Link, String)> =
        linked_repos(code)?.iter().filter_map(|r| link_of(r).filter(|l| l.connected).map(|l| (l, r.full_name()))).collect();
    let gh = |e: code_github::Error| Error::Internal(e.into());
    let mut out = Vec::new();
    for inst in hub.client.list_installations().await.map_err(gh)? {
        if inst.suspended_at.is_some() {
            continue;
        }
        let repos = hub.client.installation_repositories(inst.id).await.map_err(gh)?;
        let account = inst.account.clone().unwrap_or_default();
        out.push(json!({
            "id": inst.id,
            "account": account.login,
            "account_type": if account.kind.as_deref() == Some("Organization") { "Organization" } else { "User" },
            "repos": repos.iter().map(|r| {
                let (owner, name) = r.owner_and_name();
                json!({
                    "owner": owner,
                    "name": name,
                    "full_name": r.full_name,
                    "private": r.private,
                    "default_branch": r.default_branch.clone().unwrap_or_else(|| "main".into()),
                    "connected_repo": connected.iter().find(|(l, _)| l.matches(&r.full_name)).map(|(_, n)| n.clone()),
                })
            }).collect::<Vec<_>>(),
        }));
    }
    Ok(out)
}
