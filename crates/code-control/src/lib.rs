//! roll code control plane: owners and repos, changes, work items, checks, previews, the event
//! feed and the HTTP API (`/v1/code`, `/git`). Code itself lives in code-store; the git wire
//! protocol is code-git. See docs/code/architecture.md and docs/code/http-api.md.

pub mod agents;
pub mod ai;
pub mod api;
pub mod archive;
pub mod authors;
pub mod bots;
pub mod broken;
pub mod ci;
pub mod ci_runners;
pub mod chatops;
mod change_reads;
pub mod checkout;
pub mod cluster;
mod clone_packs;
pub mod prepared;
mod preview_readers;
pub mod db;
mod diff_room;
mod documents;
pub mod ext;
pub mod feed;
pub mod pricing;
pub mod profile;
pub mod git;
pub mod kept;
pub mod leaks;
pub mod github;
pub mod hosts;
pub mod inbox;
mod files_room;
mod apart;
pub mod places;
mod intake;
mod mcp_room;
pub mod mine;
pub mod reactions;
pub mod viewed;
pub mod attachments;
pub mod mail;
pub mod closes;
pub mod squash;
pub(crate) mod auto_land;
pub mod releases;
pub mod milestones;
pub mod collaborators;
pub mod saved_replies;
mod secret_leaks;
mod unstored;
pub mod mcp;
pub mod mcp_flow;
pub mod mcp_policy;
pub mod model;
pub mod names;
pub mod orgs;
pub mod queue;
mod reads;
mod reseal;
mod render;
mod render_room;
mod revert;
pub mod review;
mod service;
pub mod stars;
pub mod settings;
pub mod streams;
pub mod trackers;
pub mod webhooks;

pub use ext::{About, AppsReach, Asker, Billing, JobEnd, Warmth, Cause, CredentialValue, FlowPolicy, FoundLeak, GrantReach, Marked, Platform, PreviewBackend, PreviewKeys, ProfileSecrets, TurnGrant, PushScan, Ran, RanOn, Refused, Reread, Revealed, RunOutcome, Runner, SecretEnv, SecretsAsker, Stage, StoreCredential, StoreTarget, StoredCredential, Timings, Tree};
pub use orgs::{AffiliatedOrg, Affiliations, MadeOrg, NameKept, OrgAccess, OrgPeople, OrgPerson, OrgReach, OrgRefusal, Orgs, PublicOrg, RepoPermission};
pub use service::{FileWrite, LandOutcome, WriteFiles};
/// A bot's turn's platform grant's rules (docs/code/bots.md §5.14), for tests that mint one as roll code would.
pub use bots::platform::rules as turn_rules;

use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use code_store::{ChangesetId, Store};
use parking_lot::{Mutex, RwLock};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::hash::Hash;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::broadcast;

#[derive(Clone)]
pub struct Config {
    /// State directory: `<home>/code/control.db` and code-store's `<home>/code/code.db`.
    pub home: PathBuf,
    /// Admin token (`ROLL_CODE_TOKEN`). Without one (and without `operator_token`) the API is
    /// open, like the rest of the local daemon: every caller is an admin.
    pub admin_token: Option<String>,
    /// The operator's token (`ROLL_ADMIN_TOKEN`), an admin like `admin_token`, which keeps
    /// working next to it.
    pub operator_token: Option<roll_auth::AdminToken>,
    /// Where this API is reachable from outside (README image links).
    pub api_url: String,
    /// Base of clone URLs: `{git_url}/{owner}/{repo}.git`.
    pub git_url: String,
    /// Where the web app serves `/{owner}/{repo}`.
    pub web_url: String,
    /// Shown in `GET /v1/code`.
    pub storage: String,
    /// Most paths `/paths` returns (the file finder); past it the list is `truncated`.
    pub max_paths: usize,
    /// Review apps' webhooks may go to loopback and private addresses. `None`: only on an open
    /// local daemon (no admin token).
    pub allow_private_webhooks: Option<bool>,
    /// Owners' own reviewer providers (`base_url`) may be loopback and private addresses.
    /// `None`: only on an open local daemon (no admin token).
    pub allow_private_providers: Option<bool>,
    /// Hosts' base URLs and plain git remotes (`hosts`) may be loopback and private addresses,
    /// over plain HTTP too (`ROLL_CODE_HOSTS_ALLOW_PRIVATE`). `None`: only on an open local
    /// daemon (no admin token).
    pub allow_private_hosts: Option<bool>,
    /// First retry delay of a failed review-app delivery (then ×3 per attempt, at most 6 h).
    pub review_app_retry_ms: u64,
    /// roll's own reviewer: providers, keys, prices (`ai::AiConfig::from_env`).
    pub review: ai::AiConfig,
    /// The node's room for what requests' bodies take; without one, hosts' deliveries (`intake`) and MCP's messages (`mcp_room`) have rooms of their own.
    pub room: Option<Arc<budget::room::Room>>,
    /// Most server-sent event streams one caller may hold open (`/events`, MCP event streams):
    /// a token, or an anonymous client address.
    pub max_streams_per_caller: usize,
    /// Most event streams open at once, for everyone.
    pub max_streams: usize,
    /// Key anonymous streams by the first `X-Forwarded-For` address (only behind a proxy that
    /// sets it; otherwise a client could pick its own bucket).
    pub trust_forwarded_for: bool,
    /// Where model gateways' public addresses are served (`https://gateway.roll.sh`: each gateway is
    /// `https://<slug>.gateway.roll.sh`, and `roll connect` asks the bare domain;
    /// docs/code/gateway.md, "The public address"). `None`: not on this roll.
    pub gateway_public_url: Option<String>,
    /// What sandboxes' previews are under (`agents/sandbox/ports.rs`): `https://roll.site` opens
    /// them at `https://sbx-<machine>-<port>.roll.site`. `None`: there are none.
    pub sandbox_preview_url: Option<String>,
    /// How long a search waits for a repo's code index before answering 503 (a first build, or a
    /// big landing, goes on in the background).
    pub search_index_wait_ms: u64,
    /// How long a deep review waits for it before going on without repository context.
    pub review_index_wait_ms: u64,
    /// Both databases on one Postgres (schemas `code_store` and `code_control`); `None` keeps
    /// them in SQLite under `home` (one node).
    pub database: Option<DatabaseConfig>,
    /// Run as one node of a cluster (docs/code/cluster.md). Needs `database` and S3.
    pub cluster: Option<roll_cluster::ClusterConfig>,
    /// Where the cluster keeps membership and leases (code's own database by default).
    pub cluster_backend: ClusterBackend,
    /// Tests only: a cluster whose nodes share one process may use SQLite and a local object
    /// directory.
    #[doc(hidden)]
    pub cluster_single_host: bool,
    /// Memory every git request together may hold: one budget for the whole node.
    pub git_memory_budget_bytes: u64,
    /// Publish signed checkout roots and report each build. Off unless a sink is installed.
    pub checkout_roots: Option<fn(prepared::Metrics)>,
    /// Most one git request may hold (`None`: three quarters of the budget).
    pub git_max_request_memory_bytes: Option<u64>,
    /// How long a git request waits for memory before it fails as busy.
    pub git_memory_wait: std::time::Duration,
    /// How long a client may take to say what it wants to read: it has a place to start meanwhile. (A push has the time it needs.)
    pub git_asks_within: std::time::Duration,
    /// How long a client may take nothing of an archive before its download ends.
    pub archive_stall: std::time::Duration,
    /// In a cluster: an owner gives up a repo it has served no request for and run no work for
    /// this long (and that has none waiting), so leases don't pile up; the next request takes
    /// it again.
    pub repo_idle_release: std::time::Duration,
    /// roll-hosted sandboxes for roll code agents: the backend, sizes and limits
    /// (`agents::sandbox::SandboxConfig::from_env`).
    pub sandboxes: agents::sandbox::SandboxConfig,
    /// How roll CI tries again when it couldn't run a check itself (docs/code/ci-decisions.md).
    pub ci_retry: ci::Retry,
    /// roll CI's run records, logs and metering (docs/code/ci-runs.md).
    pub ci_runs: ci::RunsConfig,
    /// CI runners' leases and waits (docs/code/ci-runners.md).
    pub ci_runners: ci_runners::RunnerConfig,
    /// roll's own machines for checks (docs/code/ci-hosted.md); `None`: checks run on this server's
    /// own runner.
    pub ci_hosted: Option<ci_runners::hosted::HostedConfig>,
    /// GitHub Actions jobs on roll's own machines (docs/code/ci-actions.md); `None`: none run here.
    pub ci_actions: Option<ci_runners::actions::ActionsConfig>,
    /// The most of a branch's own commits a merge base walk reads ([`review::MergeBase::TooFar`]
    /// past it).
    pub merge_base_walk: usize,
    /// How long a person's email about one pull request or issue waits for more to say before it
    /// goes (`mail.rs`): what happens in that window is one mail.
    pub mail_window_ms: i64,
    /// Whether a bot's trusted turn may run in `full_access` on its own sandbox at all
    /// (`agents::policy::full_access`; docs/code/bots.md, "Its own sandbox"). Off: no deployment
    /// sets it until providers run as a user of their own (agent.db's 0600 isn't isolation from
    /// them); turning it on is its own change. Tests turn it on to exercise the lowering.
    pub bots_full_access: bool,
}

/// What `Debug` shows for a key, a token or a secret.
pub(crate) const REDACTED: &str = "<redacted>";

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Every field by name, so a new one can't skip this.
        let Config {
            home,
            admin_token,
            operator_token,
            api_url,
            git_url,
            web_url,
            storage,
            max_paths,
            allow_private_webhooks,
            allow_private_providers,
            allow_private_hosts,
            review_app_retry_ms,
            review,
            room,
            max_streams_per_caller,
            max_streams,
            trust_forwarded_for,
            gateway_public_url,
            sandbox_preview_url,
            search_index_wait_ms,
            review_index_wait_ms,
            database,
            cluster,
            cluster_backend,
            cluster_single_host,
            git_memory_budget_bytes,
            checkout_roots,
            git_max_request_memory_bytes,
            git_memory_wait,
            git_asks_within,
            archive_stall,
            repo_idle_release,
            sandboxes,
            ci_retry,
            ci_runs,
            ci_runners,
            ci_hosted,
            ci_actions,
            merge_base_walk,
            mail_window_ms,
            bots_full_access,
        } = self;
        f.debug_struct("Config")
            .field("home", home)
            .field("admin_token", &admin_token.as_ref().map(|_| REDACTED))
            .field("operator_token", operator_token)
            .field("api_url", api_url)
            .field("git_url", git_url)
            .field("web_url", web_url)
            .field("storage", storage)
            .field("max_paths", max_paths)
            .field("allow_private_webhooks", allow_private_webhooks)
            .field("allow_private_providers", allow_private_providers)
            .field("allow_private_hosts", allow_private_hosts)
            .field("review_app_retry_ms", review_app_retry_ms)
            .field("review", review)
            .field("room", room)
            .field("max_streams_per_caller", max_streams_per_caller)
            .field("max_streams", max_streams)
            .field("trust_forwarded_for", trust_forwarded_for)
            .field("gateway_public_url", gateway_public_url)
            .field("sandbox_preview_url", sandbox_preview_url)
            .field("search_index_wait_ms", search_index_wait_ms)
            .field("review_index_wait_ms", review_index_wait_ms)
            .field("database", database)
            .field("cluster", cluster)
            .field("cluster_backend", cluster_backend)
            .field("cluster_single_host", cluster_single_host)
            .field("checkout_roots", &checkout_roots.is_some())
            .field("git_memory_budget_bytes", git_memory_budget_bytes)
            .field("git_max_request_memory_bytes", git_max_request_memory_bytes)
            .field("git_memory_wait", git_memory_wait)
            .field("git_asks_within", git_asks_within)
            .field("archive_stall", archive_stall)
            .field("repo_idle_release", repo_idle_release)
            .field("sandboxes", sandboxes)
            .field("ci_retry", ci_retry)
            .field("ci_runners", ci_runners)
            .field("ci_hosted", ci_hosted)
            .field("ci_actions", ci_actions)
            .field("ci_runs", ci_runs)
            .field("merge_base_walk", merge_base_walk)
            .field("mail_window_ms", mail_window_ms)
            .field("bots_full_access", bots_full_access)
            .finish()
    }
}

/// Where a cluster keeps its membership and leases (docs/code/cluster.md, "Backends"). Only
/// leases and membership move: code's data stays in `Config::database` either way.
#[derive(Clone, Debug, Default)]
pub enum ClusterBackend {
    /// Code's own database (Postgres in a cluster): tables `code_nodes` and `code_leases`.
    #[default]
    Database,
    /// One DynamoDB table (`roll-cluster` in the cloud).
    DynamoDb(roll_cluster::DynamoDbConfig),
    /// Nodes of one process sharing a store (tests).
    Memory(roll_cluster::MemoryStore),
}

/// roll code's Postgres: both databases in one, as two schemas.
#[derive(Clone)]
pub struct DatabaseConfig {
    /// `postgres://user:pass@host:5432/db?sslmode=require`.
    pub url: String,
    /// Connections each database's pool opens at most.
    pub connections: usize,
    /// More CA certificates (PEM) to trust besides the system's.
    pub ca: Option<PathBuf>,
    /// code-store's schema (`code_store`).
    pub store_schema: String,
    /// code-control's schema (`code_control`); the cluster's tables live there too.
    pub control_schema: String,
}

impl DatabaseConfig {
    pub fn new(url: impl Into<String>) -> DatabaseConfig {
        DatabaseConfig { url: url.into(), connections: 16, ca: None, store_schema: "code_store".into(), control_schema: "code_control".into() }
    }

    pub(crate) fn options(&self, connections: usize) -> code_sql::PgOptions {
        code_sql::PgOptions { max_connections: connections.max(1), ca: self.ca.clone(), ..code_sql::PgOptions::default() }
    }
}

impl std::fmt::Debug for DatabaseConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The URL may carry a password.
        let url = match url::Url::parse(&self.url) {
            Ok(mut u) if u.password().is_some() => {
                let _ = u.set_password(Some("redacted"));
                u.to_string()
            }
            Ok(u) => u.to_string(),
            Err(_) => "<unparsable>".into(),
        };
        f.debug_struct("DatabaseConfig")
            .field("url", &url)
            .field("connections", &self.connections)
            .field("ca", &self.ca)
            .field("store_schema", &self.store_schema)
            .field("control_schema", &self.control_schema)
            .finish()
    }
}

impl Config {
    /// Whether callers need a token (an admin or operator token is set).
    pub fn locked(&self) -> bool {
        self.admin_token.is_some() || self.operator_token.is_some()
    }

    pub fn local(home: PathBuf) -> Config {
        Config {
            home,
            admin_token: None,
            operator_token: None,
            api_url: "http://127.0.0.1:7070".into(),
            git_url: "http://127.0.0.1:7070/git".into(),
            web_url: "http://localhost:3000".into(),
            storage: "local".into(),
            max_paths: 50_000,
            allow_private_webhooks: None,
            allow_private_providers: None,
            allow_private_hosts: None,
            review_app_retry_ms: 10_000,
            review: ai::AiConfig::default(),
            room: None,
            max_streams_per_caller: 32,
            max_streams: 10_000,
            trust_forwarded_for: false,
            gateway_public_url: None,
            sandbox_preview_url: None,
            search_index_wait_ms: 1_000,
            review_index_wait_ms: 60_000,
            database: None,
            cluster: None,
            cluster_backend: ClusterBackend::default(),
            cluster_single_host: false,
            git_memory_budget_bytes: 1 << 30,
            checkout_roots: None,
            git_max_request_memory_bytes: None,
            git_memory_wait: std::time::Duration::from_secs(30),
            git_asks_within: std::time::Duration::from_secs(30),
            archive_stall: std::time::Duration::from_secs(30),
            repo_idle_release: std::time::Duration::from_secs(30 * 60),
            sandboxes: agents::sandbox::SandboxConfig::default(),
            ci_retry: ci::Retry::default(),
            ci_runs: ci::RunsConfig::default(),
            ci_runners: ci_runners::RunnerConfig::default(),
            ci_hosted: None,
            ci_actions: None,
            merge_base_walk: review::MAX_MERGE_BASE_WALK,
            mail_window_ms: 60_000,
            // Off until providers run as a user of their own (docs/code/bots.md, "Its own sandbox").
            bots_full_access: false,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0} not found")]
    NotFound(String),
    #[error("{0}")]
    Invalid(String),
    /// An inline comment of a review that can't be placed: the 400 says which (`comment`, 0-based).
    #[error("comment {1}: {0}")]
    InvalidComment(String, usize),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Unprocessable(String),
    #[error("authentication required")]
    Unauthorized,
    #[error("{0}")]
    Forbidden(String),
    /// A renamed repo: where it lives now (`owner/name`).
    #[error("moved to {0}")]
    Moved(String),
    /// A renamed owner (an org, docs/orgs.md): its name now.
    #[error("moved to {0}")]
    OwnerMoved(String),
    /// A land that conflicted: the 409 body.
    #[error("conflict")]
    LandConflict(Value),
    /// The change can't land (or be queued) yet: a 422 with the reasons.
    #[error("{}", .0.iter().map(|b| b.message.as_str()).collect::<Vec<_>>().join("; "))]
    Blocked(Vec<model::Blocker>),
    /// The repo's code index is still being built (its first time): a 503 to retry.
    #[error("the code index for this repository is still being built; try again shortly")]
    Indexing,
    /// The database can't answer right now (no free connection, or the connection was lost
    /// while saving): a 503 to retry.
    #[error("{0}")]
    Unavailable(String),
    /// As many of these are going as may at once, of this caller's or in all ([`places`]): a 429 to try again in a moment.
    #[error("{0}")]
    Busy(&'static str),
    /// A plan limit refused it (roll billing's spend cap: a 402, `code: spend_cap_reached`; a
    /// machines quota: 429 or 403), with the limit for the canvas to name and link to billing.
    #[error("{}", .0.describe())]
    PlanLimited(Box<agents::sandbox::PlanLimit>),
    /// A refusal with a machine-readable `code` beside the message (roll bots' contract,
    /// docs/code/bots.md §8): the status, the code, the message.
    #[error("{2}")]
    Coded(u16, &'static str, String),
    /// A 403 that waits on another person's approval (roll secrets' approved reveals): its `code`
    /// and, a lasting one's, `lasting` and `project` to ask with.
    #[error("{0}")]
    ApprovalRequired(Box<roll_auth::approval::Approval>),
    #[error(transparent)]
    Internal(anyhow::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        if let Some(i) = e.downcast_ref::<code_store::Invalid>() {
            return Error::Invalid(i.0.clone());
        }
        if let Some(n) = e.downcast_ref::<code_store::NotFound>() {
            return Error::NotFound(n.0.clone());
        }
        if let Some(mapped) = e.chain().find_map(|c| c.downcast_ref::<code_sql::Error>()).and_then(db_error) {
            return mapped;
        }
        Error::Internal(e)
    }
}

impl From<code_sql::Error> for Error {
    fn from(e: code_sql::Error) -> Self {
        db_error(&e).unwrap_or_else(|| Error::Internal(e.into()))
    }
}

impl Error {
    /// `what` isn't there for whoever asked, unless that can't be told just now.
    pub(crate) fn or_not_found(self, what: impl FnOnce() -> String) -> Error {
        match self {
            e @ Error::Unavailable(_) => e,
            _ => Error::NotFound(what()),
        }
    }
}

/// What a database error means for the caller, when it isn't a plain 500.
fn db_error(e: &code_sql::Error) -> Option<Error> {
    match e {
        code_sql::Error::CommitUnknown(_) => Some(Error::Unavailable(
            "lost the database connection while saving; it may or may not have been saved, so check before retrying".into(),
        )),
        code_sql::Error::PoolTimeout(_) | code_sql::Error::Unavailable(_) => Some(Error::Unavailable("the database is busy; try again shortly".into())),
        e => e.callers_mistake().map(|why| Error::Invalid(why.into())),
    }
}

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let status = match &self {
            Error::NotFound(_) => StatusCode::NOT_FOUND,
            Error::Invalid(_) => StatusCode::BAD_REQUEST,
            Error::Conflict(_) => StatusCode::CONFLICT,
            Error::Unprocessable(_) => StatusCode::UNPROCESSABLE_ENTITY,
            Error::Unauthorized => StatusCode::UNAUTHORIZED,
            Error::Forbidden(_) => StatusCode::FORBIDDEN,
            Error::Moved(to) => {
                let (owner, name) = to.split_once('/').unwrap_or((to, ""));
                let mut r = (
                    StatusCode::MOVED_PERMANENTLY,
                    Json(json!({ "error": format!("moved to {to}"), "redirect": to })),
                )
                    .into_response();
                if let Ok(v) = HeaderValue::from_str(&format!("/v1/code/repos/{owner}/{name}")) {
                    r.headers_mut().insert(header::LOCATION, v);
                }
                return r;
            }
            Error::OwnerMoved(to) => {
                let mut r = (StatusCode::MOVED_PERMANENTLY, Json(json!({ "error": format!("moved to {to}"), "redirect": to }))).into_response();
                if let Ok(v) = HeaderValue::from_str(&format!("/v1/code/owners/{to}")) {
                    r.headers_mut().insert(header::LOCATION, v);
                }
                return r;
            }
            Error::LandConflict(body) => return (StatusCode::CONFLICT, Json(body.clone())).into_response(),
            Error::InvalidComment(msg, i) => return (StatusCode::BAD_REQUEST, Json(json!({ "error": format!("comment {i}: {msg}"), "comment": i }))).into_response(),
            Error::Blocked(blockers) => {
                let body = json!({ "error": self.to_string(), "blockers": blockers });
                return (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response();
            }
            Error::Indexing => {
                let mut r = (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "error": self.to_string(), "indexing": true }))).into_response();
                r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("30"));
                r.extensions_mut().insert(roll_cluster::Indexing);
                return r;
            }
            Error::Unavailable(_) => {
                tracing::warn!(error = %self, "code request: unavailable");
                let mut r = (StatusCode::SERVICE_UNAVAILABLE, Json(json!({ "error": self.to_string() }))).into_response();
                r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
                return r;
            }
            Error::Busy(why) => {
                let mut r = (StatusCode::TOO_MANY_REQUESTS, Json(json!({ "error": why, "code": "busy" }))).into_response();
                r.headers_mut().insert(header::RETRY_AFTER, HeaderValue::from_static("2"));
                return r;
            }
            Error::PlanLimited(l) => {
                let status = match l.code.as_str() {
                    "spend_cap_reached" => StatusCode::PAYMENT_REQUIRED,
                    _ if l.transient() => StatusCode::TOO_MANY_REQUESTS,
                    _ => StatusCode::FORBIDDEN,
                };
                let mut r = (status, Json(json!({ "error": self.to_string(), "code": l.code, "plan_limit": l }))).into_response();
                if let Some(s) = l.retry_after.filter(|_| l.transient())
                    && let Ok(v) = HeaderValue::from_str(&s.to_string())
                {
                    r.headers_mut().insert(header::RETRY_AFTER, v);
                }
                return r;
            }
            Error::Coded(status, code, msg) => {
                let status = StatusCode::from_u16(*status).unwrap_or(StatusCode::BAD_REQUEST);
                return (status, Json(json!({ "error": msg, "code": code }))).into_response();
            }
            Error::ApprovalRequired(a) => return (StatusCode::FORBIDDEN, Json(a.body())).into_response(),
            Error::Internal(e) => {
                tracing::error!(error = %e, "code request failed");
                return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "internal error" }))).into_response();
            }
        };
        (status, Json(json!({ "error": self.to_string() }))).into_response()
    }
}

/// Who is calling.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Caller {
    Admin,
    /// An owner token: the owner's id and name, and the token's name. A signed-in person's
    /// (`session_caller`) also carries what they reach of their orgs' owners (docs/orgs.md), read
    /// on the request; an owner token (`rlc_…`) is its owner's alone. A bot's token
    /// (`agent:<handle>`, docs/code/bots.md §4.1) carries the bot and its rights, read on the
    /// request: it owns and manages nothing.
    /// `repos`: a signed-in person's accepted collaborations (docs/code/collaborators.md), by repo
    /// id, read on the request as their orgs are; none for any other token.
    Owner { id: String, name: String, token: String, orgs: Orgs, bot: Option<Arc<bots::BotCaller>>, repos: collaborators::RepoGrants },
    /// A review app's token: it reads the repos it's installed on (`repos`; empty: all of its
    /// owner's) and reviews their changes, nothing else.
    App { id: String, owner_id: String, name: String, repos: Arc<Vec<String>> },
    Anonymous,
}

impl Caller {
    /// The agent an owner token is bound to: a token named `agent:<name>`. Such a token works
    /// code (reads, writes, changes, reviews as that agent, work items, landing) but can't
    /// manage its owner (tokens, review apps, billing, providers, webhooks, repo settings), and
    /// can't review as anyone else.
    pub fn agent(&self) -> Option<&str> {
        match self {
            Caller::Owner { bot: Some(b), .. } => Some(b.bot.handle.as_str()),
            Caller::Owner { token, .. } => token.strip_prefix("agent:").map(str::trim).filter(|a| !a.is_empty()),
            _ => None,
        }
    }

    pub fn identity(&self) -> Option<String> {
        match self {
            Caller::Admin => Some("admin".into()),
            Caller::Owner { name, .. } => Some(name.clone()),
            Caller::App { name, .. } => Some(format!("app:{name}")),
            Caller::Anonymous => None,
        }
    }
}

/// A small map that forgets everything when it fills up: derived values keyed by a head
/// changeset never go stale, they just stop being asked for.
pub(crate) struct Cache<K, V> {
    map: Mutex<HashMap<K, V>>,
    cap: usize,
}

impl<K: Hash + Eq, V: Clone> Cache<K, V> {
    fn new(cap: usize) -> Self {
        Cache { map: Mutex::new(HashMap::new()), cap }
    }
    pub(crate) fn get(&self, k: &K) -> Option<V> {
        self.map.lock().get(k).cloned()
    }
    pub(crate) fn put(&self, k: K, v: V) {
        let mut m = self.map.lock();
        if m.len() >= self.cap {
            m.clear();
        }
        m.insert(k, v);
    }
    /// Keep only the entries whose key passes `f`.
    pub(crate) fn retain(&self, f: impl Fn(&K) -> bool) {
        self.map.lock().retain(|k, _| f(k));
    }
}

/// A repo's landing settings and the default-branch head they were read at.
pub(crate) type SettingsAt = (Option<ChangesetId>, Arc<settings::Settings>);

/// Called with a GitHub App delivery's event name and body, once its signature checked out and
/// once per delivery (a redelivery of one already taken isn't passed on).
pub type GitHubListener = Arc<dyn Fn(&str, &[u8]) + Send + Sync>;

/// Where a repo's import state goes: its `owner/name`, `creating`, `ready` or `failed`, and why
/// it failed ([`Code::on_provisioning`]).
pub type ProvisioningHook = Arc<dyn Fn(&str, &str, Option<&str>) + Send + Sync>;

pub struct Code {
    pub config: Config,
    pub store: Arc<Store>,
    pub db: db::Db,
    events: broadcast::Sender<model::Event>,
    /// Which change a landing changeset came from, for the `landed` event.
    pub(crate) landing_changes: Cache<(String, ChangesetId), String>,
    pub(crate) summaries: Arc<reads::Summaries>,
    pub(crate) last_changes: Cache<(String, ChangesetId, String), Arc<HashMap<String, Value>>>,
    pub(crate) readmes: Cache<(String, ChangesetId, String), Option<(String, String)>>,
    /// Notebooks' rendered cells (`Code::notebook`), as `readmes` (their own: a README's key and
    /// a notebook's never meet).
    pub(crate) notebooks: Cache<(String, ChangesetId, String), Option<(String, String)>>,
    /// Changes an auto-land attempt runs for right now (one at a time each).
    pub(crate) auto_landing: Mutex<HashMap<String, bool>>,
    pub(crate) blames: Cache<(String, ChangesetId, String), Arc<Value>>,
    /// Where two changesets' histories meet (`Code::merge_base_with`): ids never change, and the
    /// walk's limits are the config's. Review status, the push scan and the secrets check ask
    /// again for every read of a change. A [`Cache`]: it forgets everything when full, not the oldest.
    pub(crate) merge_bases: Cache<(String, ChangesetId, ChangesetId), review::MergeBase>,
    /// Whether a bot wrote one of a head's own changesets, by repo and head.
    pub(crate) bot_walks: Cache<(String, ChangesetId), bots::authority::Walked>,
    /// Where a compare's two revisions meet and head's line to it (`reads::CompareLine`), by the ids.
    pub(crate) compare_lines: Cache<(String, ChangesetId, ChangesetId), Arc<reads::CompareLine>>,
    /// A release's `previous` by repo, tag, its changeset and the published tags' fingerprint (the
    /// walk back can read 1,000 changesets, for each release on a page).
    pub(crate) release_previous: Cache<(String, String, ChangesetId, u64), Option<String>>,
    /// What's trending, a few minutes old at most (`feed`, docs/code/feed.md).
    pub(crate) trending: feed::Boards,
    pub previews: RwLock<Option<Arc<dyn PreviewBackend>>>,
    pub runner: RwLock<Option<Arc<dyn Runner>>>,
    /// The GitHub App, once [`github::enable`] ran.
    pub(crate) github: std::sync::OnceLock<Arc<github::Hub>>,
    /// Another product's ear on the App's verified push and pull request events
    /// ([`Code::on_github_event`]).
    pub(crate) github_listener: std::sync::OnceLock<GitHubListener>,
    /// Deliveries of git hosts as they arrive.
    pub(crate) intake: intake::Intake,
    /// What files take while they're read and sent.
    pub(crate) files: Arc<files_room::Files>,
    /// What revisions have that the default branch lacks.
    pub(crate) aparts: apart::Aparts,
    /// Places to look through a repo's history and folders.
    pub(crate) looks: places::Places,
    /// And for a blame or an estimate of checks, which take seconds.
    pub(crate) slow: places::Places,
    /// Whose turn it is to look through the newest of a repo's history.
    pub(crate) turns: places::Turns,
    /// What `/v1/code/mcp`'s requests take.
    pub(crate) messages: mcp_room::Messages,
    /// Pushes with too much for a delivery to read by itself.
    pub(crate) large_pushes: github::push_scan::Line,
    /// Repos connected to other hosts: their mirrors, imports and reconcilers here.
    pub(crate) hosts: hosts::Hosts,
    /// roll secrets, once rolld plugged it in ([`Code::set_secret_env`]).
    pub(crate) secret_env: std::sync::OnceLock<Arc<dyn SecretEnv>>,
    /// A person's profile secrets in roll secrets ([`Code::set_profile_secrets`]).
    pub(crate) profile_secrets: parking_lot::RwLock<Option<Arc<dyn ProfileSecrets>>>,
    /// Email to people (roll-accounts' mailer), once rolld plugged it in ([`Code::set_mailbox`]).
    pub(crate) mailbox: std::sync::OnceLock<Arc<dyn mail::Mailbox>>,
    /// Where notifications go (`set_notify`).
    pub(crate) notify: std::sync::OnceLock<Arc<roll_notify::Notify>>,
    /// roll-access's answer to "may this grant read that repo" ([`Code::set_grant_reach`]).
    pub(crate) grant_reach: std::sync::OnceLock<Arc<dyn GrantReach>>,
    /// The addresses people's accounts have, once rolld plugged them in ([`Code::set_addresses`]).
    pub(crate) addresses: std::sync::OnceLock<Arc<dyn authors::Addresses>>,
    /// roll-access's flow guard policy for `/v1/code/mcp` ([`Code::set_flow_policy`]).
    pub(crate) flow_policy: std::sync::OnceLock<Arc<dyn FlowPolicy>>,
    /// roll's platform for bots' turns ([`Code::set_platform`]).
    pub(crate) platform: std::sync::OnceLock<Arc<dyn Platform>>,
    /// The workspace's orgs: what a signed-in person reaches of each ([`Code::set_org_reach`]).
    pub(crate) org_reach: std::sync::OnceLock<Arc<dyn OrgReach>>,
    /// roll apps and roll-access as routines read them ([`Code::set_apps_reach`]); through rolld's
    /// gate as the person when unset.
    pub(crate) apps_reach: std::sync::OnceLock<Arc<dyn ext::AppsReach>>,
    /// Told when a repo's import starts, ends or fails ([`Code::on_provisioning`]).
    pub(crate) provisioning: std::sync::OnceLock<ProvisioningHook>,
    pub(crate) queues: queue::Queues,
    pub(crate) settings_cache: Mutex<HashMap<String, SettingsAt>>,
    /// What roll couldn't run, per (repo, `queue` or `main`), on this node ([`ci::Trouble`]).
    pub(crate) ci_troubles: Mutex<HashMap<(String, &'static str), ci::Trouble>>,
    /// roll CI's runs going on this node: their logs and how to stop them (`ci::runs`).
    pub(crate) ci_live: ci::Live,
    pub(crate) ci_answers: ci::bill::Answers,
    /// Runs waiting on owners' own runners here, and runners' links open here.
    pub(crate) ci_runners: ci_runners::Runners,
    /// The checks on roll's own machines, of the repos this node owns.
    pub(crate) ci_hosted: ci_runners::hosted::Hosted,
    /// The GitHub jobs on roll's own machines.
    pub(crate) ci_actions: Option<ci_runners::actions::Actions>,
    /// Where run logs go (code-store's object store: `code/<repo>/ci/…`).
    pub(crate) objects: pg_storage::Objects,
    /// `.roll/review.yaml` and CODEOWNERS per repo, at the default head they were read at.
    pub(crate) review_configs: Mutex<HashMap<String, Arc<review::ReviewConfig>>>,
    /// What review rules need to know about a change's diff, per (repo, merge base, head).
    pub(crate) review_facts: Cache<(String, review::MergeBase, ChangesetId), Arc<review::rules::Facts>>,
    /// This node's reseal heartbeat (`reseal.rs`), while it runs.
    _reseal_heartbeat: Option<roll_keyring::reseal::Heartbeat>,
    /// The secrets a change's added lines hold, per (repo, head), with the merge base they were
    /// found from (`leaks.rs`).
    pub(crate) leak_facts: Cache<(String, ChangesetId), (Option<ChangesetId>, secret_leaks::Leaks)>,
    /// The environment variables a change reads that a roll secrets environment lacks, per
    /// (repo, head), with the merge base they were found from (`secret_leaks.rs`).
    pub(crate) env_facts: Cache<(String, ChangesetId), (Option<ChangesetId>, secret_leaks::Missing)>,
    /// What roll secrets' validity checks said about credentials changes add, per (repo,
    /// fingerprint) (`secret_leaks.rs`): filled in by background work, kept a day.
    pub(crate) validity_facts: Arc<Cache<(String, String), model::CredentialValidity>>,
    /// Review-app webhook deliveries.
    pub(crate) deliveries: review::Deliveries,
    /// roll's own reviewer: its job queue, the codebase index, sealed keys.
    pub ai: ai::Ai,
    /// Work trees the runner and the merge queue check changesets out into.
    pub(crate) worktrees: checkout::Worktrees,
    /// Statuses for a repo's default branch are handled one at a time (one broken-main item
    /// per context).
    main_status_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Outbound repo webhooks.
    pub(crate) webhooks: webhooks::Webhooks,
    /// Open event streams, per caller and in total.
    pub streams: streams::Streams,
    /// This `Code`, for tasks it starts.
    me: std::sync::Weak<Code>,
    /// The cluster this node is part of (docs/code/cluster.md); unset on a single node, which
    /// owns every repo.
    pub(crate) cluster: std::sync::OnceLock<Arc<roll_cluster::Cluster>>,
    /// What this node does for the repos it owns, started and stopped as ownership moves.
    pub(crate) duties: cluster::Duties,
    /// One memory budget for every git request this node serves.
    pub git_budget: code_git::MemoryBudget,
    /// What git reads ask for, while it's on its way.
    pub git_arrivals: code_git::Arrivals,
    /// In which packs ask the database ([`git::GitAdapter`]).
    pub(crate) git_turns: code_sql::Turns,
    clone_packs: clone_packs::Jobs,
    prepared: prepared::Jobs,
    /// roll code agents: connected machines, live event channels, commands in flight.
    pub agents: agents::Agents,
    /// roll-hosted sandboxes: the backend and the owners' reconcilers.
    pub sandboxes: agents::sandbox::Sandboxes,
    /// roll code automations: the trigger and step registry and the engine's state here.
    pub automations: agents::automations::Automations,
    /// Chat ops' platforms (Slack, Discord), once [`chatops::enable`] ran.
    pub(crate) chat: std::sync::OnceLock<Arc<chatops::Chat>>,
    /// Linear: roll's app config and the integration's state here.
    pub linear: agents::linear::Linear,
    /// What the trackers said of preview notes' issues on this node ([`trackers`]).
    pub(crate) trackers: trackers::Trackers,
    /// The router the agents relay calls on a caller's behalf, when the host gives one: rolld's
    /// whole API behind its gate, so a scoped token's relayed requests are decided like its own.
    pub(crate) relay_api: Arc<std::sync::OnceLock<axum::Router>>,
    /// Where presses on access approval cards go (rolld: roll's access service).
    pub(crate) access_decider: std::sync::OnceLock<chatops::access::AccessDecider>,
    /// Where leaked roll tokens go (rolld: roll's access service), once set.
    pub(crate) leak_handler: std::sync::OnceLock<leaks::LeakHandler>,
    /// Where presses on other products' cards go, by product (rolld: roll apps).
    pub(crate) product_pressers: parking_lot::RwLock<std::collections::HashMap<String, chatops::product::ProductPresser>>,
    /// roll's accounts, for linking chat identities (rolld), once set.
    pub(crate) chat_accounts: std::sync::OnceLock<chatops::product::ChatAccounts>,
    /// What deploys a repo where anyone reads it (rolld: roll apps), once set ([`DeploysFrom`]).
    pub(crate) deploys_from: std::sync::OnceLock<DeploysFrom>,
    /// This node's writer of `/v1/code/mcp` calls' audit rows ([`Code::flush_mcp_audit`]).
    pub(crate) mcp_audit: code_sql::batch::Batcher<mcp::AuditRow>,
}

/// Where a repo (`owner/name`) is deployed for anyone to read on each push, in words, when it is
/// (rolld: roll apps' services following it with no access restriction). The flow guard counts a
/// write to such a repo as sending data out ([`Code::sends_out`]).
pub type DeploysFrom = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// The databases a [`Code`] runs on: code-store's, code-control's, and the cluster's tables
/// (code-control's database unless given).
pub struct Databases {
    pub store: code_sql::Db,
    pub control: code_sql::Db,
    pub cluster: Option<code_sql::Db>,
}

impl Code {
    /// Whether bots' trusted turns may run in full access at all ([`Config::bots_full_access`]):
    /// everything that lowers a turn (its barrier, cut answers, turn-owned threads, its sandbox's
    /// record, its registry refusal) runs only when it's on; off, every path is as it was.
    pub(crate) fn full_access_enabled(&self) -> bool {
        self.config.bots_full_access
    }
    /// Open roll code: on `config.database` (Postgres, the two schemas) when set, else code-store's
    /// code.db and control.db, both SQLite, in `config.home`. (With `ROLL_CODE_TEST_DATABASE`
    /// set, tests put the SQLite ones in Postgres: see [`code_sql::Db::open_or_test`].) With
    /// `config.cluster`, joins the cluster (blocks on the database; needs a Tokio runtime).
    pub fn open(config: Config, objects: pg_storage::Objects) -> anyhow::Result<Arc<Code>> {
        match &config.database {
            Some(d) => {
                let store = code_sql::Db::connect(&d.url, &d.store_schema, d.options(d.connections))?;
                let control = code_sql::Db::connect(&d.url, &d.control_schema, d.options(d.connections))?;
                // Leases get a small pool of their own, so renewals never queue behind requests.
                let cluster = match (&config.cluster, &config.cluster_backend) {
                    (Some(_), ClusterBackend::Database) => Some(code_sql::Db::connect_membership(&d.url, &d.control_schema, d.options(4))?),
                    _ => None,
                };
                Code::open_on(config, objects, Databases { store, control, cluster })
            }
            None => {
                let control = sqlite_or_test_db(&config.home.join("code"))?;
                let store = Store::open(&config.home, objects.clone())?;
                Code::open_with_store(config, objects, store, control, None)
            }
        }
    }

    /// [`Code::open`] with control.db in `control`, e.g. a configured Postgres that every node of
    /// a cluster shares.
    pub fn open_with_db(config: Config, objects: pg_storage::Objects, control: code_sql::Db) -> anyhow::Result<Arc<Code>> {
        let store = Store::open(&config.home, objects.clone())?;
        Code::open_with_store(config, objects, store, control, None)
    }

    /// [`Code::open`] on databases that are already open (every node of a test cluster shares
    /// one pair).
    pub fn open_on(config: Config, objects: pg_storage::Objects, dbs: Databases) -> anyhow::Result<Arc<Code>> {
        let store = Store::open_db(dbs.store, objects.clone())?;
        Code::open_with_store(config, objects, store, dbs.control, dbs.cluster)
    }

    fn open_with_store(
        config: Config,
        objects: pg_storage::Objects,
        store: Arc<Store>,
        control: code_sql::Db,
        cluster_db: Option<code_sql::Db>,
    ) -> anyhow::Result<Arc<Code>> {
        if config.cluster.is_some() {
            cluster::check_config(&config, &objects, &control)?;
        }
        let cluster_db = cluster_db.unwrap_or_else(|| control.clone());
        let db = db::Db::open(control)?;
        // Full access on for the first time: every turn before it holds outside text for good
        // (what it read wasn't kept for good before), so a chat that goes on from one never runs
        // in full access; a fresh one does (`bots::lower::fresh_note`).
        if config.bots_full_access {
            db.sql().migrate(bots::lower::ENABLED, bots::lower::turns_before_enabled)?;
        }
        // Off since it was last on, and on again: nothing that ran meanwhile is trusted again.
        bots::lower::switch_seen(db.sql(), config.bots_full_access)?;
        let (events, _) = broadcast::channel(4096);
        let ai = ai::Ai::new(&config);
        kept::seal_at_rest(&db, ai.sealer.as_ref())?;
        // Every node says which key it seals with, rotating or not.
        let reseal_heartbeat = reseal::start_heartbeat(&db, ai.sealer.as_ref());
        // An eighth of git's memory is for requests on their way.
        let arriving = config.git_memory_budget_bytes / 8;
        let git_budget = code_git::ServerConfig {
            memory_budget_bytes: config.git_memory_budget_bytes - arriving,
            max_request_memory_bytes: Some(config.git_max_request_memory_bytes.unwrap_or(config.git_memory_budget_bytes / 4 * 3)),
            memory_wait: config.git_memory_wait,
            ..code_git::ServerConfig::default()
        }
        .budget();
        let sandboxes = agents::sandbox::Sandboxes::new(&config.sandboxes)?;
        let ci_hosted = ci_runners::hosted::Hosted::new(config.ci_hosted.as_ref())?;
        let ci_actions = ci_runners::actions::Actions::new(config.ci_actions.as_ref())?;
        let mcp_audit = mcp::audit_writer(db.sql().clone())?;
        let intake = intake::Intake::new(config.room.as_ref());
        let messages = mcp_room::Messages::new(config.room.as_ref());
        let files = files_room::Files::new(config.room.as_ref());
        let code = Arc::new_cyclic(|me| Code {
            config,
            store,
            db,
            events,
            landing_changes: Cache::new(65_536),
            relay_api: Default::default(),
            access_decider: Default::default(),
            leak_handler: Default::default(),
            product_pressers: Default::default(),
            chat_accounts: Default::default(),
            deploys_from: Default::default(),
            mcp_audit,
            summaries: Default::default(),
            last_changes: Cache::new(4096),
            readmes: Cache::new(1024),
            notebooks: Cache::new(64),
            auto_landing: Mutex::new(Default::default()),
            blames: Cache::new(512),
            merge_bases: Cache::new(4096),
            bot_walks: Cache::new(4096),
            compare_lines: Cache::new(1024),
            release_previous: Cache::new(4096),
            trending: Default::default(),
            aparts: apart::Aparts::new(),
            looks: places::Places::new(places::PLACES, "The server is busy looking through repositories just now: try again in a moment"),
            slow: places::Places::new(places::SLOW, "The server is busy with other long requests just now: try again in a moment"),
            turns: places::Turns::new(),
            previews: RwLock::new(None),
            runner: RwLock::new(None),
            github: std::sync::OnceLock::new(),
            github_listener: std::sync::OnceLock::new(),
            intake,
            files,
            messages,
            large_pushes: Default::default(),
            hosts: hosts::Hosts::default(),
            secret_env: std::sync::OnceLock::new(),
            profile_secrets: parking_lot::RwLock::new(None),
            mailbox: std::sync::OnceLock::new(),
            notify: std::sync::OnceLock::new(),
            grant_reach: std::sync::OnceLock::new(),
            addresses: std::sync::OnceLock::new(),
            flow_policy: std::sync::OnceLock::new(),
            platform: std::sync::OnceLock::new(),
            org_reach: std::sync::OnceLock::new(),
            apps_reach: std::sync::OnceLock::new(),
            provisioning: std::sync::OnceLock::new(),
            queues: queue::Queues::default(),
            settings_cache: Mutex::new(HashMap::new()),
            ci_troubles: Mutex::new(HashMap::new()),
            ci_live: Default::default(),
            ci_answers: Default::default(),
            ci_runners: Default::default(),
            ci_hosted,
            ci_actions,
            objects: objects.clone(),
            review_configs: Mutex::new(HashMap::new()),
            review_facts: Cache::new(16_384),
            _reseal_heartbeat: reseal_heartbeat,
            leak_facts: Cache::new(16_384),
            env_facts: Cache::new(16_384),
            validity_facts: Arc::new(Cache::new(16_384)),
            deliveries: review::Deliveries::default(),
            ai,
            worktrees: checkout::Worktrees::default(),
            main_status_locks: Mutex::new(HashMap::new()),
            webhooks: webhooks::Webhooks::default(),
            streams: Default::default(),
            me: me.clone(),
            cluster: std::sync::OnceLock::new(),
            duties: cluster::Duties::default(),
            git_budget,
            git_arrivals: code_git::Arrivals::new(arriving),
            git_turns: code_sql::Turns::default(),
            clone_packs: Default::default(),
            prepared: Default::default(),
            agents: agents::Agents::default(),
            sandboxes,
            automations: agents::automations::Automations::default(),
            chat: std::sync::OnceLock::new(),
            linear: agents::linear::Linear::default(),
            trackers: trackers::Trackers::default(),
        });
        chatops::ensure_schema(&code);
        code.clean_worktrees();
        code.clean_indexes();
        if let Some(cfg) = code.config.cluster.clone() {
            cluster::join(&code, cluster_db, cfg)?;
        }
        prepared::start(&code)?;
        clone_packs::start(&code);
        hosts::start(&code);
        mail::start(&code);
        attachments::start(&code);
        code.start_ci_machines();
        code.start_actions();
        inbox::start_fanout(&code);
        Ok(code)
    }

    /// Phase 2 plugs previews (branched Postgres + Redis + a container) in here.
    pub fn set_preview_backend(&self, b: Arc<dyn PreviewBackend>) {
        *self.previews.write() = Some(b);
    }

    pub fn set_runner(&self, r: Arc<dyn Runner>) {
        *self.runner.write() = Some(r);
    }

    /// Plug in roll secrets (sandboxes started with an environment's secrets).
    pub fn set_secret_env(&self, s: Arc<dyn SecretEnv>) {
        let _ = self.secret_env.set(s);
    }

    /// Plug in roll secrets for people's profile secrets (docs/code/bots.md §7.9).
    pub fn set_profile_secrets(&self, p: Arc<dyn ProfileSecrets>) {
        *self.profile_secrets.write() = Some(p);
    }

    pub(crate) fn profile_secrets(&self) -> Option<Arc<dyn ProfileSecrets>> {
        self.profile_secrets.read().clone()
    }

    /// Plug in email to people (their inbox's rows, as their settings choose: `mail.rs`).
    pub fn set_mailbox(&self, m: Arc<dyn mail::Mailbox>) {
        let _ = self.mailbox.set(m);
    }

    /// Plug in roll-access's per-repo answer for scoped grants (searches across repos).
    pub fn set_grant_reach(&self, r: Arc<dyn GrantReach>) {
        let _ = self.grant_reach.set(r);
    }

    /// Tell `f` a repo's provisioning as its import goes (docs/workspace.md, "Provisioning"):
    /// `creating` when it starts, `ready` when it's done, `failed` with why. rolld hands it to the
    /// workspace, so every canvas the repo is on shows it live. Called with the same state again
    /// is fine; it must not block for long.
    pub fn on_provisioning(&self, f: ProvisioningHook) {
        let _ = self.provisioning.set(f);
    }

    /// What the workspace's sweep asks of a repo left `creating` (docs/workspace.md,
    /// "Provisioning"): its import's state now, or gone.
    pub fn import_probe(&self, full_name: &str) -> roll_workspace::Probe {
        use roll_workspace::Probe;
        let Some((owner, name)) = full_name.split_once('/') else { return Probe::Gone };
        match self.find_repo(owner, name) {
            Ok(r) => match r.import.as_ref().and_then(|i| i.get("state")).and_then(|s| s.as_str()) {
                Some("importing") => Probe::Creating,
                Some("error") => Probe::Failed(r.import.as_ref().and_then(|i| i.get("error")).and_then(|e| e.as_str()).unwrap_or("the import failed").to_string()),
                _ => Probe::Ready,
            },
            Err(Error::NotFound(_)) => Probe::Gone,
            Err(_) => Probe::Unknown,
        }
    }

    /// A repo's import moved to `state` (`importing`, `done`, `error`).
    pub(crate) fn import_state(&self, repo_id: &str, state: &str, error: Option<&str>) {
        let Some(f) = self.provisioning.get() else { return };
        let state = match state {
            "importing" => "creating",
            "done" => "ready",
            "error" => "failed",
            _ => return,
        };
        match self.db.repo_by_id(repo_id) {
            Ok(Some(r)) => f(&r.full_name(), state, error),
            Ok(None) => {}
            Err(e) => tracing::warn!(repo = repo_id, error = %e, "reading a repo to tell its import's state"),
        }
    }

    /// Plug in roll-access's flow guard policy and catalogue (roll code's own MCP server's guard).
    pub fn set_flow_policy(&self, p: Arc<dyn FlowPolicy>) {
        let _ = self.flow_policy.set(p);
    }

    /// Plug in how routines read roll apps and roll-access as their maker (docs/code/bots.md
    /// §5.12): tests' fake; rolld leaves it to its gate.
    pub fn set_apps_reach(&self, r: Arc<dyn ext::AppsReach>) {
        let _ = self.apps_reach.set(r);
    }

    /// Plug in roll's platform for bots' turns (docs/code/bots.md §5.14).
    pub fn set_platform(&self, p: Arc<dyn Platform>) {
        let _ = self.platform.set(p);
    }

    /// The cluster, if this node is part of one.
    pub fn cluster(&self) -> Option<&Arc<roll_cluster::Cluster>> {
        self.cluster.get()
    }

    /// Whether this node does a repo's work now: always on a single node; in a cluster, while it
    /// holds the repo's lease.
    pub fn owns_repo(&self, repo_id: &str) -> bool {
        self.cluster.get().is_none_or(|c| c.owns(repo_id))
    }

    /// Whether this node runs the cluster-wide worker `name` now: always on a single node.
    pub fn singleton(&self, name: &str) -> bool {
        self.cluster.get().is_none_or(|c| c.singleton(name))
    }

    pub fn subscribe(&self) -> broadcast::Receiver<model::Event> {
        self.events.subscribe()
    }

    /// Send an event to the repo's webhooks and its feed (`/events`). The webhook deliveries are
    /// queued (durably) before this returns. The feed is best effort: in a cluster it lives on the
    /// repo's owner, and a node that doesn't own the repo passes the event on to it.
    /// A workspace project's own event from roll previews, to each of its repos: `budget` (its
    /// previews passed a share of their monthly budget) or `masking` (columns masked by default
    /// it hasn't been told of). `Err` when its webhook deliveries couldn't be queued, so the
    /// caller tries again rather than losing it.
    pub fn emit_project(&self, repo_id: &str, kind: &'static str, data: Value) -> Result<()> {
        self.start_webhooks();
        self.fan_out_event(repo_id, kind, &data)?;
        self.broadcast(repo_id, kind, data);
        Ok(())
    }

    pub fn emit(&self, repo_id: &str, kind: &'static str, data: Value) {
        self.webhook_event(repo_id, kind, &data);
        self.broadcast(repo_id, kind, data);
    }

    /// [`Code::emit`] for an event whose state change promised its webhook deliveries in the
    /// same transaction (see [`webhooks::Promises`]): they're queued from the promise, so they
    /// can't be lost between the state change and this call.
    pub(crate) fn emit_kept(&self, promised: &mut webhooks::Promises, repo_id: &str, kind: &'static str, data: Value) {
        if !self.keep_webhook_promise(promised, repo_id, kind, &data) {
            // A test fault: the node "died" right after the commit.
            return;
        }
        self.broadcast(repo_id, kind, data);
    }

    /// The feed half of [`Code::emit`].
    fn broadcast(&self, repo_id: &str, kind: &'static str, data: Value) {
        let ev = model::Event { repo_id: repo_id.into(), kind, data };
        if self.owns_repo(repo_id) {
            let _ = self.events.send(ev);
        } else {
            self.forward_event(ev);
        }
    }

    /// An event that came from another node (the repo is ours): to this node's feed only.
    pub(crate) fn emit_local(&self, ev: model::Event) {
        let _ = self.events.send(ev);
    }

    pub(crate) fn main_status_lock(&self, repo_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.main_status_locks.lock().entry(repo_id.to_string()).or_default().clone()
    }

    /// Resolve a bearer token (or git password) to a caller. A review app's token is always
    /// the app, even on an open local daemon: apps are scoped to the repos they're installed on.
    pub fn caller(&self, token: Option<&str>) -> Result<Caller> {
        self.caller_and_token_id(token).map(|(c, _)| c)
    }

    /// [`Code::caller`] with the id (`tok_…`) of the owner token it resolved, if it was one: read
    /// by the same lookup, for what logs the token (`/v1/code/mcp`'s audit rows).
    pub(crate) fn caller_and_token_id(&self, token: Option<&str>) -> Result<(Caller, Option<String>)> {
        let token = token.map(str::trim).filter(|t| !t.is_empty());
        // Machine grants open only git and the clone snapshot. Those handlers
        // check the repo directly via agents::grant, never as a general Caller.
        if token.is_some_and(|t| t.starts_with(agents::GRANT_PREFIX)) {
            return Err(Error::Unauthorized);
        }
        // A step's call as its automation (agents/automations): checked before the open
        // daemon's "everyone is admin", so `run_as` narrows it there too.
        if let Some(t) = token.filter(|t| t.starts_with(agents::automations::TOKEN_PREFIX)) {
            return Ok((self.automation_caller(t)?, None));
        }
        if let Some(t) = token
            && let Some(app) = self.app_caller(t)?
        {
            return Ok((app, None));
        }
        if !self.config.locked() {
            // A bot's token is the bot's even here, like an automation's (docs/code/bots.md
            // §4.1): "everyone is admin" never lifts a bot's limits.
            if let Some(t) = token
                && let Some(c) = self.owner_token_caller(t, true)?
            {
                return Ok(c);
            }
            mcp_flow::operator_asks();
            return Ok((Caller::Admin, None));
        }
        let Some(token) = token else { return Ok((Caller::Anonymous, None)) };
        if self.config.admin_token.as_ref().is_some_and(|admin| constant_eq(token.as_bytes(), admin.as_bytes())) || self.config.operator_token.as_ref().is_some_and(|op| op.matches(token)) {
            mcp_flow::operator_asks();
            return Ok((Caller::Admin, None));
        }
        let c = self.owner_token_caller(token, false)?.ok_or(Error::Unauthorized)?;
        // A person's own roll code token: what it asks a bot has no platform (bots.md §5.14).
        if matches!(c.0, Caller::Owner { bot: None, .. }) {
            mcp_flow::code_token_asks();
        }
        Ok(c)
    }

    /// An owner's `rlc_` token as its caller, with the token's id (`None`: no such token; with
    /// `bots_only`, also any token that isn't a bot's).
    fn owner_token_caller(&self, token: &str, bots_only: bool) -> Result<Option<(Caller, Option<String>)>> {
        if !token.starts_with("rlc_") {
            return Ok(None);
        }
        let Some(t) = self.db.token_owner(&hash_token(token))? else { return Ok(None) };
        let is_bot = t.bot_id.is_some() || t.name.starts_with("agent:");
        if bots_only && !is_bot {
            return Ok(None);
        }
        let Some(o) = self.db.owner_by_id(&t.owner_id)? else { return Ok(None) };
        if t.expires_at.is_some_and(|at| at < db::now()) {
            return Err(Error::Unauthorized);
        }
        // A token named `agent:<handle>` is a bot's (docs/code/bots.md §4.1): one without a
        // bot is refused, never an agent with the owner's rights.
        let bot = match (&t.bot_id, is_bot) {
            (Some(b), _) => Some(self.bot_caller(&o.id, b, t.turn_id.as_deref())?),
            (None, true) => return Err(bots::bot_deleted()),
            (None, false) => None,
        };
        Ok(Some((Caller::Owner { id: o.id, name: o.name, token: t.name, orgs: Orgs::default(), bot, repos: Default::default() }, t.id)))
    }
}

impl Code {
    /// The caller a signed-in user is (docs/accounts.md): an admin is the admin, anyone else
    /// their own user owner with what they reach of their orgs' (docs/orgs.md), looked up on every
    /// request. A user whose owner doesn't exist (yet) is anonymous here.
    pub fn session_caller(&self, user: &roll_auth::SignedIn) -> Result<Caller> {
        if user.admin {
            return Ok(Caller::Admin);
        }
        let Some(id) = &user.code_owner else { return Ok(Caller::Anonymous) };
        Ok(match self.db.owner_by_id(id)? {
            Some(o) => {
                let orgs = self.orgs_of(&user.user)?;
                let repos = collaborators::grants_of(self, &o.id, &orgs)?;
                Caller::Owner { id: o.id, name: o.name, token: SESSION_TOKEN_NAME.into(), orgs, bot: None, repos }
            }
            None => Caller::Anonymous,
        })
    }

    /// A user owner named `handle` for a new account (docs/accounts.md): its id, or `None` when
    /// the name is taken or reserved.
    pub fn create_user_owner(&self, handle: &str, display_name: &str) -> Result<Option<String>> {
        match self.create_owner(&Caller::Admin, handle, model::OwnerKind::User, Some(display_name)) {
            Ok(o) => Ok(Some(o.id)),
            Err(Error::Conflict(_) | Error::Unprocessable(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Cut an owner off at once (its person's account was disabled, docs/accounts.md, or an admin
    /// cut them off, docs/permissions.md): every token it holds stops working and every machine's
    /// link closes. Re-enabling the account gives none of them back.
    pub async fn suspend_owner(&self, owner_id: &str) -> Result<()> {
        self.end_owner_tokens(owner_id)?;
        self.end_owner_machines(owner_id).await?;
        Ok(())
    }

    /// [`Code::suspend_owner`]'s first half: every token the owner holds is deleted. How many.
    pub fn end_owner_tokens(&self, owner_id: &str) -> Result<usize> {
        let mut n = 0;
        for t in self.db.tokens(owner_id)? {
            if let Some(id) = t["id"].as_str() {
                self.db.delete_token(owner_id, id)?;
                n += 1;
            }
        }
        Ok(n)
    }

    /// [`Code::suspend_owner`]'s second half: every live machine of the owner's is revoked (its
    /// `rlm_` token and its `rlg_` grants end, its link closes); the daemon and its data stay on
    /// the machine. How many.
    pub async fn end_owner_machines(&self, owner_id: &str) -> Result<usize> {
        let mut n = 0;
        for m in agents::store::machines(self.db.sql(), owner_id)? {
            if !m.revoked && agents::api::revoke(self, owner_id, &m.id).await? {
                n += 1;
            }
        }
        Ok(n)
    }

    /// Whether `name` could be a new owner's name: valid, not reserved, not taken, and not kept
    /// for somebody (an org's until lately, a well-known one).
    pub fn owner_name_free(&self, name: &str) -> Result<bool> {
        Ok(match names::owner(name) {
            Ok(n) => self.db.owner(&n)?.is_none() && self.name_kept(&n, None)?.is_none(),
            Err(_) => false,
        })
    }
}

/// The token name a signed-in user's caller carries (never `agent:…`: a person manages their
/// owner).
pub const SESSION_TOKEN_NAME: &str = "session";

/// control.db in `dir` (SQLite) — or, in tests with `ROLL_CODE_TEST_DATABASE` set, a Postgres
/// schema that a restart on the same directory finds again ([`code_sql::Db::open_or_test`]).
fn sqlite_or_test_db(dir: &std::path::Path) -> anyhow::Result<code_sql::Db> {
    Ok(code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.join("control.db")), "control")?)
}

/// A request's own credential, whatever form it takes: `Authorization: Bearer <token>`, or the
/// password of `Authorization: Basic …` (git's, and any client's that sends one). The one reader
/// of it: the caller (`Caller`), the flow guard and a bot's turn's barrier (`bots::lower`) all
/// see the same token, so no form of it is a way around either.
pub(crate) fn credential(h: &axum::http::HeaderMap) -> Option<String> {
    use base64::Engine;
    let v = h.get(axum::http::header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, value) = v.split_once(' ')?;
    let secret = if scheme.eq_ignore_ascii_case("bearer") {
        value.to_string()
    } else if scheme.eq_ignore_ascii_case("basic") {
        let decoded = base64::engine::general_purpose::STANDARD.decode(value.trim()).ok()?;
        let s = String::from_utf8(decoded).ok()?;
        s.split_once(':')?.1.to_string()
    } else {
        return None;
    };
    // Trimmed as resolving the caller trims it (`Code::caller`): one secret, whoever reads it.
    let secret = secret.trim();
    (!secret.is_empty()).then(|| secret.to_string())
}

pub(crate) fn hash_token(token: &str) -> String {
    use roll_crypto::sha2::Digest;
    hex::encode(roll_crypto::sha2::Sha256::digest(token.as_bytes()))
}

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub(crate) fn new_id(prefix: &str) -> String {
    const ALPHABET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut b = [0u8; 14];
    roll_crypto::random(&mut b);
    let s: String = b.iter().map(|x| ALPHABET[(*x as usize) % ALPHABET.len()] as char).collect();
    format!("{prefix}_{s}")
}

/// Whether `token` has the shape of a roll code owner token (and so maybe a bot turn's): `rlc_`
/// and 48 hex digits ([`new_token`]). Anything else is never a turn's, with no lookup.
pub(crate) fn may_be_owner_token(token: &str) -> bool {
    token.len() == 52 && token.starts_with("rlc_") && token[4..].bytes().all(|b| b.is_ascii_hexdigit())
}

pub(crate) fn new_token() -> String {
    let mut b = [0u8; 24];
    roll_crypto::random(&mut b);
    format!("rlc_{}", hex::encode(b))
}

/// `cs_` + the full 64 hex characters: what the API returns. Any unique prefix resolves.
pub fn cs_id(id: &ChangesetId) -> String {
    format!("cs_{}", id.hex())
}
// measure: one-crate change
