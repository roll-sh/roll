//! Repositories connected to a git host (docs/code/hosts.md): GitLab, Bitbucket, Gitea and
//! Forgejo, Azure DevOps, or any git remote, each through `code_forge`'s [`Forge`]. GitHub goes
//! through roll's GitHub App ([`crate::github`]), on the same host-neutral parts:
//!
//! - [`ingest`]: a host's history, pushes, merge requests and issues brought into roll (the
//!   import, webhooks and reconciling all go through it, GitHub's too).
//! - [`mirror`]: roll's landed default branch pushed back as one fast-forward per few seconds.
//! - [`connections`]: an owner's credentials for a host, sealed, and the repositories they reach.
//! - [`sync`]: the engine for a connected repo on its owner: import, webhooks ([`inbox`]),
//!   reconciling (the only source for hosts without hooks), and what roll tells the host
//!   ([`outbox`], through the one delivery queue).
//!
//! roll is the landing authority, as with GitHub: merge requests into the default branch become
//! changes (a fork's untrusted), issues work items; the host's default branch follows roll's.

pub(crate) mod commands;
pub mod connections;
pub(crate) mod inbox;
pub(crate) mod ingest;
pub(crate) mod mirror;
pub(crate) mod missed;
pub(crate) mod outbox;
pub(crate) mod reviews;
pub(crate) mod sync;
pub(crate) mod trust;

pub use sync::Reconciled;

use crate::model::RepoRow;
use crate::{Caller, Code, Error, Result};
use code_forge::{Forge, HostKind, Login, MirrorConfig};
use code_sql::{OptionalExtension, params};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

pub(crate) const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS host_connections (
    id TEXT PRIMARY KEY,
    owner_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    base_url TEXT NOT NULL,
    scheme TEXT,
    username TEXT,
    workspace TEXT,
    token TEXT NOT NULL,
    account TEXT,
    account_note TEXT,
    account_id TEXT,
    product TEXT,
    learned_at INTEGER,
    refused_at INTEGER,
    replaced_at INTEGER,
    label TEXT,
    created_by TEXT,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS host_connections_owner ON host_connections (owner_id);
CREATE TABLE IF NOT EXISTS host_repo_keys (
    repo_id TEXT PRIMARY KEY,
    hook_secret TEXT,
    username TEXT,
    token TEXT
);
CREATE TABLE IF NOT EXISTS host_deliveries (
    repo_id TEXT NOT NULL,
    id TEXT NOT NULL,
    at INTEGER NOT NULL,
    PRIMARY KEY (repo_id, id)
);
CREATE TABLE IF NOT EXISTS host_inbox (
    id TEXT PRIMARY KEY,
    repo_id TEXT NOT NULL,
    headers TEXT NOT NULL,
    payload TEXT NOT NULL,
    state TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    next_at INTEGER NOT NULL,
    error TEXT,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS host_inbox_due ON host_inbox (state, next_at);
CREATE INDEX IF NOT EXISTS host_inbox_repo ON host_inbox (repo_id, created_at);
"#;

/// How the mirror to a host is doing: `Repo.remote.mirror` (and `Repo.github.mirror`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MirrorView {
    /// `ok`, `pending`, `error` or `paused`.
    pub state: String,
    pub last_push_at: Option<i64>,
    pub behind: u64,
    pub error: Option<String>,
}

fn yes() -> bool {
    true
}

/// A repo's link to its host: stored as `repos.remote` for hosts other than GitHub's App, and
/// returned as `Repo.remote` for every connected repo (GitHub's projected from its link).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Remote {
    pub kind: HostKind,
    /// The owner's host connection (`hc_…`) it goes through; `None` for a plain git remote
    /// (its login, if any, is the repo's own) and for GitHub (the App's installation).
    #[serde(default)]
    pub connection: Option<String>,
    /// The host's web address (`https://gitlab.example.com`), or a plain remote's origin.
    pub base_url: String,
    /// The repository's path on the host (`group/sub/project`).
    pub path: String,
    /// The host's own id for the repository, which a rename never hands to someone else.
    #[serde(default)]
    pub id: Option<String>,
    /// The repository's page on the host, as the host names it; empty when that's no web address
    /// ([`linked`]).
    #[serde(serialize_with = "as_link")]
    pub web_url: String,
    /// Where git reaches it, without credentials.
    pub clone_url: String,
    pub mirror: MirrorView,
    /// The host's commit on the default branch that roll's last contained (resumes the mirror after
    /// a restart). The host may be past it, and an older rolld kept whatever a delivery named.
    #[serde(default)]
    pub remote_head: Option<String>,
    /// `false` once roll lost access (the connection was removed, the repository deleted).
    #[serde(default = "yes")]
    pub connected: bool,
    #[serde(default)]
    pub private: Option<bool>,
    #[serde(default)]
    pub default_branch_protected: Option<bool>,
    /// The webhook roll made on the host; `None`: roll polls.
    #[serde(default)]
    pub hook_id: Option<String>,
    /// Set while roll is still reading the host's merge requests and issues: a look stops at its
    /// budget and the next goes on (a huge history, or a host that keeps paging).
    #[serde(default)]
    pub catching_up: Option<String>,
    /// What roll couldn't do on the host that a person should know, by merge request
    /// (`#12: roll's approval on Gitea could not be withdrawn: …`); gone once it's done.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// Which product the host is, where one kind is several (`gitea` or `forgejo`), as its
    /// connection learned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub product: Option<String>,
    /// GitHub only: the App installation the repo goes through.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installation_id: Option<u64>,
}

/// A page as a host names it, or nothing when it isn't a [`crate::model::web_link`]: the
/// dashboard links it, for everyone who sees the repo, and an owner may connect any host.
pub(crate) fn linked(u: &str) -> &str {
    if crate::model::web_link(u) { u } else { "" }
}

/// [`Remote::web_url`] stored and answered, so one stored before the rule is answered as nothing.
fn as_link<S: serde::Serializer>(u: &str, s: S) -> std::result::Result<S::Ok, S::Error> {
    s.serialize_str(linked(u))
}

impl Remote {
    pub fn repo_path(&self) -> code_forge::RepoPath {
        code_forge::RepoPath(self.path.clone())
    }

    /// The same repository on the same host: by the host's id when both know it (a rename keeps
    /// it), else by path.
    fn matches(&self, kind: HostKind, base_url: &str, id: Option<&str>, path: &str) -> bool {
        self.kind == kind
            && same_base(&self.base_url, base_url)
            && match (self.id.as_deref(), id) {
                (Some(a), Some(b)) => a == b,
                _ => self.path.trim_matches('/').eq_ignore_ascii_case(path.trim_matches('/')),
            }
    }
}

fn same_base(a: &str, b: &str) -> bool {
    a.trim_end_matches('/').eq_ignore_ascii_case(b.trim_end_matches('/'))
}

/// A repo's own host link (not GitHub's App, which is [`crate::github::link_of`]).
pub(crate) fn remote_of(r: &RepoRow) -> Option<Remote> {
    serde_json::from_value(r.remote.clone()?).ok()
}

/// `Repo.remote`: the repo's link to its host, whichever it is.
pub(crate) fn remote_view(code: &Code, r: &RepoRow) -> Option<Remote> {
    if let Some(remote) = remote_of(r) {
        return Some(remote);
    }
    let link = crate::github::link_of(r)?;
    let base = code.github_hub().map(|h| h.config.web_base.clone()).unwrap_or_else(|| crate::kept::origin(&link.url));
    Some(Remote {
        kind: HostKind::GitHub,
        connection: None,
        base_url: base,
        path: link.full_name(),
        id: link.repository_id.map(|id| id.to_string()),
        clone_url: format!("{}.git", link.url.trim_end_matches('/')),
        web_url: link.url.clone(),
        mirror: link.mirror.clone(),
        remote_head: link.remote_head.clone(),
        connected: link.connected,
        private: link.private,
        default_branch_protected: link.default_branch_protected,
        hook_id: None,
        catching_up: None,
        notes: Vec::new(),
        product: None,
        installation_id: Some(link.installation_id),
    })
}

/// Repos connected to a host other than GitHub's App.
pub(crate) fn remote_repos(code: &Code) -> Result<Vec<RepoRow>> {
    Ok(code.db.repos(None)?.into_iter().filter(|r| r.remote.is_some()).collect())
}

/// Read-modify-write a repo's link in one database write, so the mirror's updates and the
/// webhooks' (from any node) don't overwrite each other. `f` may run more than once.
pub(crate) fn update_remote(code: &Code, repo_id: &str, mut f: impl FnMut(&mut Remote)) -> Result<Option<Remote>> {
    Ok(code.db.write(|db| {
        let raw: Option<Option<String>> = db.query_row("SELECT remote FROM repos WHERE id = ?", [repo_id], |r| r.get(0)).optional()?;
        let Some(mut remote) = raw.flatten().and_then(|s| serde_json::from_str::<Remote>(&s).ok()) else { return Ok(None) };
        let before = serde_json::to_value(&remote).unwrap_or_default();
        f(&mut remote);
        let after = serde_json::to_value(&remote).unwrap_or_default();
        if before != after {
            db.execute("UPDATE repos SET remote = ? WHERE id = ?", params![after.to_string(), repo_id])?;
        }
        Ok(Some(remote))
    })?)
}

/// The hosts' wire: `code_forge`'s dispatch by kind, or a test's fakes
/// ([`Code::set_host_connector`]).
pub trait Connector: Send + Sync {
    /// A [`Forge`] for a connection (`code_forge::connect` with the hosts' guarded client).
    fn connect(&self, kind: HostKind, http: reqwest::Client, base: &str, login: Option<Login>) -> code_forge::Result<Arc<dyn Forge>>;
    /// What `verify` can tell before the body is here.
    fn verify_headers(&self, kind: HostKind, headers: &code_forge::Headers<'_>, secret: &str) -> code_forge::Result<()>;
    fn verify(&self, kind: HostKind, headers: &code_forge::Headers<'_>, body: &[u8], secret: &str) -> code_forge::Result<()>;
    fn parse(&self, kind: HostKind, headers: &code_forge::Headers<'_>, body: &[u8]) -> code_forge::Result<Vec<code_forge::Event>>;
}

/// [`Connector`] by `code_forge`'s dispatch.
struct Forges;

impl Connector for Forges {
    fn connect(&self, kind: HostKind, http: reqwest::Client, base: &str, login: Option<Login>) -> code_forge::Result<Arc<dyn Forge>> {
        code_forge::connect(kind, http, base, login)
    }

    fn verify_headers(&self, kind: HostKind, headers: &code_forge::Headers<'_>, secret: &str) -> code_forge::Result<()> {
        code_forge::verify_headers(kind, headers, secret)
    }

    fn verify(&self, kind: HostKind, headers: &code_forge::Headers<'_>, body: &[u8], secret: &str) -> code_forge::Result<()> {
        code_forge::verify(kind, headers, body, secret)
    }

    fn parse(&self, kind: HostKind, headers: &code_forge::Headers<'_>, body: &[u8]) -> code_forge::Result<Vec<code_forge::Event>> {
        code_forge::parse(kind, headers, body)
    }
}

/// Tunables; the defaults suit production.
#[derive(Clone, Debug)]
pub struct Options {
    pub mirror: MirrorConfig,
    /// How often a repo's owner compares the host's branches, merge requests and issues with
    /// roll's when the host delivers webhooks (a backstop for missed deliveries).
    pub reconcile_every: Duration,
    /// …and when it doesn't (a plain remote, a hook roll couldn't make): the only way roll hears.
    pub poll_every: Duration,
    /// How long a webhook is handled before the host gets 202 and it finishes in the background.
    pub webhook_budget: Duration,
    /// The most merge requests and issues one look reads, and the most bytes of them: a look
    /// handles them page by page and stops there, and the next goes on from the host's cursor.
    pub list_max_items: usize,
    pub list_max_bytes: usize,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            mirror: MirrorConfig::default(),
            reconcile_every: Duration::from_secs(10 * 60),
            poll_every: Duration::from_secs(60),
            webhook_budget: Duration::from_secs(8),
            list_max_items: 5_000,
            list_max_bytes: 64 << 20,
        }
    }
}

/// What a node keeps for connected repos: their running mirrors, imports and reconcilers.
#[derive(Default)]
pub struct Hosts {
    opts: RwLock<Options>,
    connector: RwLock<Option<Arc<dyn Connector>>>,
    clients: Mutex<Option<(reqwest::Client, code_git::Client)>>,
    pub(crate) mirrors: Mutex<HashMap<String, mpsc::UnboundedSender<mirror::Cmd>>>,
    pub(crate) imports: Mutex<HashSet<String>>,
    pub(crate) reconcilers: Mutex<HashSet<String>>,
    /// One handler of a repo's deliveries at a time; reconciling holds it too.
    pub(crate) locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// One send to a repo's host at a time ([`outbox`]).
    pub(crate) outbox_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// What hosts said about who can push, for a short while ([`trust`]).
    pub(crate) vouched: trust::Vouched,
    /// Where each repo's rotation of merge requests to read verdicts of again goes on
    /// ([`sync`]'s `verdicts_again`).
    pub(crate) verdict_cursor: Mutex<HashMap<String, String>>,
    started: std::sync::atomic::AtomicBool,
}

impl Hosts {
    pub(crate) fn opts(&self) -> Options {
        self.opts.read().clone()
    }

    pub(crate) fn lock(&self, repo_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.locks.lock().entry(repo_id.to_string()).or_default().clone()
    }
}

/// How long a request to a host's API may take.
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
/// How long git waits to connect to a host, and for the next bytes of an answer. A fetch has no
/// limit on the whole: a big history's batch takes as long as it takes, but never stalls.
pub(crate) const GIT_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const GIT_IDLE_TIMEOUT: Duration = Duration::from_secs(120);

impl Code {
    /// Tests: the hosts' tunables.
    #[doc(hidden)]
    pub fn set_host_options(&self, opts: Options) {
        *self.hosts.opts.write() = opts;
    }

    /// Tests: make connections' forges with `connector` instead of `code_forge::connect`.
    #[doc(hidden)]
    pub fn set_host_connector(&self, connector: Arc<dyn Connector>) {
        *self.hosts.connector.write() = Some(connector);
    }

    /// Hosts' base URLs and plain remotes may be loopback and private addresses
    /// (`ROLL_CODE_HOSTS_ALLOW_PRIVATE`; unset: only on an open local daemon).
    pub(crate) fn private_hosts_allowed(&self) -> bool {
        self.config.allow_private_hosts.unwrap_or(!self.config.locked())
    }

    /// The clients every request to a tenant's host goes through, git's too: names that resolve
    /// to private addresses are refused on every connection (unless allowed), no redirects.
    pub(crate) fn host_clients(&self) -> Result<(reqwest::Client, code_git::Client)> {
        let mut c = self.hosts.clients.lock();
        if let Some(c) = c.as_ref() {
            return Ok(c.clone());
        }
        let guarded = |b: reqwest::ClientBuilder| {
            let b = b.redirect(reqwest::redirect::Policy::none()).user_agent("roll-code");
            let b = if self.private_hosts_allowed() { b } else { b.dns_resolver(roll_net::PublicOnly).no_proxy() };
            b.build().map_err(|e| Error::Internal(e.into()))
        };
        let http = guarded(reqwest::Client::builder().timeout(HTTP_TIMEOUT))?;
        let git_http = guarded(reqwest::Client::builder().connect_timeout(GIT_CONNECT_TIMEOUT).read_timeout(GIT_IDLE_TIMEOUT))?;
        let git = code_git::Client::with_http(git_http, code_git::Limits::default());
        *c = Some((http.clone(), git.clone()));
        Ok((http, git))
    }

    /// Tests: the client every request to a tenant's host goes through.
    #[doc(hidden)]
    pub fn host_http(&self) -> Result<reqwest::Client> {
        Ok(self.host_clients()?.0)
    }

    /// A URL a tenant chose, checked before anything is sent to it: HTTPS (HTTP too where private
    /// hosts are allowed), no credentials, and not a private address written as a literal (which
    /// skips the guarded resolver).
    pub(crate) fn check_host_url(&self, s: &str) -> Result<url::Url> {
        let u = code_forge::base_url(s).map_err(|e| Error::Invalid(e.to_string()))?;
        let private_ok = self.private_hosts_allowed();
        if u.scheme() != "https" && !private_ok {
            return Err(Error::Invalid("the host's URL must be an https:// address".into()));
        }
        if !private_ok && roll_net::literal_private_host(&u) {
            return Err(Error::Invalid("the host's URL is a private address".into()));
        }
        Ok(u)
    }

    pub(crate) fn host_connector(&self) -> Arc<dyn Connector> {
        self.hosts.connector.read().clone().unwrap_or_else(|| Arc::new(Forges))
    }

    /// A [`Forge`] for `kind` at `base` with `login`.
    pub(crate) fn host_forge(&self, kind: HostKind, base: &str, login: Option<Login>) -> Result<Arc<dyn Forge>> {
        self.check_host_url(base)?;
        let (http, _) = self.host_clients()?;
        self.host_connector().connect(kind, http, base, login).map_err(forge_error)
    }

    /// The forge a connected repo goes through: its connection's, or its own plain remote's.
    pub(crate) fn repo_forge(&self, r: &RepoRow, remote: &Remote) -> Result<Arc<dyn Forge>> {
        let login = match &remote.connection {
            Some(id) => Some(connections::login(self, id, &r.owner_id)?),
            None => connections::repo_login(self, &r.id)?,
        };
        self.host_forge(remote.kind, &remote.base_url, login)
    }
}

/// A host's error as roll's: what it says, never a credential (hosts' errors carry none).
pub(crate) fn forge_error(e: code_forge::ForgeError) -> Error {
    use code_forge::ForgeError as F;
    match e {
        F::NotFound => Error::NotFound("the repository on the host (or the credentials can't see it)".into()),
        F::Unauthorized => Error::Unprocessable("the host refused the credentials".into()),
        F::Unsupported { .. } | F::Invalid(_) | F::TooMany(_) => Error::Unprocessable(e.to_string()),
        F::Refused { .. } => Error::Unprocessable(e.to_string()),
        F::RateLimited { .. } | F::Transient(_) | F::Incomplete(_) => Error::Internal(anyhow::Error::new(e)),
    }
}

/// Start the hosts' background work on this node: the inbox's poll, and each connected repo it
/// owns. Idempotent; needs a Tokio runtime.
pub(crate) fn start(code: &Arc<Code>) {
    if tokio::runtime::Handle::try_current().is_err() || code.hosts.started.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    inbox::start_poll(code);
    match remote_repos(code) {
        Ok(repos) => {
            for r in repos {
                if code.owns_repo(&r.id) {
                    resume(code, &r);
                }
            }
        }
        Err(e) => tracing::warn!(error = %e, "reading repos connected to hosts"),
    }
}

/// Start what a connected repo needs on its owner: its import if unfinished, else its mirror and
/// reconciler; a disconnected repo's stop. Idempotent.
pub(crate) fn resume(code: &Arc<Code>, r: &RepoRow) {
    let Some(remote) = remote_of(r) else { return };
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    {
        let (code2, id) = (code.clone(), r.id.clone());
        let t = tokio::spawn(async move { inbox::process_due(&code2, &id).await });
        code.track(&r.id, t.abort_handle());
    }
    if !remote.connected {
        forget(code, &r.id);
        return;
    }
    code.kick_deliveries();
    match r.import.as_ref().and_then(|i| i.get("state")).and_then(serde_json::Value::as_str) {
        Some("done") => {
            missed::start(code, &r.id);
            mirror::start(code, &r.id);
            sync::start_reconcile(code, &r.id, true);
        }
        _ => sync::start_import(code, &r.id),
    }
}

/// The repo moved to another node, or was deleted or disconnected: its work stops here (its
/// tasks are aborted by the caller).
pub(crate) fn forget(code: &Code, repo_id: &str) {
    code.hosts.mirrors.lock().remove(repo_id);
    code.hosts.imports.lock().remove(repo_id);
    code.hosts.reconcilers.lock().remove(repo_id);
}

/// What a freshly made repo connected to a host starts with.
pub(crate) struct Prepared {
    pub kind: HostKind,
    pub default_branch: Option<String>,
    pub private: bool,
    pub remote: Remote,
    /// A plain remote's own login, sealed to the repo once it has an id.
    pub login: Option<Login>,
}

/// `source: {host: {connection, path}}` or `source: {git: {url, username?, token?}}` of a new
/// repo of `owner_id`: the host's word on it, checked with the credentials.
pub(crate) async fn prepare(code: &Code, owner_id: &str, source: &serde_json::Value) -> Result<Prepared> {
    let s = |v: &serde_json::Value, k: &str| v.get(k).and_then(serde_json::Value::as_str).map(str::trim).filter(|x| !x.is_empty()).map(str::to_string);
    let (kind, base, path, connection, login) = if let Some(h) = source.get("host") {
        let (Some(id), Some(path)) = (s(h, "connection"), s(h, "path")) else {
            return Err(Error::Invalid("source.host needs connection and path".into()));
        };
        let c = connections::get(code, &id)?.filter(|c| c.owner_id == owner_id).ok_or_else(|| Error::NotFound(format!("host connection {id}")))?;
        let login = connections::login(code, &id, owner_id)?;
        (c.kind, c.base_url, path.trim_matches('/').to_string(), Some(id), Some(login))
    } else if let Some(g) = source.get("git") {
        let url = s(g, "url").ok_or_else(|| Error::Invalid("source.git needs url".into()))?;
        let u = code.check_host_url(&url)?;
        let path = u.path().trim_matches('/').to_string();
        if path.is_empty() {
            return Err(Error::Invalid("source.git.url names a repository (https://host/path.git)".into()));
        }
        let base = crate::kept::origin(u.as_str());
        let login = s(g, "token").map(|t| Login { username: s(g, "username"), token: code_forge::Secret::new(t), ..Default::default() });
        (HostKind::Git, base, path, None, login)
    } else {
        return Err(Error::Invalid("source must be \"native\", {github: {…}}, {host: {connection, path}} or {git: {url}}".into()));
    };
    let forge = code.host_forge(kind, &base, login.clone())?;
    let repo = forge.repository(&code_forge::RepoPath(path.clone())).await.map_err(forge_error)?;
    // Where git will go is the host's answer: checked as the tenant's URL it is.
    code.check_host_url(&repo.clone_url)?;
    // Once the credentials proved they reach it, and only among the owner's own repos: another
    // owner may connect the same repository with credentials of their own (each mirror pushes
    // with a compare-and-swap and ingests the other's pushes), and is never named here.
    let id = Some(repo.id.as_str()).filter(|id| !id.is_empty());
    if let Some(r) = remote_repos(code)?
        .into_iter()
        .find(|r| r.owner_id == owner_id && remote_of(r).is_some_and(|rm| rm.connected && rm.matches(kind, &base, id, repo.path.as_str())))
    {
        return Err(Error::Conflict(format!("{} is already connected as {}", repo.web_url, r.full_name())));
    }
    let default_branch = match repo.default_branch.clone() {
        Some(b) => Some(b),
        // A plain remote says it over git: its `HEAD`, read with the login (which checks it).
        None => {
            let (_, git) = code.host_clients()?;
            let creds = forge.git_credentials(&repo.path).await.map_err(forge_error)?.map(git_creds);
            let refs = git.ls_refs(&repo.clone_url, creds.as_ref()).await.map_err(|e| Error::Unprocessable(format!("reading the remote: {}", without_url(&e))))?;
            refs.head.as_deref().and_then(|h| h.strip_prefix("refs/heads/")).map(str::to_string)
        }
    };
    let protected = match &default_branch {
        Some(b) => forge.branch_protected(&repo.path, b).await.unwrap_or(None),
        None => None,
    };
    let remote = Remote {
        kind,
        connection,
        base_url: base,
        path: repo.path.0.clone(),
        id: Some(repo.id.clone()).filter(|id| !id.is_empty()),
        web_url: repo.web_url.clone(),
        clone_url: repo.clone_url.clone(),
        mirror: MirrorView { state: "pending".into(), ..Default::default() },
        remote_head: None,
        connected: true,
        private: Some(repo.private),
        default_branch_protected: protected,
        hook_id: None,
        catching_up: None,
        notes: Vec::new(),
        product: None,
        installation_id: None,
    };
    Ok(Prepared { kind, default_branch, private: repo.private, remote, login: if kind == HostKind::Git { login } else { None } })
}

/// The repo was just made from [`prepare`]: keep its own login, then import it on its owner.
pub(crate) fn connected(code: &Arc<Code>, r: &RepoRow, login: Option<Login>) -> Result<()> {
    if let Some(l) = login {
        connections::set_repo_login(code, &r.id, &l)?;
    }
    if code.cluster().is_some() && !code.owns_repo(&r.id) {
        code.kick_owner(&r.id);
        return Ok(());
    }
    sync::start_import(code, &r.id);
    Ok(())
}

impl Code {
    /// `PUT /v1/code/repos/{owner}/{repo}/remote` `{connection?, username?, token?}`: connect a
    /// repo to its host again, through another of the owner's connections of the same kind (a
    /// rotated token, another account), the one it has (`{}`: after the host gave access back), or,
    /// for a plain remote, with a new login. The host must show the repository (by its id, so a
    /// renamed one is found) before anything changes; then the mirror, the hook and the reconcile
    /// start again on the repo's owner.
    pub async fn reconnect_repo(self: &Arc<Self>, caller: &Caller, owner: &str, name: &str, input: &serde_json::Value) -> Result<RepoRow> {
        let r = self.writable(caller, owner, name)?;
        self.check_manage(caller, &r)?;
        let rm = remote_of(&r).ok_or_else(|| Error::Invalid(format!("{} isn't connected to a host (GitHub's App reconnects through its installation)", r.full_name())))?;
        let s = |k: &str| input.get(k).and_then(serde_json::Value::as_str).map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
        let connection = match (rm.kind, s("connection")) {
            (HostKind::Git, Some(_)) => return Err(Error::Invalid("a plain git remote has no connection: give username and token".into())),
            (HostKind::Git, None) => None,
            (_, Some(id)) => {
                let c = connections::get(self, &id)?.filter(|c| c.owner_id == r.owner_id).ok_or_else(|| Error::NotFound(format!("host connection {id}")))?;
                if c.kind != rm.kind || !same_base(&c.base_url, &rm.base_url) {
                    return Err(Error::Invalid(format!("{id} is a connection to {}, not to {}", c.base_url, rm.base_url)));
                }
                Some(id)
            }
            (_, None) => Some(rm.connection.clone().ok_or_else(|| Error::Invalid("connection is required".into()))?),
        };
        let login = match &connection {
            Some(id) => Some(connections::login(self, id, &r.owner_id)?),
            None => match s("token") {
                Some(t) => Some(Login { username: s("username"), token: code_forge::Secret::new(t), ..Default::default() }),
                None => connections::repo_login(self, &r.id)?,
            },
        };
        let forge = self.host_forge(rm.kind, &rm.base_url, login.clone())?;
        let by = match (&rm.id, rm.kind) {
            (Some(id), k) if k != HostKind::Git => id.clone(),
            _ => rm.path.clone(),
        };
        let asked = crate::db::now();
        let repo = match forge.repository(&code_forge::RepoPath(by)).await {
            // A host that can't find it by id now (Bitbucket Data Center past the repositories it
            // reads for that): by its path.
            Err(code_forge::ForgeError::Unsupported { .. }) => forge.repository(&code_forge::RepoPath(rm.path.clone())).await,
            found => found,
        };
        if let Some(id) = &connection {
            connections::heard(self, id, asked, &repo);
        }
        let repo = repo.map_err(forge_error)?;
        self.check_host_url(&repo.clone_url)?;
        if rm.kind == HostKind::Git {
            // The remote must take the login too: its refs, read with it.
            let (_, git) = self.host_clients()?;
            let creds = forge.git_credentials(&repo.path).await.map_err(forge_error)?.map(git_creds);
            git.ls_refs(&repo.clone_url, creds.as_ref()).await.map_err(|e| Error::Unprocessable(format!("reading the remote: {}", without_url(&e))))?;
            if let (Some(l), true) = (&login, s("token").is_some()) {
                connections::set_repo_login(self, &r.id, l)?;
            }
        }
        // Another connection may be another account, with other rights: ask the host again.
        trust::forget(self, &r.id);
        update_remote(self, &r.id, |m| {
            m.connection = connection.clone();
            m.connected = true;
            m.path = repo.path.0.clone();
            m.web_url = repo.web_url.clone();
            m.clone_url = repo.clone_url.clone();
            m.private = Some(repo.private);
            m.mirror.state = "pending".into();
            m.mirror.error = None;
        })?;
        let r = self.repo_by_id(&r.id)?;
        if self.cluster().is_some() && !self.owns_repo(&r.id) {
            self.kick_owner(&r.id);
        } else if r.import.as_ref().and_then(|i| i["state"].as_str()) == Some("done") {
            let side = sync::HostSide::of(self, &r)?;
            sync::hook(self, &r, &side).await;
            resume(self, &self.repo_by_id(&r.id)?);
        } else {
            resume(self, &r);
        }
        self.repo_by_id(&r.id)
    }
}

impl Code {
    /// `POST /v1/code/repos/{owner}/{repo}/import`: import a connected repo's history again after
    /// its import failed (GitHub's App or another host). It goes on from what the last attempt
    /// stored ([`ingest::import_history`]). One that's running is left to run; one that's done
    /// is a 409.
    pub async fn retry_import(self: &Arc<Self>, caller: &Caller, owner: &str, name: &str) -> Result<RepoRow> {
        let r = self.writable(caller, owner, name)?;
        self.check_manage(caller, &r)?;
        let connected = crate::github::link_of(&r).map(|l| l.connected).or_else(|| remote_of(&r).map(|m| m.connected));
        match connected {
            None => return Err(Error::Invalid(format!("{} isn't imported from a host", r.full_name()))),
            Some(false) => return Err(Error::Conflict(format!("{} is disconnected from its host: connect it again first", r.full_name()))),
            Some(true) => {}
        }
        match r.import.as_ref().and_then(|i| i.get("state")).and_then(serde_json::Value::as_str) {
            Some("error") => {}
            Some("importing") => return Ok(r),
            _ => return Err(Error::Conflict(format!("{}'s import isn't failed", r.full_name()))),
        }
        let commits = r.import.as_ref().and_then(|i| i["commits"].as_u64()).unwrap_or(0) as usize;
        crate::github::set_import(self, &r.id, "importing", commits, None, None);
        let r = self.repo_by_id(&r.id)?;
        if self.cluster().is_some() && !self.owns_repo(&r.id) {
            self.kick_owner(&r.id);
        } else {
            crate::github::resume(self, &r);
            resume(self, &r);
        }
        Ok(r)
    }
}

/// A deleted repo: its hook on the host goes (best effort), then its keys and deliveries.
pub(crate) async fn deleted(code: &Code, r: &RepoRow) -> Result<()> {
    forget(code, &r.id);
    if let Some(remote) = remote_of(r)
        && let Some(hook) = &remote.hook_id
        && let Ok(forge) = code.repo_forge(r, &remote)
        && let Err(e) = forge.remove_hook(&remote.repo_path(), hook).await
    {
        tracing::warn!(repo = %r.full_name(), error = %e, "removing roll's webhook from the host");
    }
    code.db.write(|c| {
        c.execute("DELETE FROM host_repo_keys WHERE repo_id = ?", [&r.id])?;
        c.execute("DELETE FROM host_inbox WHERE repo_id = ?", [&r.id])?;
        c.execute("DELETE FROM host_deliveries WHERE repo_id = ?", [&r.id])?;
        c.execute("DELETE FROM review_deliveries WHERE app_id = ?", [outbox::target(&r.id)])?;
        Ok(())
    })?;
    Ok(())
}

pub(crate) fn git_creds(c: code_forge::GitCredentials) -> code_git::Credentials {
    code_git::Credentials { username: c.username, password: c.password.expose().to_string(), vouched: false }
}

/// A git client error without the URL it names (a URL never carries credentials here, but it is
/// the tenant's, and errors are shown).
pub(crate) fn without_url(e: &anyhow::Error) -> String {
    match e.downcast_ref::<reqwest::Error>() {
        Some(r) => r.to_string().split(" for url").next().unwrap_or("request failed").to_string(),
        None => e.to_string(),
    }
}

/// `GET /v1/code/hosts`: the hosts roll connects to, what each can do, and what connecting
/// needs.
pub fn kinds() -> serde_json::Value {
    let list: Vec<serde_json::Value> = HostKind::ALL
        .into_iter()
        .map(|k| {
            serde_json::json!({
                "kind": k,
                "name": k.display(),
                "available": k == HostKind::GitHub || code_forge::available(k),
                "connect": if k == HostKind::GitHub { "app" } else if k == HostKind::Git { "remote" } else { "token" },
                "default_base_url": k.default_base_url(),
                "needs_base_url": k.default_base_url().is_none() && k != HostKind::Git,
                "needs_workspace": k.needs_workspace(),
                "features": code_forge::features(k),
            })
        })
        .collect();
    serde_json::json!({ "hosts": list })
}
